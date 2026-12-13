//! Turns a raw user query into filters plus an FTS5 MATCH expression.
//!
//! The central safety property: every term is wrapped in double quotes with any
//! internal quote doubled. Inside an FTS5 string literal nothing is an operator,
//! so no input can produce a syntax error.

use crate::types::{DocStatus, DocType, ParsedQuery};

struct Token {
    text: String,
    /// True when the user explicitly quoted this token.
    quoted: bool,
}

/// Splits on whitespace but keeps double-quoted runs together. An unterminated
/// quote simply runs to the end of input rather than being an error.
fn tokenize(input: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut buf = String::new();
    let mut in_quotes = false;
    let mut quoted_run = false;

    for ch in input.chars() {
        if ch == '"' {
            if in_quotes {
                // Closing quote ends the token even if it is empty.
                in_quotes = false;
                if !buf.is_empty() {
                    tokens.push(Token { text: std::mem::take(&mut buf), quoted: true });
                }
                quoted_run = false;
            } else {
                // An opening quote starts a fresh quoted run.
                if !buf.is_empty() {
                    tokens.push(Token { text: std::mem::take(&mut buf), quoted: quoted_run });
                }
                in_quotes = true;
                quoted_run = true;
            }
            continue;
        }
        if !in_quotes && ch.is_whitespace() {
            if !buf.is_empty() {
                tokens.push(Token { text: std::mem::take(&mut buf), quoted: quoted_run });
            }
            quoted_run = false;
            continue;
        }
        buf.push(ch);
    }

    // Unterminated quote: treat whatever accumulated as a normal token.
    if !buf.is_empty() {
        tokens.push(Token { text: buf, quoted: false });
    }
    tokens
}

/// Escape for use inside an FTS5 double-quoted string.
fn fts_string(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

fn all_digits(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit())
}

/// Accepts `2023`, `2023-06`, or `2023-06-15` and normalizes to a full ISO date.
fn normalize_date(value: &str) -> Option<String> {
    let parts: Vec<&str> = value.split('-').collect();
    match parts.as_slice() {
        [y] if all_digits(y, 4) => Some(format!("{y}-01-01")),
        [y, m] if all_digits(y, 4) && all_digits(m, 2) => Some(format!("{y}-{m}-01")),
        [y, m, d] if all_digits(y, 4) && all_digits(m, 2) && all_digits(d, 2) => {
            Some(format!("{y}-{m}-{d}"))
        }
        _ => None,
    }
}

/// Returns true when the value was valid and the filter was set.
fn apply_filter(target: &mut ParsedQuery, key: &str, value: &str) -> bool {
    match key {
        "tag" => {
            target.tag = Some(value.to_string());
            true
        }
        "before" | "after" => match normalize_date(value) {
            Some(d) => {
                if key == "before" {
                    target.before = Some(d);
                } else {
                    target.after = Some(d);
                }
                true
            }
            None => false,
        },
        "status" => match DocStatus::parse(&value.to_lowercase()) {
            Some(s) => {
                target.status = Some(s);
                true
            }
            None => false,
        },
        "type" => match DocType::parse(&value.to_lowercase()) {
            Some(t) => {
                target.doc_type = Some(t);
                true
            }
            None => false,
        },
        _ => false,
    }
}

/// `prefix_last_term` treats the final positive term as a prefix so results
/// narrow while typing. Never applied to a quoted phrase or a negation.
pub fn parse_query(input: &str, prefix_last_term: bool) -> ParsedQuery {
    let mut result = ParsedQuery::default();
    let mut positives: Vec<(String, bool)> = Vec::new();
    let mut negatives: Vec<String> = Vec::new();

    for Token { text, quoted } in tokenize(input) {
        // A quoted token is always literal content, never a filter.
        if !quoted {
            if let Some(colon) = text.find(':').filter(|&c| c > 0) {
                let key = text[..colon].to_lowercase();
                let value = &text[colon + 1..];
                if !value.is_empty() {
                    if key == "title" {
                        positives.push((format!("title:{}", fts_string(value)), true));
                        continue;
                    }
                    if apply_filter(&mut result, &key, value) {
                        continue;
                    }
                    // Fall through: an invalid value stays a search term.
                }
            }

            if let Some(rest) = text.strip_prefix('-').filter(|r| !r.is_empty()) {
                negatives.push(fts_string(rest));
                continue;
            }
        }
        positives.push((fts_string(&text), quoted));
    }

    if prefix_last_term {
        if let Some(last) = positives.last_mut() {
            // A prefix operator is meaningless on a closed phrase.
            if !last.1 {
                last.0.push('*');
            }
        }
    }

    let mut fts = positives.iter().map(|p| p.0.as_str()).collect::<Vec<_>>().join(" AND ");

    // FTS5 has no standalone NOT, so negations need something to subtract from.
    if !fts.is_empty() {
        for n in &negatives {
            fts.push_str(" NOT ");
            fts.push_str(n);
        }
    }

    result.fts = fts;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fts(s: &str) -> String {
        parse_query(s, false).fts
    }

    #[test]
    fn bare_words_become_and_joined_quoted_terms() {
        assert_eq!(fts("vision pro"), r#""vision" AND "pro""#);
    }

    #[test]
    fn quoted_phrases_stay_together() {
        assert_eq!(fts(r#""one year later""#), r#""one year later""#);
    }

    #[test]
    fn filters_are_extracted() {
        let q = parse_query("keyboard tag:apple after:2024 status:draft type:page", false);
        assert_eq!(q.fts, r#""keyboard""#);
        assert_eq!(q.tag.as_deref(), Some("apple"));
        assert_eq!(q.after.as_deref(), Some("2024-01-01"));
        assert_eq!(q.status, Some(DocStatus::Draft));
        assert_eq!(q.doc_type, Some(DocType::Page));
    }

    #[test]
    fn partial_dates_normalize() {
        assert_eq!(parse_query("x before:2023-06", false).before.as_deref(), Some("2023-06-01"));
        assert_eq!(parse_query("x after:2023", false).after.as_deref(), Some("2023-01-01"));
        assert_eq!(parse_query("x after:2023-06-15", false).after.as_deref(), Some("2023-06-15"));
    }

    #[test]
    fn invalid_filter_values_become_terms() {
        let q = parse_query("after:banana", false);
        assert_eq!(q.after, None);
        assert_eq!(q.fts, r#""after:banana""#);
        let q = parse_query("status:nonsense", false);
        assert_eq!(q.status, None);
        assert_eq!(q.fts, r#""status:nonsense""#);
    }

    #[test]
    fn negation() {
        assert_eq!(fts("ipad -mini"), r#""ipad" NOT "mini""#);
        assert_eq!(fts("ipad -mini -pro"), r#""ipad" NOT "mini" NOT "pro""#);
        assert_eq!(fts("-mini"), "");
        assert_eq!(fts("a -"), r#""a" AND "-""#);
    }

    #[test]
    fn title_filter() {
        assert_eq!(fts("title:nonogram"), r#"title:"nonogram""#);
        assert_eq!(fts("title:nonogram app"), r#"title:"nonogram" AND "app""#);
    }

    #[test]
    fn unbalanced_quotes_and_operators_are_neutralized() {
        assert_eq!(fts(r#"say "hello"#), r#""say" AND "hello""#);
        assert_eq!(fts("a* OR b NEAR c"), r#""a*" AND "OR" AND "b" AND "NEAR" AND "c""#);
        assert_eq!(fts(r#"say"what"#), r#""say" AND "what""#);
    }

    #[test]
    fn every_expression_has_balanced_quotes() {
        let inputs = [
            r#"say "hello"#, "\"", "\"\"", "\"\"\"\"\"\"", "a*", "OR", "NEAR/2", "(((",
            r#"a"b"c"#, "- ", "-", "tag:", "title:", r#"x -"y"#, "\\", "^caret", "{brace}",
            "a:b:c",
        ];
        for i in inputs {
            let f = fts(i);
            assert_eq!(f.matches('"').count() % 2, 0, "unbalanced for {i:?}: {f}");
        }
    }

    #[test]
    fn empty_input() {
        assert_eq!(fts(""), "");
        assert_eq!(fts("   "), "");
        assert_eq!(fts("tag:apple"), "");
    }

    #[test]
    fn filter_with_empty_value_is_a_term() {
        assert_eq!(fts("tag:"), r#""tag:""#);
        assert_eq!(parse_query("tag:", false).tag, None);
    }

    #[test]
    fn prefix_last_term() {
        assert_eq!(parse_query("nonog", true).fts, r#""nonog"*"#);
        assert_eq!(parse_query("vision pr", true).fts, r#""vision" AND "pr"*"#);
        assert_eq!(parse_query(r#""exact phrase""#, true).fts, r#""exact phrase""#);
        assert_eq!(parse_query("ipad -mini", true).fts, r#""ipad"* NOT "mini""#);
    }

    #[test]
    fn misc() {
        assert_eq!(fts("author:matt"), r#""author:matt""#);
        assert_eq!(parse_query("TAG:apple", false).tag.as_deref(), Some("apple"));
        assert_eq!(parse_query("Status:Draft", false).status, Some(DocStatus::Draft));
        assert_eq!(fts("  vision    pro  "), r#""vision" AND "pro""#);
    }
}
