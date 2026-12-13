//! Shared types. No logic beyond `link_for`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocType {
    Post,
    Page,
}

impl DocType {
    pub const ALL: [DocType; 2] = [DocType::Post, DocType::Page];

    pub fn as_str(self) -> &'static str {
        match self {
            DocType::Post => "post",
            DocType::Page => "page",
        }
    }

    pub fn parse(s: &str) -> Option<DocType> {
        match s {
            "post" => Some(DocType::Post),
            "page" => Some(DocType::Page),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocStatus {
    Published,
    Draft,
    Scheduled,
    Sent,
}

impl DocStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            DocStatus::Published => "published",
            DocStatus::Draft => "draft",
            DocStatus::Scheduled => "scheduled",
            DocStatus::Sent => "sent",
        }
    }

    pub fn parse(s: &str) -> Option<DocStatus> {
        match s {
            "published" => Some(DocStatus::Published),
            "draft" => Some(DocStatus::Draft),
            "scheduled" => Some(DocStatus::Scheduled),
            "sent" => Some(DocStatus::Sent),
            _ => None,
        }
    }

    pub fn is_public(self) -> bool {
        matches!(self, DocStatus::Published | DocStatus::Sent)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GhostDoc {
    pub id: String,
    pub doc_type: DocType,
    pub status: DocStatus,
    pub title: String,
    pub slug: String,
    /// Public URL. None for anything not publicly visible.
    pub url: Option<String>,
    /// Always available, even for drafts.
    pub editor_url: String,
    pub plaintext: String,
    pub tags: Vec<String>,
    pub published_at: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedQuery {
    /// A safe FTS5 MATCH expression. Empty means "no text query".
    pub fts: String,
    pub tag: Option<String>,
    pub before: Option<String>,
    pub after: Option<String>,
    pub status: Option<DocStatus>,
    pub doc_type: Option<DocType>,
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub doc: GhostDoc,
    pub snippet: String,
    pub score: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncResult {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PickerAction {
    CopyUrl(GhostDoc),
    CopyMarkdown(GhostDoc),
    Open(GhostDoc),
    Edit(GhostDoc),
    Cancel,
}

/// The URL worth putting on the clipboard. Drafts and scheduled posts have no
/// public URL, so they resolve to the Ghost editor instead of a dead link.
pub fn link_for(doc: &GhostDoc) -> &str {
    if doc.status.is_public() {
        doc.url.as_deref().unwrap_or(&doc.editor_url)
    } else {
        &doc.editor_url
    }
}

#[cfg(test)]
pub(crate) fn sample_doc(id: &str, title: &str) -> GhostDoc {
    GhostDoc {
        id: id.into(),
        doc_type: DocType::Post,
        status: DocStatus::Published,
        title: title.into(),
        slug: id.into(),
        url: Some(format!("https://example.com/{id}/")),
        editor_url: format!("https://example.com/ghost/#/editor/post/{id}"),
        plaintext: String::new(),
        tags: vec![],
        published_at: Some("2025-01-01T00:00:00.000Z".into()),
        updated_at: "2025-01-01T00:00:00.000Z".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_links_to_public_url() {
        let d = sample_doc("a", "A");
        assert_eq!(link_for(&d), "https://example.com/a/");
    }

    #[test]
    fn drafts_link_to_editor() {
        let mut d = sample_doc("a", "A");
        d.status = DocStatus::Draft;
        assert_eq!(link_for(&d), d.editor_url);
    }

    #[test]
    fn published_without_url_falls_back_to_editor() {
        let mut d = sample_doc("a", "A");
        d.url = None;
        assert_eq!(link_for(&d), d.editor_url);
    }
}
