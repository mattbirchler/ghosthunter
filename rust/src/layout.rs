//! Pure layout for the full screen picker. Given state and a terminal size it
//! returns exactly `height` lines, each at most `width` visible columns.
//! Keeping this free of terminal I/O is what makes it testable.

use crate::types::{GhostDoc, SearchHit, link_for};

pub mod c {
    pub const RESET: &str = "\x1b[0m";
    pub const BOLD: &str = "\x1b[1m";
    pub const DIM: &str = "\x1b[2m";
    pub const CYAN: &str = "\x1b[36m";
    pub const YELLOW: &str = "\x1b[33m";
    pub const GREEN: &str = "\x1b[32m";
    pub const INVERT: &str = "\x1b[7m";
    pub const MARK: &str = "\x1b[43m\x1b[30m";
}
use c::*;

/// Remove colour escapes (`ESC [ digits/semicolons m`).
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            let mut look = chars.clone();
            look.next();
            let mut consumed = 1;
            let mut ok = false;
            for n in look.by_ref() {
                consumed += 1;
                if n == 'm' {
                    ok = true;
                    break;
                }
                if !(n.is_ascii_digit() || n == ';') {
                    break;
                }
            }
            if ok {
                for _ in 0..consumed {
                    chars.next();
                }
                continue;
            }
        }
        out.push(ch);
    }
    out
}

/// Visible width, ignoring colour escapes. Counts characters, like the
/// TypeScript build, rather than measuring East Asian wide glyphs.
pub fn visible_width(s: &str) -> usize {
    strip_ansi(s).chars().count()
}

/// Truncate to `w` visible columns, adding an ellipsis when it does not fit.
pub fn truncate(s: &str, w: usize) -> String {
    if w == 0 {
        return String::new();
    }
    let plain = strip_ansi(s);
    let n = plain.chars().count();
    if n <= w {
        return s.to_string();
    }
    if w == 1 {
        return "…".into();
    }
    let mut out: String = plain.chars().take(w - 1).collect();
    out.push('…');
    out
}

/// Pad with spaces to exactly `w` visible columns.
pub fn pad(s: &str, w: usize) -> String {
    let vw = visible_width(s);
    if vw < w { format!("{s}{}", " ".repeat(w - vw)) } else { s.to_string() }
}

/// Break text onto lines of `w` columns, on word boundaries where possible.
pub fn wrap(text: &str, w: usize, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    if w == 0 || max_lines == 0 {
        return lines;
    }
    for para in text.split('\n') {
        let words: Vec<&str> = para.split_whitespace().collect();
        if words.is_empty() {
            // Preserve the blank line between paragraphs, but never lead with
            // one and never stack two together.
            if lines.last().is_some_and(|l| !l.is_empty()) && lines.len() < max_lines {
                lines.push(String::new());
            }
            continue;
        }
        let mut line: Vec<char> = Vec::new();
        for word in words {
            let word: Vec<char> = word.chars().collect();
            if line.is_empty() {
                line = word;
            } else if line.len() + 1 + word.len() <= w {
                line.push(' ');
                line.extend(word);
            } else {
                lines.push(line.iter().collect());
                if lines.len() == max_lines {
                    return lines;
                }
                line = word;
            }
            while line.len() > w {
                lines.push(line[..w].iter().collect());
                if lines.len() == max_lines {
                    return lines;
                }
                line.drain(..w);
            }
        }
        if !line.is_empty() {
            lines.push(line.iter().collect());
            if lines.len() == max_lines {
                return lines;
            }
        }
    }
    lines
}

pub fn is_draft(doc: &GhostDoc) -> bool {
    !doc.status.is_public()
}

pub fn date_of(doc: &GhostDoc) -> &str {
    let s = doc.published_at.as_deref().unwrap_or(&doc.updated_at);
    s.get(..10).unwrap_or(s)
}

/// The bare words of a query, with filters and operators removed, for
/// highlighting matches in the article text.
pub fn highlight_terms(query: &str) -> Vec<String> {
    const FILTERS: [&str; 6] = ["tag:", "before:", "after:", "status:", "type:", "title:"];
    query
        .split_whitespace()
        .filter(|t| {
            let lower = t.to_lowercase();
            !FILTERS.iter().any(|f| lower.starts_with(f))
        })
        .map(|t| t.trim_start_matches(['-', '"']).trim_end_matches('"').to_string())
        .filter(|t| t.chars().count() >= 2)
        .collect()
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Wrap every occurrence of any term in a highlight. Case insensitive, and
/// like a regex alternation the first term that matches at a position wins.
pub fn highlight(line: &str, terms: &[String]) -> String {
    if terms.is_empty() {
        return line.to_string();
    }
    let chars: Vec<char> = line.chars().collect();
    let folded: Vec<char> = chars.iter().map(|&c| fold(c)).collect();
    let needles: Vec<Vec<char>> = terms.iter().map(|t| t.chars().map(fold).collect()).collect();

    let mut out = String::with_capacity(line.len() + 16);
    let mut i = 0;
    while i < chars.len() {
        let hit = needles.iter().find(|n| !n.is_empty() && folded[i..].starts_with(n));
        match hit {
            Some(n) => {
                out.push_str(MARK);
                out.extend(&chars[i..i + n.len()]);
                out.push_str(RESET);
                out.push_str(DIM);
                i += n.len();
            }
            None => {
                out.push(chars[i]);
                i += 1;
            }
        }
    }
    out
}

pub struct LayoutState<'a> {
    pub query: &'a str,
    pub hits: &'a [SearchHit],
    pub selected: usize,
    /// Lines the article pane is scrolled down by.
    pub preview_offset: usize,
}

#[derive(Default)]
pub struct LayoutContext<'a> {
    pub site: &'a str,
    pub notice: Option<&'a str>,
    pub flash: Option<&'a str>,
}

/// Rows used by the header, query line, rule and footer.
const CHROME_ROWS: usize = 4;
/// Below this the article pane is dropped and the list gets the full width.
const TWO_COLUMN_MIN_WIDTH: usize = 64;

/// Width of the result list when both columns are shown.
pub fn left_width_for(width: usize) -> usize {
    ((width as f64 * 0.44).round() as usize).clamp(26, 58)
}

/// Which slice of the results to show so the selection stays on screen.
pub fn window_for(selected: usize, total: usize, rows: usize) -> (usize, usize) {
    if rows == 0 || total == 0 {
        return (0, 0);
    }
    if total <= rows {
        return (0, total);
    }
    let start = (selected as isize - (rows / 2) as isize).clamp(0, (total - rows) as isize) as usize;
    (start, start + rows)
}

/// The article pane contents for a hit, as plain unstyled lines.
pub fn article_lines(hit: &SearchHit, width: usize) -> Vec<String> {
    let doc = &hit.doc;
    let mut out = wrap(&doc.title, width, usize::MAX);
    let mut meta = vec![date_of(doc).to_string(), doc.doc_type.as_str().to_string()];
    if !doc.tags.is_empty() {
        meta.push(doc.tags.join(", "));
    }
    if is_draft(doc) {
        meta.push(doc.status.as_str().to_string());
    }
    out.push(meta.join("  ·  "));
    out.push(link_for(doc).to_string());
    out.push(String::new());

    let body = doc.plaintext.trim();
    if !body.is_empty() {
        out.extend(wrap(body, width, usize::MAX));
        return out;
    }
    // No body text. Show the matched passage if there is one, and otherwise
    // say plainly that the post is empty rather than leaving the pane blank.
    let snip = hit.snippet.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = if snip.is_empty() { "This post has no body text." } else { &snip };
    out.extend(wrap(text, width, usize::MAX));
    out
}

fn list_row(hit: &SearchHit, is_sel: bool, w: usize) -> String {
    let doc = &hit.doc;
    let marker = if is_sel { format!("{CYAN}❯{RESET}") } else { " ".into() };
    let date = format!("{DIM}{}{RESET}", date_of(doc));
    let draft_tag = if is_draft(doc) { format!("{YELLOW}*{RESET}") } else { String::new() };

    let fixed = 3 + visible_width(&date) + usize::from(!draft_tag.is_empty()) + 2;
    let title_text = truncate(&doc.title, w.saturating_sub(fixed).max(4));
    let styled = if is_sel { format!("{BOLD}{title_text}{RESET}") } else { title_text };

    let left = format!(" {marker} {styled}{draft_tag}");
    let spacer = w.saturating_sub(visible_width(&left) + visible_width(&date) + 1).max(1);
    truncate(&format!("{left}{}{date} ", " ".repeat(spacer)), w)
}

pub fn layout(state: &LayoutState<'_>, width: usize, height: usize, ctx: &LayoutContext<'_>) -> Vec<String> {
    let w = width.max(20);
    let h = height.max(6);

    let two_column = w >= TWO_COLUMN_MIN_WIDTH;
    let left_w = if two_column { left_width_for(w) } else { w };
    let right_w = if two_column { w - left_w - 1 } else { 0 };
    let body_rows = h.saturating_sub(CHROME_ROWS).max(1);

    let mut lines = Vec::with_capacity(h);

    // Header
    let title = format!("{BOLD} GhostHunter{RESET}");
    let site = format!("{DIM}{} {RESET}", ctx.site);
    let gap = w.saturating_sub(visible_width(&title) + visible_width(&site)).max(1);
    lines.push(truncate(&format!("{title}{}{site}", " ".repeat(gap)), w));

    // Query line
    let count = state.hits.len();
    let count_text = format!("{DIM}{count} {}{RESET}", if count == 1 { "hit" } else { "hits" });
    let typed = if state.query.is_empty() { format!("{DIM}type to search{RESET}") } else { state.query.to_string() };
    let prompt = format!("{CYAN}❯{RESET} {typed}{GREEN}▌{RESET}");
    let q_gap = w.saturating_sub(1 + visible_width(&prompt) + visible_width(&count_text)).max(1);
    lines.push(truncate(&format!(" {prompt}{}{count_text}", " ".repeat(q_gap)), w));

    // Rule, with a junction where the divider starts
    lines.push(if two_column {
        format!("{DIM}{}┬{}{RESET}", "─".repeat(left_w), "─".repeat(right_w))
    } else {
        format!("{DIM}{}{RESET}", "─".repeat(w))
    });

    let (start, _) = window_for(state.selected, count, body_rows);
    let visible = &state.hits[start.min(count)..(start + body_rows).min(count)];

    // Article pane
    let terms = highlight_terms(state.query);
    let mut article: Vec<String> = Vec::new();
    if let Some(sel) = state.hits.get(state.selected).filter(|_| two_column) {
        let all = article_lines(sel, right_w.saturating_sub(2).max(1));
        let offset = state.preview_offset.min(all.len().saturating_sub(body_rows));
        article = all
            .iter()
            .enumerate()
            .skip(offset)
            .take(body_rows)
            .map(|(abs, l)| match abs {
                0 => format!(" {BOLD}{l}{RESET}"),
                1 => format!(" {DIM}{l}{RESET}"),
                2 => format!(" {CYAN}{}{RESET}", truncate(l, right_w.saturating_sub(1))),
                _ => format!(" {DIM}{}{RESET}", highlight(l, &terms)),
            })
            .collect();
    }

    for i in 0..body_rows {
        let mut left_cell = match visible.get(i) {
            None => " ".repeat(left_w),
            Some(hit) => {
                let is_sel = start + i == state.selected;
                let row = pad(&list_row(hit, is_sel, left_w), left_w);
                if is_sel { format!("{INVERT}{row}{RESET}") } else { row }
            }
        };
        if count == 0 && i == 0 {
            left_cell = pad(&truncate(&format!("   {DIM}No matches.{RESET}"), left_w), left_w);
        }
        if !two_column {
            lines.push(truncate(&left_cell, w));
            continue;
        }
        let right_cell = article.get(i).map(String::as_str).unwrap_or("");
        lines.push(format!("{left_cell}{DIM}│{RESET}{}", truncate(right_cell, right_w)));
    }

    // Footer
    let keys = match (ctx.flash, ctx.notice) {
        (Some(f), _) => format!("{GREEN} {f}{RESET}"),
        (None, Some(n)) => format!("{YELLOW} {n}{RESET}"),
        _ => format!(" {DIM}↵ copy   ⌥↵ markdown   ^O open   ^E edit   ⇧↑↓ scroll   ^C quit{RESET}"),
    };
    lines.push(truncate(&keys, w));

    lines.truncate(h);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{DocStatus, sample_doc};

    fn doc() -> GhostDoc {
        let mut d = sample_doc("a", "Vision Pro, one year later");
        d.url = Some("https://birchtree.me/blog/v/".into());
        d.editor_url = "https://birchtree.ghost.io/ghost/#/editor/post/a".into();
        d.tags = vec!["apple".into()];
        d
    }

    fn hit(d: GhostDoc, snippet: &str) -> SearchHit {
        SearchHit { doc: d, snippet: snippet.into(), score: -1.0 }
    }

    fn hits(n: usize) -> Vec<SearchHit> {
        (0..n)
            .map(|i| {
                let mut d = doc();
                d.id = format!("d{i}");
                d.title = format!("Post {i}");
                hit(d, "a matching passage")
            })
            .collect()
    }

    const CTX: LayoutContext<'static> = LayoutContext { site: "birchtree.ghost.io", notice: None, flash: None };

    fn render(query: &str, hs: &[SearchHit], selected: usize, offset: usize, w: usize, h: usize) -> Vec<String> {
        layout(&LayoutState { query, hits: hs, selected, preview_offset: offset }, w, h, &CTX)
    }

    fn plain(lines: &[String]) -> String {
        lines.iter().map(|l| strip_ansi(l)).collect::<Vec<_>>().join("\n")
    }

    fn right_of(row: &str) -> String {
        strip_ansi(row).split('│').nth(1).unwrap_or("").trim().to_string()
    }

    #[test]
    fn text_helpers() {
        assert_eq!(visible_width("\x1b[1mabc\x1b[0m"), 3);
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 10), "abc");
        assert_eq!(truncate("abcdef", 1), "…");
        assert_eq!(truncate("abcdef", 0), "");
        assert_eq!(pad("ab", 5), "ab   ");
        assert_eq!(strip_ansi(&pad("\x1b[1mab\x1b[0m", 5)), "ab   ");
        assert_eq!(wrap("one two three four", 9, 5), ["one two", "three", "four"]);
        assert_eq!(wrap("one two three four", 9, 1).len(), 1);
        assert_eq!(wrap("abcdefghij", 4, 5), ["abcd", "efgh", "ij"]);
        assert!(wrap("", 10, 3).is_empty());
    }

    #[test]
    fn window_for_cases() {
        assert_eq!(window_for(0, 5, 10), (0, 5));
        assert_eq!(window_for(0, 100, 10), (0, 10));
        assert_eq!(window_for(50, 100, 10), (45, 55));
        assert_eq!(window_for(99, 100, 10), (90, 100));
        assert_eq!(window_for(0, 0, 10), (0, 0));
    }

    #[test]
    fn exact_height_and_width() {
        let hs = hits(30);
        for h in [8, 12, 24, 40, 60] {
            assert_eq!(render("vision", &hs, 0, 0, 80, h).len(), h);
        }
        for w in [20, 40, 80, 200] {
            for line in render("vision", &hs, 0, 0, w, 24) {
                assert!(visible_width(&line) <= w, "{w}: {:?}", strip_ansi(&line));
            }
        }
        let mut long = doc();
        long.title = "A".repeat(500);
        for line in render("x", &[hit(long, "")], 0, 0, 60, 24) {
            assert!(visible_width(&line) <= 60);
        }
        let tiny = render("vision", &hs, 0, 0, 20, 8);
        assert_eq!(tiny.len(), 8);
        for (w, h) in [(1, 1), (0, 0), (500, 200)] {
            render("vision", &hs, 0, 0, w, h);
        }
    }

    #[test]
    fn header_query_line_and_counts() {
        let out = render("vision", &hits(14), 0, 0, 100, 24);
        assert!(out[0].contains("GhostHunter") && out[0].contains("birchtree.ghost.io"));
        assert!(strip_ansi(&out[1]).contains("vision") && strip_ansi(&out[1]).contains("14 hits"));
        let single = strip_ansi(&render("vision", &hits(1), 0, 0, 100, 24)[1]);
        assert!(single.contains("1 hit") && !single.contains("1 hits"));
        assert!(plain(&render("zzz", &[], 0, 0, 100, 24)).contains("No matches"));
    }

    #[test]
    fn article_pane_content() {
        let mut second = doc();
        second.id = "b".into();
        second.title = "Second".into();
        let mut first = doc();
        first.title = "First".into();
        let out = plain(&render("vision", &[hit(first, ""), hit(second, "")], 1, 0, 100, 24));
        assert!(out.contains("Second") && out.contains("https://birchtree.me/blog/v/"));

        let mut d = doc();
        d.plaintext = format!("The opening sentence of the article. {}", "Filler prose. ".repeat(40));
        assert!(plain(&render("vision", &[hit(d, "")], 0, 0, 110, 30)).contains("The opening sentence of the article"));

        let mut draft = doc();
        draft.status = DocStatus::Draft;
        draft.url = None;
        assert!(plain(&render("x", &[hit(draft, "")], 0, 0, 100, 24)).contains("ghost.io/ghost/#/editor/post/a"));

        assert!(plain(&render("x", &[hit(doc(), "")], 0, 0, 110, 30)).contains("This post has no body text"));
    }

    #[test]
    fn article_pane_scrolls_and_clamps() {
        let mut d = doc();
        d.plaintext = (0..200).map(|i| format!("sentinel{i} filler words here")).collect::<Vec<_>>().join(" ");
        let hs = [hit(d, "")];
        let top = plain(&render("x", &hs, 0, 0, 110, 30));
        let down = plain(&render("x", &hs, 0, 20, 110, 30));
        assert!(top.contains("sentinel0 ") && !down.contains("sentinel0 "));

        let mut short = doc();
        short.plaintext = "a short body".into();
        assert!(plain(&render("x", &[hit(short, "")], 0, 9999, 110, 30)).contains("a short body"));
    }

    #[test]
    fn highlighting() {
        let mut d = doc();
        d.plaintext = "a paragraph mentioning Vision in the middle".into();
        let out = render("vision", &[hit(d, "")], 0, 0, 110, 30).join("\n");
        assert!(out.contains(&format!("{MARK}Vision{RESET}")));
        assert_eq!(highlight_terms(r#"tag:apple -"vision pro" ab a TITLE:x"#), ["vision", "pro", "ab"]);
    }

    #[test]
    fn blank_article_rows_stay_blank() {
        let mut d = doc();
        d.plaintext = "one short line".into();
        let out = render("x", &[hit(d, "")], 0, 0, 110, 30);
        for row in &out[3 + 6..out.len() - 1] {
            assert_eq!(right_of(row), "");
        }
        let out = render("zzz", &[], 0, 0, 110, 30);
        for row in &out[3..out.len() - 1] {
            assert_eq!(right_of(row), "");
        }
    }

    #[test]
    fn columns_divider_and_footer() {
        assert!(plain(&render("v", &hits(5), 0, 0, 100, 24)).contains('│'));
        assert!(!plain(&render("v", &hits(5), 0, 0, 40, 24)).contains('│'));
        let out = render("v", &hits(30), 0, 0, 100, 24);
        for row in &out[3..out.len() - 1] {
            assert!(row.contains('│'));
        }
        assert!(strip_ansi(out.last().unwrap()).contains("copy"));

        let hs = hits(3);
        let st = LayoutState { query: "v", hits: &hs, selected: 0, preview_offset: 0 };
        let flash = layout(&st, 100, 24, &LayoutContext { flash: Some("Copied the URL"), ..CTX });
        assert!(strip_ansi(flash.last().unwrap()).contains("Copied the URL"));
        let notice = layout(&st, 100, 24, &LayoutContext { notice: Some("Offline. Index last updated 2 days ago."), ..CTX });
        assert!(strip_ansi(notice.last().unwrap()).contains("Offline"));
    }

    #[test]
    fn selected_row_is_inverted() {
        let out = render("v", &hits(5), 2, 0, 80, 24);
        let inverted: Vec<_> = out.iter().filter(|l| l.contains(INVERT)).collect();
        assert_eq!(inverted.len(), 1);
        assert!(strip_ansi(inverted[0]).contains("Post 2"));
    }
}
