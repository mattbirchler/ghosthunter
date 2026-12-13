use std::collections::HashSet;

use crate::error::Result;
use crate::ghost_client::{FetchPageOptions, PageSource};
use crate::store::Store;
use crate::types::{DocType, SyncResult};

const LAST_SYNC_KEY: &str = "last_sync_at";

#[derive(Default)]
pub struct SyncOptions<'a> {
    /// Ignore the watermark and walk every page.
    pub full: bool,
    /// Reconcile ids afterwards and drop anything the server no longer returns.
    pub prune: bool,
    pub on_progress: Option<&'a dyn Fn(&str)>,
}

/// The same timestamp format JavaScript's `toISOString` produces, so a
/// watermark written by either build reads the same in Ghost's filter.
pub fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn label(t: DocType, n: usize) -> String {
    if n == 1 { t.as_str().to_string() } else { format!("{}s", t.as_str()) }
}

/// Pull changes from Ghost into the local index.
///
/// Each API page is committed on its own, so an interrupted sync keeps
/// everything fetched so far. The watermark is captured before the first
/// request and only written after the last one succeeds, so anything edited
/// mid-sync is caught next time rather than missed.
pub fn sync(client: &dyn PageSource, store: &mut Store, opts: SyncOptions<'_>) -> Result<SyncResult> {
    let started_at = now_iso();
    let last_sync = store.get_meta(LAST_SYNC_KEY)?;
    let is_full = opts.full || last_sync.is_none();
    let progress = |m: &str| {
        if let Some(f) = opts.on_progress {
            f(m)
        }
    };

    let mut result = SyncResult::default();
    let mut counts = [0usize; 2];

    for (i, t) in DocType::ALL.into_iter().enumerate() {
        let filter = if is_full { None } else { last_sync.as_ref().map(|w| format!("updated_at:>'{w}'")) };
        let (mut page, mut pages) = (1, 1);

        while page <= pages {
            let res = client.fetch_page(&FetchPageOptions {
                doc_type: Some(t),
                page,
                filter: filter.clone(),
                order: (!is_full).then(|| "updated_at asc".to_string()),
                ..Default::default()
            })?;
            pages = res.pages.max(1);

            if !res.docs.is_empty() {
                let (added, updated) = store.upsert(&res.docs)?;
                result.added += added;
                result.updated += updated;
                counts[i] += res.docs.len();
            }
            if is_full && pages > 1 {
                progress(&format!("Syncing {}s, page {page} of {pages}", t.as_str()));
            }
            page += 1;
        }
    }

    if opts.prune {
        progress("Checking for deleted documents");
        let mut live = HashSet::new();
        for t in DocType::ALL {
            let (mut page, mut pages) = (1, 1);
            while page <= pages {
                let res = client.fetch_page(&FetchPageOptions {
                    doc_type: Some(t),
                    page,
                    fields_only: true,
                    ..Default::default()
                })?;
                pages = res.pages.max(1);
                live.extend(res.docs.into_iter().map(|d| d.id));
                page += 1;
            }
        }
        result.removed = store.delete_missing(&live)?;
    }

    // Only now that everything succeeded. An error above leaves the previous
    // watermark in place so the next run retries the same window.
    store.set_meta(LAST_SYNC_KEY, &started_at)?;

    progress(&format!(
        "Synced {} {} and {} {}.",
        counts[0],
        label(DocType::Post, counts[0]),
        counts[1],
        label(DocType::Page, counts[1])
    ));
    Ok(result)
}

pub fn last_sync_at(store: &Store) -> Option<String> {
    store.get_meta(LAST_SYNC_KEY).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::ghost_client::FetchPageResult;
    use crate::types::{DocStatus, GhostDoc};
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    fn mk(id: &str, updated: &str, t: DocType) -> GhostDoc {
        GhostDoc {
            id: id.into(),
            doc_type: t,
            status: DocStatus::Published,
            title: format!("Post {id}"),
            slug: id.into(),
            url: Some(format!("https://x.com/{id}/")),
            editor_url: format!("https://x.com/ghost/#/editor/{}/{id}", t.as_str()),
            plaintext: format!("body of {id}"),
            tags: vec![],
            published_at: Some(updated.into()),
            updated_at: updated.into(),
        }
    }

    fn post(id: &str, updated: &str) -> GhostDoc {
        mk(id, updated, DocType::Post)
    }

    const OLD: &str = "2024-01-01T00:00:00.000Z";
    const WATERMARK: &str = "2024-06-01T00:00:00.000Z";

    struct Fake {
        pages: HashMap<&'static str, Vec<Vec<GhostDoc>>>,
        calls: RefCell<Vec<FetchPageOptions>>,
    }

    impl Fake {
        fn new(posts: Vec<Vec<GhostDoc>>, pages: Vec<Vec<GhostDoc>>) -> Self {
            Fake { pages: HashMap::from([("post", posts), ("page", pages)]), calls: RefCell::new(vec![]) }
        }
        fn calls_for(&self, t: DocType) -> Vec<FetchPageOptions> {
            self.calls.borrow().iter().filter(|c| c.doc_type == Some(t)).cloned().collect()
        }
    }

    impl PageSource for Fake {
        fn fetch_page(&self, o: &FetchPageOptions) -> Result<FetchPageResult> {
            self.calls.borrow_mut().push(o.clone());
            let set = &self.pages[o.doc_type.unwrap().as_str()];
            let docs = set.get(o.page as usize - 1).cloned().unwrap_or_default();
            Ok(FetchPageResult { docs, pages: set.len() as u32, total: set.iter().flatten().count() as u64 })
        }
    }

    fn mem() -> Store {
        Store::open(":memory:").unwrap()
    }

    #[test]
    fn full_sync_walks_every_page() {
        let mut s = mem();
        let c = Fake::new(
            vec![vec![post("a", OLD)], vec![post("b", OLD)]],
            vec![vec![mk("c", OLD, DocType::Page)]],
        );
        let r = sync(&c, &mut s, SyncOptions { full: true, ..Default::default() }).unwrap();
        assert_eq!((r.added, r.updated), (3, 0));
        assert_eq!(s.count().unwrap(), 3);
        assert_eq!(c.calls_for(DocType::Post).len(), 2);
        assert_eq!(c.calls_for(DocType::Page).len(), 1);
        assert!(last_sync_at(&s).is_some());
    }

    #[test]
    fn incremental_sync_filters_and_counts_updates() {
        let mut s = mem();
        s.upsert(&[post("a", OLD)]).unwrap();
        s.set_meta(LAST_SYNC_KEY, WATERMARK).unwrap();
        let c = Fake::new(vec![vec![post("b", "2024-07-01T00:00:00.000Z"), post("a", "2024-07-01T00:00:00.000Z")]], vec![vec![]]);
        let r = sync(&c, &mut s, SyncOptions::default()).unwrap();
        assert_eq!((r.added, r.updated), (1, 1));
        assert_eq!(s.count().unwrap(), 2);
        assert_eq!(c.calls_for(DocType::Post)[0].filter.as_deref(), Some("updated_at:>'2024-06-01T00:00:00.000Z'"));
    }

    #[test]
    fn first_sync_is_full() {
        let mut s = mem();
        let c = Fake::new(vec![vec![post("a", OLD)]], vec![vec![]]);
        sync(&c, &mut s, SyncOptions::default()).unwrap();
        assert_eq!(c.calls.borrow()[0].filter, None);
    }

    #[test]
    fn prune_removes_missing_and_keeps_pages() {
        let mut s = mem();
        s.upsert(&[post("a", OLD), post("gone", OLD), mk("g", OLD, DocType::Page)]).unwrap();
        s.set_meta(LAST_SYNC_KEY, WATERMARK).unwrap();
        let c = Fake::new(vec![vec![post("a", OLD)]], vec![vec![mk("g", OLD, DocType::Page)]]);
        let r = sync(&c, &mut s, SyncOptions { prune: true, ..Default::default() }).unwrap();
        assert_eq!(r.removed, 1);
        assert!(c.calls.borrow().iter().any(|o| o.fields_only));
        assert_eq!(s.all_ids().unwrap(), HashSet::from(["a".to_string(), "g".to_string()]));
    }

    #[test]
    fn progress_is_reported_without_em_dashes() {
        let mut s = mem();
        let msgs = RefCell::new(Vec::<String>::new());
        let on = |m: &str| msgs.borrow_mut().push(m.into());
        let c = Fake::new(vec![vec![post("a", OLD)]], vec![vec![]]);
        sync(&c, &mut s, SyncOptions { full: true, on_progress: Some(&on), ..Default::default() }).unwrap();
        let msgs = msgs.borrow();
        assert!(!msgs.is_empty());
        assert!(msgs.iter().all(|m| !m.contains('—')));
        assert_eq!(msgs.last().unwrap(), "Synced 1 post and 0 pages.");
    }

    struct FailsOn(u32, Cell<u32>);

    impl PageSource for FailsOn {
        fn fetch_page(&self, _o: &FetchPageOptions) -> Result<FetchPageResult> {
            let n = self.1.get() + 1;
            self.1.set(n);
            if n == self.0 {
                return Err(Error::msg("network down"));
            }
            Ok(FetchPageResult { docs: vec![post(&format!("d{n}"), OLD)], pages: 3, total: 3 })
        }
    }

    #[test]
    fn failure_keeps_watermark_and_committed_pages() {
        let mut s = mem();
        s.set_meta(LAST_SYNC_KEY, WATERMARK).unwrap();
        assert!(sync(&FailsOn(2, Cell::new(0)), &mut s, SyncOptions { full: true, ..Default::default() }).is_err());
        assert_eq!(last_sync_at(&s).as_deref(), Some(WATERMARK));
        // The first page committed before the second failed.
        assert_eq!(s.count().unwrap(), 1);
    }

    #[test]
    fn watermark_is_taken_before_fetching() {
        let mut s = mem();
        let before = now_iso();
        let c = Fake::new(vec![vec![post("a", OLD)]], vec![vec![]]);
        sync(&c, &mut s, SyncOptions { full: true, ..Default::default() }).unwrap();
        let after = now_iso();
        let w = last_sync_at(&s).unwrap();
        assert!(w >= before && w <= after);
    }
}
