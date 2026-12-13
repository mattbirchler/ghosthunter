//! The full screen picker. All decisions live in the pure `handle_key`, so the
//! behaviour is testable without a terminal; `run_picker` only draws and
//! delegates.

use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal;

use crate::layout::{LayoutContext, LayoutState, layout};
use crate::types::{GhostDoc, PickerAction, SearchHit, link_for};

/// Lines the article pane moves per scroll keypress.
const PREVIEW_SCROLL_LINES: usize = 5;
/// How long a flash message stays in the footer.
const FLASH_DURATION: Duration = Duration::from_secs(4);
/// How often the loop wakes to check for background work and signals.
const TICK: Duration = Duration::from_millis(100);
const FALLBACK_SIZE: (usize, usize) = (80, 24);

const ALT_SCREEN_ON: &str = "\x1b[?1049h";
const ALT_SCREEN_OFF: &str = "\x1b[?1049l";
const CURSOR_HIDE: &str = "\x1b[?25l";
const CURSOR_SHOW: &str = "\x1b[?25h";
const HOME: &str = "\x1b[H";
const CLEAR_BELOW: &str = "\x1b[0J";
const ERASE_LINE: &str = "\x1b[K";

#[derive(Debug, Clone, Default)]
pub struct PickerState {
    pub query: String,
    pub hits: Vec<SearchHit>,
    pub selected: usize,
    /// Lines the article pane is scrolled down by.
    pub preview_offset: usize,
}

/// The keys the picker understands, already decoded from the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Ctrl(char),
    Enter { alt: bool },
    Backspace,
    Up { shift: bool },
    Down { shift: bool },
    PageUp,
    PageDown,
    Escape,
    Other,
}

impl From<KeyEvent> for Key {
    fn from(e: KeyEvent) -> Key {
        let ctrl = e.modifiers.contains(KeyModifiers::CONTROL);
        let alt = e.modifiers.contains(KeyModifiers::ALT);
        let shift = e.modifiers.contains(KeyModifiers::SHIFT);
        match e.code {
            KeyCode::Char(c) if ctrl => Key::Ctrl(c.to_ascii_lowercase()),
            KeyCode::Char(_) if alt => Key::Other,
            KeyCode::Char(c) => Key::Char(c),
            KeyCode::Enter => Key::Enter { alt },
            KeyCode::Backspace => Key::Backspace,
            KeyCode::Up => Key::Up { shift },
            KeyCode::Down => Key::Down { shift },
            KeyCode::PageUp => Key::PageUp,
            KeyCode::PageDown => Key::PageDown,
            KeyCode::Esc => Key::Escape,
            _ => Key::Other,
        }
    }
}

pub struct PickerResult {
    pub state: PickerState,
    pub action: Option<PickerAction>,
    /// True when the query changed and results need refreshing.
    pub requery: bool,
}

pub fn markdown_link(doc: &GhostDoc) -> String {
    let title = doc.title.replace('[', "\\[").replace(']', "\\]");
    format!("[{title}]({})", link_for(doc))
}

pub fn handle_key(state: PickerState, key: Key) -> PickerResult {
    let max_index = state.hits.len().saturating_sub(1);
    let selected = state.selected.min(max_index);
    let current = state.hits.get(selected).map(|h| h.doc.clone());
    let offset = state.preview_offset;

    let stay = |s: PickerState| PickerResult { state: PickerState { selected, ..s }, action: None, requery: false };
    let emit = |s: PickerState, a: PickerAction| PickerResult {
        state: PickerState { selected, ..s },
        action: Some(a),
        requery: false,
    };
    let on_current = |s: PickerState, make: fn(GhostDoc) -> PickerAction| match current.clone() {
        Some(d) => emit(s, make(d)),
        None => emit(s, PickerAction::Cancel),
    };
    let requery = |query: String, s: PickerState| PickerResult {
        state: PickerState { query, selected: 0, preview_offset: 0, ..s },
        action: None,
        requery: true,
    };

    match key {
        Key::Escape | Key::Ctrl('c') => emit(state, PickerAction::Cancel),

        // Shift with the arrows scrolls the article pane. Page keys do the
        // same, for keyboards where shift-arrow is intercepted.
        Key::Down { shift: true } | Key::PageDown => {
            stay(PickerState { preview_offset: offset + PREVIEW_SCROLL_LINES, ..state })
        }
        Key::Up { shift: true } | Key::PageUp => {
            stay(PickerState { preview_offset: offset.saturating_sub(PREVIEW_SCROLL_LINES), ..state })
        }

        // Changing the selection always resets the article back to the top.
        Key::Down { shift: false } | Key::Ctrl('n') => PickerResult {
            state: PickerState { selected: (selected + 1).min(max_index), preview_offset: 0, ..state },
            action: None,
            requery: false,
        },
        Key::Up { shift: false } | Key::Ctrl('p') => PickerResult {
            state: PickerState { selected: selected.saturating_sub(1), preview_offset: 0, ..state },
            action: None,
            requery: false,
        },

        Key::Enter { alt: false } => on_current(state, PickerAction::CopyUrl),
        // Ctrl+L duplicates Option+Enter because some terminals swallow
        // Option+Enter depending on how "Use Option as Meta" is configured.
        Key::Enter { alt: true } | Key::Ctrl('l') => on_current(state, PickerAction::CopyMarkdown),
        Key::Ctrl('o') => on_current(state, PickerAction::Open),
        Key::Ctrl('e') => on_current(state, PickerAction::Edit),

        Key::Ctrl('u') => requery(String::new(), state),
        Key::Backspace if state.query.is_empty() => stay(state),
        Key::Backspace => {
            let mut q = state.query.clone();
            q.pop();
            requery(q, state)
        }
        Key::Char(c) if !c.is_control() => {
            let q = format!("{}{c}", state.query);
            requery(q, state)
        }
        _ => stay(state),
    }
}

/// Messages from background work (the sync) to a live picker.
pub enum PickerEvent {
    /// Re-run the current query and redraw, optionally flashing a message.
    Refresh(Option<String>),
    /// Replace the footer notice without re-running the query.
    Notice(Option<String>),
}

pub struct RunPickerOptions<'a> {
    pub initial_query: String,
    pub site: String,
    pub notice: Option<String>,
    pub run: &'a dyn Fn(&str) -> Vec<SearchHit>,
    /// Perform an action. The picker stays open; a returned message flashes.
    pub on_action: &'a dyn Fn(&PickerAction) -> Option<String>,
    pub events: Option<Receiver<PickerEvent>>,
}

/// Puts the terminal back however the picker exits, including an early return
/// or a panic. A TUI that dies without this leaves an alternate screen with no
/// cursor.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<TerminalGuard> {
        terminal::enable_raw_mode()?;
        let mut err = io::stderr();
        write!(err, "{ALT_SCREEN_ON}{CURSOR_HIDE}")?;
        err.flush()?;
        Ok(TerminalGuard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut err = io::stderr();
        let _ = write!(err, "{CURSOR_SHOW}{ALT_SCREEN_OFF}");
        let _ = err.flush();
        let _ = terminal::disable_raw_mode();
    }
}

fn size() -> (usize, usize) {
    // Some pseudo terminals report 0, which is as useless as no answer.
    match terminal::size() {
        Ok((w, h)) if w > 0 && h > 0 => (w as usize, h as usize),
        _ => FALLBACK_SIZE,
    }
}

/// Draw the full screen picker and run until the user quits with ^C or escape.
pub fn run_picker(opts: RunPickerOptions<'_>) -> io::Result<()> {
    // Raw mode delivers ^C as a key, but SIGTERM and SIGHUP still need to hand
    // the terminal back, so they only set a flag the loop checks.
    let stop = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGHUP, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(sig, Arc::clone(&stop))?;
    }

    let mut state = PickerState {
        hits: (opts.run)(&opts.initial_query),
        query: opts.initial_query,
        ..Default::default()
    };
    let mut notice = opts.notice;
    let mut flash: Option<(String, Instant)> = None;

    let _guard = TerminalGuard::enter()?;
    let mut out = io::BufWriter::new(io::stderr());

    let mut draw = |state: &PickerState, notice: &Option<String>, flash: &Option<(String, Instant)>| -> io::Result<()> {
        let (w, h) = size();
        let ctx = LayoutContext {
            site: &opts.site,
            notice: notice.as_deref(),
            flash: flash.as_ref().map(|f| f.0.as_str()),
        };
        let ls = LayoutState {
            query: &state.query,
            hits: &state.hits,
            selected: state.selected,
            preview_offset: state.preview_offset,
        };
        // Erase each line to its end so a shorter line never leaves the tail
        // of the previous frame behind. Raw mode needs explicit \r\n.
        let frame = layout(&ls, w, h, &ctx);
        write!(out, "{HOME}")?;
        for (i, line) in frame.iter().enumerate() {
            if i > 0 {
                out.write_all(b"\r\n")?;
            }
            write!(out, "{line}{ERASE_LINE}")?;
        }
        write!(out, "{CLEAR_BELOW}")?;
        out.flush()
    };

    draw(&state, &notice, &flash)?;

    loop {
        if stop.load(Ordering::Relaxed) {
            // Restore first, then leave with the conventional signal status.
            drop(_guard);
            std::process::exit(130);
        }

        let mut dirty = false;

        if let Some(rx) = &opts.events {
            loop {
                match rx.try_recv() {
                    Ok(PickerEvent::Refresh(message)) => {
                        // Keep the selection: re-run whatever is typed now.
                        state.hits = (opts.run)(&state.query);
                        state.selected = state.selected.min(state.hits.len().saturating_sub(1));
                        if let Some(m) = message {
                            flash = Some((m, Instant::now()));
                        }
                        dirty = true;
                    }
                    Ok(PickerEvent::Notice(n)) => {
                        notice = n;
                        dirty = true;
                    }
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                }
            }
        }

        if flash.as_ref().is_some_and(|(_, at)| at.elapsed() >= FLASH_DURATION) {
            flash = None;
            dirty = true;
        }

        if event::poll(TICK)? {
            match event::read()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => {
                    let result = handle_key(std::mem::take(&mut state), Key::from(k));
                    state = result.state;
                    if result.requery {
                        state.hits = (opts.run)(&state.query);
                        state.selected = 0;
                    }
                    match result.action {
                        Some(PickerAction::Cancel) => return Ok(()),
                        Some(action) => {
                            if let Some(m) = (opts.on_action)(&action).filter(|m| !m.is_empty()) {
                                flash = Some((m, Instant::now()));
                            }
                        }
                        None => {}
                    }
                    dirty = true;
                }
                Event::Resize(..) => dirty = true,
                _ => {}
            }
        }

        if dirty {
            draw(&state, &notice, &flash)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{DocStatus, sample_doc};

    fn hit(id: &str, title: &str) -> SearchHit {
        SearchHit { doc: sample_doc(id, title), snippet: String::new(), score: -1.0 }
    }

    fn state() -> PickerState {
        PickerState {
            query: "vision".into(),
            hits: vec![hit("a", "Vision Pro, one year later"), hit("b", "Second")],
            ..Default::default()
        }
    }

    fn with(f: impl FnOnce(&mut PickerState)) -> PickerState {
        let mut s = state();
        f(&mut s);
        s
    }

    fn press(s: PickerState, k: Key) -> PickerResult {
        handle_key(s, k)
    }

    #[test]
    fn markdown_links() {
        let mut d = sample_doc("a", "[Brackets] in titles");
        assert_eq!(markdown_link(&d), "[\\[Brackets\\] in titles](https://example.com/a/)");
        d.status = DocStatus::Draft;
        assert!(markdown_link(&d).ends_with(&format!("({})", d.editor_url)));
    }

    #[test]
    fn movement_clamps_and_does_not_requery() {
        let down = Key::Down { shift: false };
        let up = Key::Up { shift: false };
        assert_eq!(press(state(), down).state.selected, 1);
        assert_eq!(press(with(|s| s.selected = 1), down).state.selected, 1);
        assert_eq!(press(state(), up).state.selected, 0);
        assert_eq!(press(with(|s| s.selected = 1), up).state.selected, 0);
        assert_eq!(press(state(), Key::Ctrl('n')).state.selected, 1);
        assert_eq!(press(with(|s| s.selected = 1), Key::Ctrl('p')).state.selected, 0);
        assert!(!press(state(), down).requery);
        assert_eq!(press(with(|s| { s.hits.truncate(1); s.selected = 5 }), down).state.selected, 0);
    }

    #[test]
    fn typing_editing_and_clearing() {
        let r = press(with(|s| s.selected = 1), Key::Char('x'));
        assert_eq!((r.state.query.as_str(), r.state.selected, r.requery), ("visionx", 0, true));
        assert_eq!(press(state(), Key::Char(' ')).state.query, "vision ");
        let r = press(state(), Key::Char('\u{7}'));
        assert_eq!((r.state.query.as_str(), r.requery), ("vision", false));
        let r = press(state(), Key::Backspace);
        assert_eq!((r.state.query.as_str(), r.requery), ("visio", true));
        let r = press(with(|s| s.query.clear()), Key::Backspace);
        assert!(r.state.query.is_empty() && r.action.is_none());
        let r = press(state(), Key::Ctrl('u'));
        assert!(r.state.query.is_empty() && r.requery);
    }

    #[test]
    fn actions() {
        let r = press(with(|s| s.selected = 1), Key::Enter { alt: false });
        assert!(matches!(r.action, Some(PickerAction::CopyUrl(ref d)) if d.id == "b"));
        assert!(matches!(press(state(), Key::Enter { alt: true }).action, Some(PickerAction::CopyMarkdown(_))));
        assert!(matches!(press(state(), Key::Ctrl('l')).action, Some(PickerAction::CopyMarkdown(_))));
        assert!(matches!(press(state(), Key::Ctrl('o')).action, Some(PickerAction::Open(_))));
        assert!(matches!(press(state(), Key::Ctrl('e')).action, Some(PickerAction::Edit(_))));
        assert_eq!(press(state(), Key::Escape).action, Some(PickerAction::Cancel));
        assert_eq!(press(state(), Key::Ctrl('c')).action, Some(PickerAction::Cancel));
    }

    #[test]
    fn every_action_is_safe_with_no_hits() {
        for k in [
            Key::Enter { alt: false },
            Key::Enter { alt: true },
            Key::Ctrl('l'),
            Key::Ctrl('o'),
            Key::Ctrl('e'),
            Key::Down { shift: false },
            Key::Up { shift: false },
        ] {
            let r = press(with(|s| s.hits.clear()), k);
            assert!(matches!(r.action, None | Some(PickerAction::Cancel)));
        }
    }

    #[test]
    fn article_scrolling() {
        let down = press(state(), Key::Down { shift: true });
        assert!(down.state.preview_offset > 0);
        assert_eq!(down.state.selected, 0, "scrolling must not move the selection");
        assert_eq!(press(down.state, Key::Up { shift: true }).state.preview_offset, 0);
        assert_eq!(press(state(), Key::Up { shift: true }).state.preview_offset, 0);

        let down = press(state(), Key::PageDown);
        assert!(down.state.preview_offset > 0);
        assert_eq!(press(down.state, Key::PageUp).state.preview_offset, 0);

        let scrolled = || with(|s| s.preview_offset = 40);
        assert_eq!(press(scrolled(), Key::Down { shift: false }).state.preview_offset, 0);
        assert_eq!(press(scrolled(), Key::Up { shift: false }).state.preview_offset, 0);
        assert_eq!(press(scrolled(), Key::Char('x')).state.preview_offset, 0);
        assert_eq!(press(scrolled(), Key::Backspace).state.preview_offset, 0);
    }

    #[test]
    fn crossterm_keys_decode() {
        let k = |code, m| Key::from(KeyEvent::new(code, m));
        assert_eq!(k(KeyCode::Char('c'), KeyModifiers::CONTROL), Key::Ctrl('c'));
        assert_eq!(k(KeyCode::Enter, KeyModifiers::ALT), Key::Enter { alt: true });
        assert_eq!(k(KeyCode::Down, KeyModifiers::SHIFT), Key::Down { shift: true });
        assert_eq!(k(KeyCode::Char('A'), KeyModifiers::SHIFT), Key::Char('A'));
    }
}
