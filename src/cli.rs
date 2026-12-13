use std::io::{self, BufRead, IsTerminal, Write};
use std::sync::mpsc;
use std::thread;

use serde::Serialize;

use crate::config::{
    Config, config_dir, config_path, db_path, get_admin_key, load_config, normalize_site_url, save_config,
    set_admin_key,
};
use crate::error::Result;
use crate::ghost_client::{FetchPageOptions, GhostClient, PageSource};
use crate::picker::{PickerEvent, RunPickerOptions, markdown_link, run_picker};
use crate::platform::{copy_to_clipboard, open_in_browser};
use crate::search::{DEFAULT_LIMIT, search};
use crate::store::Store;
use crate::sync::{SyncOptions, last_sync_at, sync};
use crate::types::{DocType, PickerAction, SearchHit, link_for};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Exit codes. 2 means "not set up yet", distinct from a real failure.
pub const EXIT_OK: i32 = 0;
pub const EXIT_ERROR: i32 = 1;
pub const EXIT_NOT_CONFIGURED: i32 = 2;

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Search { query: String, json: bool, list: bool, offline: bool, limit: usize },
    Sync { full: bool, prune: bool },
    Init,
    Status,
    Help,
    Version,
}

pub fn parse_args(argv: &[String]) -> Command {
    let mut words: Vec<&str> = Vec::new();
    let (mut json, mut list, mut offline, mut full, mut prune, mut help, mut version) =
        (false, false, false, false, false, false, false);
    let mut limit = DEFAULT_LIMIT;

    let mut it = argv.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json = true,
            "--list" => list = true,
            "--offline" => offline = true,
            "--full" => full = true,
            "--prune" => prune = true,
            "--help" | "-h" => help = true,
            "--version" | "-v" => version = true,
            "--limit" => {
                if let Some(n) = it.next().and_then(|v| v.parse::<usize>().ok()).filter(|&n| n > 0) {
                    limit = n;
                }
            }
            w => words.push(w),
        }
    }

    if help {
        return Command::Help;
    }
    if version {
        return Command::Version;
    }
    // Only a lone word counts as a subcommand, so `ghosthunter status of the
    // union` searches rather than printing index stats.
    match words.as_slice() {
        ["sync"] => Command::Sync { full, prune },
        ["init"] => Command::Init,
        ["status"] => Command::Status,
        // No words is not an error: it opens the browser with an empty query.
        _ => Command::Search { query: words.join(" "), json, list, offline, limit },
    }
}

fn date_of(hit: &SearchHit) -> &str {
    crate::layout::date_of(&hit.doc)
}

pub fn format_list(hits: &[SearchHit]) -> String {
    if hits.is_empty() {
        return "No matches. Try fewer words, or drop any tag: and date filters.".into();
    }
    let mut lines = Vec::new();
    for (i, h) in hits.iter().enumerate() {
        let marker = if h.doc.status.is_public() { String::new() } else { format!(" [{}]", h.doc.status.as_str()) };
        lines.push(format!("{:>2}. {}{marker}  {}", i + 1, h.doc.title, date_of(h)));
        lines.push(format!("    {}", link_for(&h.doc)));
        let snip = h.snippet.split_whitespace().collect::<Vec<_>>().join(" ");
        if !snip.is_empty() {
            lines.push(format!("    {snip}"));
        }
        lines.push(String::new());
    }
    lines.join("\n").trim_end().to_string()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonHit<'a> {
    id: &'a str,
    #[serde(rename = "type")]
    doc_type: &'a str,
    status: &'a str,
    title: &'a str,
    slug: &'a str,
    link: &'a str,
    url: Option<&'a str>,
    editor_url: &'a str,
    tags: &'a [String],
    published_at: Option<&'a str>,
    updated_at: &'a str,
    snippet: &'a str,
    score: f64,
}

pub fn format_json(hits: &[SearchHit]) -> String {
    let rows: Vec<JsonHit<'_>> = hits
        .iter()
        .map(|h| JsonHit {
            id: &h.doc.id,
            doc_type: h.doc.doc_type.as_str(),
            status: h.doc.status.as_str(),
            title: &h.doc.title,
            slug: &h.doc.slug,
            link: link_for(&h.doc),
            url: h.doc.url.as_deref(),
            editor_url: &h.doc.editor_url,
            tags: &h.doc.tags,
            published_at: h.doc.published_at.as_deref(),
            updated_at: &h.doc.updated_at,
            snippet: &h.snippet,
            score: h.score,
        })
        .collect();
    serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".into())
}

fn help_text() -> String {
    format!(
        r#"GhostHunter {VERSION}
Search your own Ghost blog and get the link.

USAGE
  ghosthunter                    Open the browser (alias: ght)
  ghosthunter <query>            Open the browser on a search
  ghosthunter init               Set up the site URL and API key
  ghosthunter sync               Fetch what changed since the last sync
  ghosthunter status             Show index size and last sync time

The browser syncs in the background on open, so it starts instantly and
refreshes itself once new posts arrive.

OPTIONS
  --list          Print results instead of opening the picker
  --json          Print results as JSON
  --offline       Skip the automatic sync before searching
  --limit N       Return at most N results (default 50)
  --full          With sync: re-fetch everything
  --prune         With sync: drop posts deleted in Ghost
  -h, --help      Show this help
  -v, --version   Show the version

QUERY SYNTAX
  vision pro               Both words, ranked by relevance
  "one year later"         An exact phrase
  vision -failure          Exclude a word
  title:nonogram           Match in the title only
  tag:apple                Restrict to a tag
  after:2024               Published on or after a date
  before:2023-06           Published before a date
  status:draft             Only drafts (also: published, scheduled, sent)
  type:page                Only pages (also: post)

BROWSER KEYS
  up, down        Move the selection
  shift-up/down   Scroll the article text (also page up and page down)
  enter           Copy the URL
  opt-enter, ^L   Copy a markdown link
  ^O              Open the post in your browser
  ^E              Open the post in the Ghost editor
  ^U              Clear the query
  ^C, esc         Quit

Copying leaves the browser open, so you can grab several links in one go.
"#
    )
}

fn open_store() -> Result<Store> {
    Store::open(&db_path().to_string_lossy())
}

/// Ghost returning documents with no body text would make every body search
/// come back empty for no visible reason. Say so plainly instead.
fn warn_if_bodies_empty(store: &Store) -> Result<()> {
    let total = store.count()?;
    if total == 0 {
        return Ok(());
    }
    let empty = store.empty_body_count()?;
    if (empty as f64) < total as f64 * 0.9 {
        return Ok(());
    }
    eprint!(
        "\nWarning: {empty} of {total} documents came back with no body text.\n\
         Titles and tags are still searchable, but searching post contents will not work.\n\
         This usually means the Ghost version does not return the plaintext format.\n"
    );
    Ok(())
}

fn age_of(iso: &str) -> String {
    let Ok(then) = chrono::DateTime::parse_from_rfc3339(iso) else {
        return "at an unknown time".into();
    };
    let mins = (chrono::Utc::now() - then.with_timezone(&chrono::Utc)).num_minutes();
    let plural = |n: i64| if n == 1 { "" } else { "s" };
    if mins < 1 {
        return "just now".into();
    }
    if mins < 60 {
        return format!("{mins} minute{} ago", plural(mins));
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{hours} hour{} ago", plural(hours));
    }
    let days = hours / 24;
    format!("{days} day{} ago", plural(days))
}

fn offline_notice(store: &Store) -> String {
    match last_sync_at(store) {
        None => "Offline. The index has not been built yet.".into(),
        Some(last) => format!("Offline. Index last updated {}.", age_of(&last)),
    }
}

fn not_configured() -> i32 {
    eprintln!("GhostHunter is not set up yet. Run: ghosthunter init");
    EXIT_NOT_CONFIGURED
}

fn human_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
    }
}

fn ask(prompt: &str) -> Result<String> {
    eprint!("{prompt}");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

fn run_init() -> Result<i32> {
    // Prompts cannot work against a pipe. Explain how to configure instead.
    if !io::stdin().is_terminal() {
        eprint!(
            "ghosthunter init needs an interactive terminal.\n\
             To configure without one, set GHOSTHUNTER_ADMIN_KEY and write the API URL to\n\
             {} as {{\"siteUrl\": \"https://yourblog.ghost.io\"}}, then run: ghosthunter sync --full\n",
            config_path().display()
        );
        return Ok(EXIT_ERROR);
    }

    eprint!("GhostHunter setup\n\n");
    eprint!(
        "In Ghost, go to Settings, then Integrations, then your custom integration\n\
         (or Add custom integration). Both values below are on that one screen.\n\n"
    );

    let existing = load_config();
    let url_prompt = match &existing {
        Some(c) => format!("API URL [{}]: ", c.site_url),
        None => "API URL (for example https://yourblog.ghost.io): ".into(),
    };
    let raw_url = ask(&url_prompt)?;
    let site_url = match (&existing, raw_url.is_empty()) {
        (Some(c), true) => normalize_site_url(&c.site_url)?,
        _ => normalize_site_url(&raw_url)?,
    };

    eprintln!("\nCopy the Admin API key, not the Content API key. It has a colon in it.");
    let key = ask("Admin API key: ")?;
    if key.is_empty() {
        eprintln!("No key entered. Setup cancelled.");
        return Ok(EXIT_ERROR);
    }
    if !key.contains(':') {
        eprint!(
            "\nThat looks like the Content API key. GhostHunter needs the Admin API key,\n\
             which is longer and has a colon in the middle.\n"
        );
        return Ok(EXIT_ERROR);
    }

    eprintln!("\nChecking the connection...");
    let client = GhostClient::new(&site_url, &key);
    let probe = client.fetch_page(&FetchPageOptions {
        doc_type: Some(DocType::Post),
        page: 1,
        limit: Some(1),
        ..Default::default()
    })?;
    eprintln!("Connected. Found {} posts.", probe.total);

    // Public URLs come from Ghost, not from the API URL entered above. On a
    // split setup those differ, so show a real one to confirm it is right.
    if let Some(url) = probe.docs.iter().find_map(|d| d.url.as_deref()) {
        eprintln!("Links will look like: {url}");
    }

    save_config(&Config { site_url })?;
    set_admin_key(&key)?;

    let mut store = open_store()?;
    eprintln!("\nBuilding the index. This runs once and takes a minute.");
    let on = |m: &str| eprintln!("  {m}");
    let r = sync(&client, &mut store, SyncOptions { full: true, on_progress: Some(&on), ..Default::default() })?;
    eprintln!("\nReady. Indexed {} documents.", r.added);
    warn_if_bodies_empty(&store)?;
    eprintln!("Try: ghosthunter <something you have written about>");
    Ok(EXIT_OK)
}

fn run_sync(full: bool, prune: bool) -> Result<i32> {
    let (Some(config), Some(key)) = (load_config(), get_admin_key()) else {
        return Ok(not_configured());
    };
    let mut store = open_store()?;
    let client = GhostClient::new(&config.site_url, &key);
    let on = |m: &str| eprintln!("{m}");
    let r = sync(&client, &mut store, SyncOptions { full, prune, on_progress: Some(&on) })?;
    eprintln!("Added {}, updated {}, removed {}.", r.added, r.updated, r.removed);
    if full {
        warn_if_bodies_empty(&store)?;
    }
    Ok(EXIT_OK)
}

fn run_status() -> Result<i32> {
    let Some(config) = load_config() else {
        return Ok(not_configured());
    };
    let store = open_store()?;
    let size = std::fs::metadata(db_path()).map(|m| m.len()).unwrap_or(0);
    let last = match last_sync_at(&store) {
        None => "never".into(),
        Some(l) => format!("{} ({l})", age_of(&l)),
    };
    eprintln!("Site:      {}", config.site_url);
    eprintln!("Documents: {}", store.count()?);
    eprintln!("Last sync: {last}");
    eprintln!("Index:     {} at {}", human_size(size), db_path().display());
    eprintln!("Config:    {}", config_dir().display());
    Ok(EXIT_OK)
}

fn perform(action: &PickerAction) -> Option<String> {
    let result = match action {
        PickerAction::CopyUrl(doc) => {
            let link = link_for(doc);
            copy_to_clipboard(link).map(|_| format!("Copied {link}"))
        }
        PickerAction::CopyMarkdown(doc) => copy_to_clipboard(&markdown_link(doc))
            .map(|_| format!("Copied markdown link to \"{}\"", doc.title)),
        PickerAction::Open(doc) => open_in_browser(link_for(doc)).map(|_| "Opened in your browser.".into()),
        PickerAction::Edit(doc) => open_in_browser(&doc.editor_url).map(|_| "Opened in the Ghost editor.".into()),
        PickerAction::Cancel => return None,
    };
    Some(result.unwrap_or_else(|e| e.0))
}

fn run_search(query: String, json: bool, list: bool, offline: bool, limit: usize) -> Result<i32> {
    let Some(config) = load_config() else {
        return Ok(not_configured());
    };
    let key = get_admin_key();
    let mut store = open_store()?;
    if store.count()? == 0 && key.is_none() {
        return Ok(not_configured());
    }

    let interactive = io::stdout().is_terminal() && !json && !list;
    let can_sync = !offline && key.is_some();

    // Non-interactive output has to wait for the sync, because a printed list
    // cannot be updated after the fact.
    if !interactive {
        let mut notice = None;
        if let (true, Some(k)) = (can_sync, &key) {
            let client = GhostClient::new(&config.site_url, k);
            if sync(&client, &mut store, SyncOptions::default()).is_err() {
                notice = Some(offline_notice(&store));
            }
        }
        let hits = search(&store, &query, limit, false);
        if let Some(n) = notice {
            eprintln!("{n}");
        }
        println!("{}", if json { format_json(&hits) } else { format_list(&hits) });
        return Ok(EXIT_OK);
    }

    // Interactive: open immediately against whatever is already indexed, then
    // sync on a background thread with its own database connection. WAL mode
    // lets the picker keep reading while the sync writes.
    let (tx, rx) = mpsc::channel();
    let mut notice = None;
    match (can_sync, key) {
        (true, Some(k)) => {
            let site = config.site_url.clone();
            thread::spawn(move || {
                let event = match open_store() {
                    Err(_) => PickerEvent::Notice(Some("Could not refresh the index.".into())),
                    Ok(mut bg) => match sync(&GhostClient::new(&site, &k), &mut bg, SyncOptions::default()) {
                        Ok(r) => {
                            let changed = r.added + r.updated + r.removed;
                            PickerEvent::Refresh((changed > 0).then(|| format!("Synced {changed} updated documents.")))
                        }
                        Err(_) => PickerEvent::Notice(Some(offline_notice(&bg))),
                    },
                };
                let _ = tx.send(event);
            });
        }
        (_, None) => notice = Some("Read only: no API key, searching the local index.".to_string()),
        _ => {}
    }

    let site = config.site_url.trim_start_matches("https://").trim_start_matches("http://").to_string();
    let run = |q: &str| search(&store, q, limit, true);
    run_picker(RunPickerOptions {
        initial_query: query,
        site,
        notice,
        run: &run,
        on_action: &perform,
        events: Some(rx),
    })?;
    Ok(EXIT_OK)
}

pub fn main(argv: &[String]) -> i32 {
    let outcome = match parse_args(argv) {
        Command::Help => {
            print!("{}", help_text());
            Ok(EXIT_OK)
        }
        Command::Version => {
            println!("{VERSION}");
            Ok(EXIT_OK)
        }
        Command::Init => run_init(),
        Command::Sync { full, prune } => run_sync(full, prune),
        Command::Status => run_status(),
        Command::Search { query, json, list, offline, limit } => run_search(query, json, list, offline, limit),
    };
    outcome.unwrap_or_else(|e| {
        eprintln!("{e}");
        EXIT_ERROR
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{DocStatus, sample_doc};

    fn args(a: &[&str]) -> Command {
        parse_args(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    fn search_of(c: Command) -> (String, bool, bool, bool, usize) {
        match c {
            Command::Search { query, json, list, offline, limit } => (query, json, list, offline, limit),
            other => panic!("expected search, got {other:?}"),
        }
    }

    #[test]
    fn parses_commands_and_flags() {
        assert_eq!(search_of(args(&["vision", "pro"])).0, "vision pro");
        assert_eq!(args(&["init"]), Command::Init);
        assert_eq!(args(&["status"]), Command::Status);
        assert_eq!(args(&["sync", "--full", "--prune"]), Command::Sync { full: true, prune: true });
        let (q, json, _, offline, _) = search_of(args(&["--json", "vision", "--offline"]));
        assert_eq!((q.as_str(), json, offline), ("vision", true, true));
        assert_eq!(search_of(args(&["x", "--limit", "5"])).4, 5);
        assert_eq!(search_of(args(&["x", "--limit", "nope"])).4, 50);
        assert_eq!(search_of(args(&[])).0, "");
        assert_eq!(args(&["--help"]), Command::Help);
        assert_eq!(args(&["-h"]), Command::Help);
        assert_eq!(args(&["--version"]), Command::Version);
        assert_eq!(search_of(args(&["status", "of", "the", "union"])).0, "status of the union");
        assert!(matches!(args(&["status:draft"]), Command::Search { .. }));
        let (q, json, ..) = search_of(args(&["--json"]));
        assert!(q.is_empty() && json);
    }

    fn hit(status: DocStatus) -> SearchHit {
        let mut d = sample_doc("a", "Vision Pro, one year later");
        d.url = Some("https://x.com/v/".into());
        d.published_at = Some("2025-02-11T00:00:00.000Z".into());
        d.status = status;
        SearchHit { doc: d, snippet: "a  [matching]\n passage".into(), score: -1.5 }
    }

    #[test]
    fn list_output() {
        let out = format_list(&[hit(DocStatus::Published)]);
        assert!(out.contains("Vision Pro, one year later") && out.contains("https://x.com/v/"));
        assert!(out.contains("2025-02-11") && out.contains("a [matching] passage"));
        assert!(!out.contains('—'));
        let draft = format_list(&[hit(DocStatus::Draft)]);
        assert!(draft.contains("[draft]") && draft.contains("ghost/#/editor/post/a"));
        let none = format_list(&[]);
        assert!(none.contains("No matches") && !none.contains('—'));
    }

    #[test]
    fn json_output() {
        let v: serde_json::Value = serde_json::from_str(&format_json(&[hit(DocStatus::Published)])).unwrap();
        assert_eq!(v.as_array().unwrap().len(), 1);
        assert_eq!(v[0]["link"], "https://x.com/v/");
        assert_eq!(v[0]["editorUrl"], "https://example.com/ghost/#/editor/post/a");
        assert_eq!(v[0]["type"], "post");
    }
}
