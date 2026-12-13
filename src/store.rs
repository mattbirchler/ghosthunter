//! The local SQLite index. The schema is identical to the TypeScript version, so
//! both builds can read and write the same `index.db`.

use std::collections::HashSet;

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};

use crate::error::Result;
use crate::types::{DocStatus, DocType, GhostDoc, ParsedQuery, SearchHit};

/// BM25 column weights: title, plaintext, tags. Title is weighted far above
/// body so a post actually titled "Vision Pro, one year later" beats one that
/// mentions it in passing.
const BM25_WEIGHTS: &str = "10.0, 1.0, 3.0";

const SNIPPET_OPEN: &str = "[";
const SNIPPET_CLOSE: &str = "]";
const SNIPPET_ELLIPSIS: &str = "…";
const SNIPPET_TOKENS: u32 = 12;

/// Length of the fallback snippet used when there is no text query to match.
const PLAIN_SNIPPET_CHARS: u32 = 160;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS documents (
  id TEXT PRIMARY KEY,
  type TEXT NOT NULL,
  status TEXT NOT NULL,
  title TEXT NOT NULL,
  slug TEXT NOT NULL,
  url TEXT,
  editor_url TEXT NOT NULL,
  plaintext TEXT NOT NULL DEFAULT '',
  tags TEXT NOT NULL DEFAULT '',
  published_at TEXT,
  updated_at TEXT NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS documents_fts USING fts5(
  title, plaintext, tags,
  content='documents',
  content_rowid='rowid',
  tokenize='porter unicode61'
);

CREATE TABLE IF NOT EXISTS meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TRIGGER IF NOT EXISTS documents_ai AFTER INSERT ON documents BEGIN
  INSERT INTO documents_fts(rowid, title, plaintext, tags)
  VALUES (new.rowid, new.title, new.plaintext, new.tags);
END;

CREATE TRIGGER IF NOT EXISTS documents_ad AFTER DELETE ON documents BEGIN
  INSERT INTO documents_fts(documents_fts, rowid, title, plaintext, tags)
  VALUES ('delete', old.rowid, old.title, old.plaintext, old.tags);
END;

CREATE TRIGGER IF NOT EXISTS documents_au AFTER UPDATE ON documents BEGIN
  INSERT INTO documents_fts(documents_fts, rowid, title, plaintext, tags)
  VALUES ('delete', old.rowid, old.title, old.plaintext, old.tags);
  INSERT INTO documents_fts(rowid, title, plaintext, tags)
  VALUES (new.rowid, new.title, new.plaintext, new.tags);
END;

CREATE INDEX IF NOT EXISTS documents_published_at ON documents(published_at DESC);
"#;

/// Columns selected for every search, in the order `row_to_hit` reads them.
const DOC_COLUMNS: &str = "d.id, d.type, d.status, d.title, d.slug, d.url, d.editor_url, \
                           d.plaintext, d.tags, d.published_at, d.updated_at";

fn row_to_hit(r: &Row<'_>) -> rusqlite::Result<SearchHit> {
    let tags: String = r.get(8)?;
    let doc_type: String = r.get(1)?;
    let status: String = r.get(2)?;
    let doc = GhostDoc {
        id: r.get(0)?,
        doc_type: DocType::parse(&doc_type).unwrap_or(DocType::Post),
        status: DocStatus::parse(&status).unwrap_or(DocStatus::Draft),
        title: r.get(3)?,
        slug: r.get(4)?,
        url: r.get(5)?,
        editor_url: r.get(6)?,
        plaintext: r.get(7)?,
        tags: if tags.is_empty() { vec![] } else { tags.split(',').map(String::from).collect() },
        published_at: r.get(9)?,
        updated_at: r.get(10)?,
    };
    Ok(SearchHit { doc, snippet: r.get(11)?, score: r.get(12)? })
}

/// Parameterized WHERE fragments shared by both query shapes, each prefixed
/// with AND, plus their bound values.
fn filter_clauses(q: &ParsedQuery) -> (String, Vec<String>) {
    let mut parts = Vec::new();
    let mut params = Vec::new();

    if let Some(tag) = &q.tag {
        // Wrap both sides in commas so "apple" cannot match "apple-tv".
        parts.push("AND (',' || d.tags || ',') LIKE ('%,' || ? || ',%')");
        params.push(tag.clone());
    }
    if let Some(status) = q.status {
        parts.push("AND d.status = ?");
        params.push(status.as_str().to_string());
    }
    if let Some(t) = q.doc_type {
        parts.push("AND d.type = ?");
        params.push(t.as_str().to_string());
    }
    if let Some(after) = &q.after {
        parts.push("AND d.published_at IS NOT NULL AND d.published_at >= ?");
        params.push(after.clone());
    }
    if let Some(before) = &q.before {
        parts.push("AND d.published_at IS NOT NULL AND d.published_at < ?");
        params.push(before.clone());
    }

    (parts.join(" "), params)
}

pub struct Store {
    db: Connection,
}

impl Store {
    pub fn open(path: &str) -> Result<Store> {
        let db = if path == ":memory:" {
            Connection::open_in_memory()?
        } else {
            let db = Connection::open(path)?;
            db.pragma_update(None, "journal_mode", "WAL")?;
            db.pragma_update(None, "synchronous", "NORMAL")?;
            db
        };
        db.execute_batch(SCHEMA)?;
        Ok(Store { db })
    }

    /// Insert or update documents in a single transaction. Callers sync one API
    /// page at a time so an interrupted sync keeps everything already committed.
    pub fn upsert(&mut self, docs: &[GhostDoc]) -> Result<(usize, usize)> {
        if docs.is_empty() {
            return Ok((0, 0));
        }
        let tx = self.db.transaction()?;
        let (mut added, mut updated) = (0, 0);
        {
            let mut exists = tx.prepare_cached("SELECT 1 FROM documents WHERE id = ?")?;
            let mut write = tx.prepare_cached(
                "INSERT INTO documents
                   (id, type, status, title, slug, url, editor_url, plaintext, tags, published_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(id) DO UPDATE SET
                   type = excluded.type,
                   status = excluded.status,
                   title = excluded.title,
                   slug = excluded.slug,
                   url = excluded.url,
                   editor_url = excluded.editor_url,
                   plaintext = excluded.plaintext,
                   tags = excluded.tags,
                   published_at = excluded.published_at,
                   updated_at = excluded.updated_at",
            )?;
            for d in docs {
                if exists.exists([&d.id])? {
                    updated += 1;
                } else {
                    added += 1;
                }
                write.execute(params![
                    d.id,
                    d.doc_type.as_str(),
                    d.status.as_str(),
                    d.title,
                    d.slug,
                    d.url,
                    d.editor_url,
                    d.plaintext,
                    d.tags.join(","),
                    d.published_at,
                    d.updated_at,
                ])?;
            }
        }
        tx.commit()?;
        Ok((added, updated))
    }

    pub fn search(&self, q: &ParsedQuery, limit: usize) -> Result<Vec<SearchHit>> {
        let (filter_sql, filter_params) = filter_clauses(q);
        let limit = Value::Integer(limit as i64);
        let filter_params: Vec<Value> = filter_params.into_iter().map(Value::Text).collect();

        if q.fts.is_empty() {
            // No text query: newest first with a plain leading excerpt.
            let sql = format!(
                "SELECT {DOC_COLUMNS},
                        substr(d.plaintext, 1, {PLAIN_SNIPPET_CHARS}) AS snip,
                        0.0 AS score
                 FROM documents d
                 WHERE 1 = 1 {filter_sql}
                 ORDER BY d.published_at DESC, d.updated_at DESC
                 LIMIT ?"
            );
            let mut stmt = self.db.prepare_cached(&sql)?;
            let args = filter_params.iter().chain(std::iter::once(&limit));
            let rows = stmt.query_map(params_from_iter(args), row_to_hit)?;
            return Ok(rows.collect::<rusqlite::Result<_>>()?);
        }

        let sql = format!(
            "SELECT {DOC_COLUMNS},
                    snippet(documents_fts, 1, '{SNIPPET_OPEN}', '{SNIPPET_CLOSE}', '{SNIPPET_ELLIPSIS}', {SNIPPET_TOKENS}) AS snip,
                    bm25(documents_fts, {BM25_WEIGHTS}) AS score
             FROM documents_fts
             JOIN documents d ON d.rowid = documents_fts.rowid
             WHERE documents_fts MATCH ? {filter_sql}
             ORDER BY score ASC
             LIMIT ?"
        );
        let mut stmt = self.db.prepare_cached(&sql)?;
        let fts = Value::Text(q.fts.clone());
        let args = std::iter::once(&fts).chain(filter_params.iter()).chain(std::iter::once(&limit));
        let rows = stmt.query_map(params_from_iter(args), row_to_hit)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn count(&self) -> Result<usize> {
        Ok(self.db.query_row("SELECT COUNT(*) FROM documents", [], |r| r.get::<_, i64>(0))? as usize)
    }

    pub fn all_ids(&self) -> Result<HashSet<String>> {
        let mut stmt = self.db.prepare("SELECT id FROM documents")?;
        let ids = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Drop every local row whose id is not in `keep`. Returns the number removed.
    pub fn delete_missing(&mut self, keep: &HashSet<String>) -> Result<usize> {
        let gone: Vec<String> = self.all_ids()?.into_iter().filter(|id| !keep.contains(id)).collect();
        if gone.is_empty() {
            return Ok(0);
        }
        let tx = self.db.transaction()?;
        {
            let mut del = tx.prepare("DELETE FROM documents WHERE id = ?")?;
            for id in &gone {
                del.execute([id])?;
            }
        }
        tx.commit()?;
        Ok(gone.len())
    }

    /// How many documents have no body text. Catches the silent failure where
    /// Ghost returns documents without plaintext, which would leave every body
    /// search returning nothing with no visible cause.
    pub fn empty_body_count(&self) -> Result<usize> {
        Ok(self
            .db
            .query_row("SELECT COUNT(*) FROM documents WHERE plaintext = ''", [], |r| r.get::<_, i64>(0))?
            as usize)
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT value FROM meta WHERE key = ?", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO meta(key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(id: &str) -> GhostDoc {
        GhostDoc {
            id: id.into(),
            doc_type: DocType::Post,
            status: DocStatus::Published,
            title: "Hello world".into(),
            slug: "hello".into(),
            url: Some("https://x.com/hello/".into()),
            editor_url: format!("https://x.com/ghost/#/editor/post/{id}"),
            plaintext: "the body text".into(),
            tags: vec![],
            published_at: Some("2024-01-01T00:00:00.000Z".into()),
            updated_at: "2024-01-01T00:00:00.000Z".into(),
        }
    }

    fn q(fts: &str) -> ParsedQuery {
        ParsedQuery { fts: fts.into(), ..Default::default() }
    }

    fn mem() -> Store {
        Store::open(":memory:").unwrap()
    }

    #[test]
    fn upsert_inserts_then_updates() {
        let mut s = mem();
        assert_eq!(s.upsert(&[doc("a")]).unwrap(), (1, 0));
        let mut changed = doc("a");
        changed.title = "Changed".into();
        assert_eq!(s.upsert(&[changed]).unwrap(), (0, 1));
        assert_eq!(s.count().unwrap(), 1);
        assert_eq!(s.search(&q("\"Changed\""), 10).unwrap()[0].doc.title, "Changed");
    }

    #[test]
    fn upsert_round_trips_every_field() {
        let mut s = mem();
        let mut d = doc("a");
        d.tags = vec!["apple".into(), "vision-pro".into()];
        d.status = DocStatus::Draft;
        d.url = None;
        d.published_at = None;
        s.upsert(&[d.clone()]).unwrap();
        assert_eq!(s.search(&q(""), 10).unwrap()[0].doc, d);
    }

    #[test]
    fn title_matches_outrank_body_matches() {
        let mut s = mem();
        let mut body = doc("body");
        body.title = "Unrelated".into();
        body.plaintext = "a passing mention of nonogram here".into();
        let mut title = doc("title");
        title.title = "Nonogram app".into();
        title.plaintext = "nothing relevant".into();
        s.upsert(&[body, title]).unwrap();
        assert_eq!(s.search(&q("\"nonogram\""), 10).unwrap()[0].doc.id, "title");
    }

    #[test]
    fn snippet_marks_match_and_stemming_works() {
        let mut s = mem();
        let mut d = doc("a");
        d.plaintext = "I still think the Vision Pro is interesting hardware while reading books".into();
        s.upsert(&[d]).unwrap();
        assert!(s.search(&q("\"vision\""), 10).unwrap()[0].snippet.contains("[Vision]"));
        assert_eq!(s.search(&q("\"read\""), 10).unwrap().len(), 1);
    }

    #[test]
    fn filters_narrow_results() {
        let mut s = mem();
        let mut a = doc("1");
        a.tags = vec!["apple".into()];
        a.published_at = Some("2024-06-01T00:00:00.000Z".into());
        let mut b = doc("2");
        b.tags = vec!["android".into()];
        b.status = DocStatus::Draft;
        b.published_at = None;
        let mut c = doc("3");
        c.tags = vec!["apple".into()];
        c.published_at = Some("2022-01-01T00:00:00.000Z".into());
        s.upsert(&[a, b, c]).unwrap();

        let with = |f: fn(&mut ParsedQuery)| {
            let mut pq = q("\"body\"");
            f(&mut pq);
            s.search(&pq, 10).unwrap().len()
        };
        assert_eq!(with(|p| p.tag = Some("apple".into())), 2);
        assert_eq!(with(|p| p.status = Some(DocStatus::Draft)), 1);
        assert_eq!(with(|p| p.after = Some("2023-01-01".into())), 1);
        assert_eq!(with(|p| p.before = Some("2023-01-01".into())), 1);
    }

    #[test]
    fn tag_filter_does_not_match_partial_tag() {
        let mut s = mem();
        let mut d = doc("1");
        d.tags = vec!["apple-tv".into()];
        s.upsert(&[d]).unwrap();
        let tagged = |t: &str| s.search(&ParsedQuery { tag: Some(t.into()), ..q("") }, 10).unwrap().len();
        assert_eq!(tagged("apple"), 0);
        assert_eq!(tagged("apple-tv"), 1);
    }

    #[test]
    fn type_filter_and_newest_first_and_limit() {
        let mut s = mem();
        let mut page = doc("2");
        page.doc_type = DocType::Page;
        page.published_at = Some("2025-01-01T00:00:00.000Z".into());
        s.upsert(&[doc("1"), page, doc("3")]).unwrap();
        let pages = s.search(&ParsedQuery { doc_type: Some(DocType::Page), ..q("") }, 10).unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].doc.id, "2");
        assert_eq!(s.search(&q(""), 10).unwrap()[0].doc.id, "2");
        assert_eq!(s.search(&q(""), 2).unwrap().len(), 2);
    }

    #[test]
    fn delete_missing_keeps_fts_consistent() {
        let mut s = mem();
        let mut a = doc("1");
        a.plaintext = "unique keyword alpha".into();
        let mut b = doc("2");
        b.plaintext = "unique keyword alpha".into();
        s.upsert(&[a, b]).unwrap();
        assert_eq!(s.search(&q("\"alpha\""), 10).unwrap().len(), 2);
        assert_eq!(s.delete_missing(&HashSet::from(["1".to_string()])).unwrap(), 1);
        assert_eq!(s.search(&q("\"alpha\""), 10).unwrap().len(), 1);
        assert_eq!(s.all_ids().unwrap(), HashSet::from(["1".to_string()]));
    }

    #[test]
    fn update_keeps_fts_consistent() {
        let mut s = mem();
        let mut d = doc("a");
        d.plaintext = "original wording".into();
        s.upsert(&[d.clone()]).unwrap();
        d.plaintext = "replacement wording".into();
        s.upsert(&[d]).unwrap();
        assert_eq!(s.search(&q("\"original\""), 10).unwrap().len(), 0);
        assert_eq!(s.search(&q("\"replacement\""), 10).unwrap().len(), 1);
    }

    #[test]
    fn empty_body_count_and_meta() {
        let mut s = mem();
        assert_eq!(s.empty_body_count().unwrap(), 0);
        let mut b = doc("2");
        b.plaintext = String::new();
        s.upsert(&[doc("1"), b]).unwrap();
        assert_eq!(s.empty_body_count().unwrap(), 1);

        assert_eq!(s.get_meta("last_sync_at").unwrap(), None);
        s.set_meta("last_sync_at", "2026-01-01").unwrap();
        s.set_meta("last_sync_at", "2026-02-02").unwrap();
        assert_eq!(s.get_meta("last_sync_at").unwrap().as_deref(), Some("2026-02-02"));
    }
}
