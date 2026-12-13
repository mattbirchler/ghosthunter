use crate::query::parse_query;
use crate::store::Store;
use crate::types::SearchHit;

pub const DEFAULT_LIMIT: usize = 50;

/// Parse a raw query and run it against the index.
///
/// `query.rs` already guarantees a valid FTS5 expression, so the fallback
/// should be unreachable. It exists because a search that fails mid-keystroke
/// would take the picker down with it, and a filters-only result is always
/// better than an error.
pub fn search(store: &Store, input: &str, limit: usize, prefix_last_term: bool) -> Vec<SearchHit> {
    let parsed = parse_query(input, prefix_last_term);
    store.search(&parsed, limit).unwrap_or_else(|_| {
        let filters_only = crate::types::ParsedQuery { fts: String::new(), ..parsed };
        store.search(&filters_only, limit).unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{DocStatus, DocType, GhostDoc};

    fn seed() -> Store {
        let mut s = Store::open(":memory:").unwrap();
        let mk = |id: &str, title: &str, body: &str, tag: &str, pub_at: &str| GhostDoc {
            id: id.into(),
            doc_type: DocType::Post,
            status: DocStatus::Published,
            title: title.into(),
            slug: id.into(),
            url: Some(format!("https://x.com/{id}/")),
            editor_url: format!("https://x.com/ghost/#/editor/post/{id}"),
            plaintext: body.into(),
            tags: vec![tag.into()],
            published_at: Some(pub_at.into()),
            updated_at: pub_at.into(),
        };
        s.upsert(&[
            mk("a", "Vision Pro, one year later", "still the most interesting hardware", "apple", "2025-02-11T00:00:00.000Z"),
            mk("b", "The Vision Pro is not a failure", "calling it a flop misreads Apple", "apple", "2024-06-03T00:00:00.000Z"),
            mk("c", "Android thoughts", "nothing about headsets", "android", "2023-01-05T00:00:00.000Z"),
        ])
        .unwrap();
        s
    }

    fn ids(hits: &[SearchHit]) -> Vec<&str> {
        hits.iter().map(|h| h.doc.id.as_str()).collect()
    }

    #[test]
    fn ranking_filters_and_negation() {
        let s = seed();
        assert_eq!(search(&s, "vision pro", 50, false)[0].doc.id, "a");
        assert_eq!(search(&s, "vision tag:apple after:2025", 50, false).len(), 1);
        assert_eq!(ids(&search(&s, "tag:apple", 50, false)), ["a", "b"]);
        assert_eq!(ids(&search(&s, "vision -failure", 50, false)), ["a"]);
        assert_eq!(search(&s, "vision", 50, false).len(), 2);
    }

    #[test]
    fn prefix_mode_empty_query_and_limit() {
        let s = seed();
        assert!(!search(&s, "visio", 50, true).is_empty());
        assert!(search(&s, "visio", 50, false).is_empty());
        assert_eq!(ids(&search(&s, "", 50, false)), ["a", "b", "c"]);
        assert_eq!(search(&s, "", 2, false).len(), 2);
        assert!(search(&s, "zzzzznotfound", 50, false).is_empty());
    }

    #[test]
    fn hostile_input_never_panics() {
        let s = seed();
        for bad in [
            "\"", "((", "*", "a NEAR/", "OR", "\"\"\"\"", "- ", "tag:", "AND", "NOT", "^", "{}",
            "a:b:c", "\\", "NEAR(a b", "\"unclosed", "-", "--", "* *", "title:", "status:",
            "before:", "after:99999999999",
        ] {
            search(&s, bad, 50, false);
            search(&s, bad, 50, true);
        }
    }
}
