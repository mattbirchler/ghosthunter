use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

use crate::error::{Error, Result};
use crate::types::{DocStatus, DocType, GhostDoc};

/// Ghost Admin API tokens are short lived by design.
const TOKEN_TTL_SECONDS: u64 = 300;
/// Ghost caps page size at 100.
const MAX_PAGE_SIZE: u32 = 100;
const ACCEPT_VERSION: &str = "v5.0";
/// Backoff between retries. Length also sets the retry count.
const DEFAULT_RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(500), Duration::from_millis(1500)];
const TIMEOUT: Duration = Duration::from_secs(30);

/// Sign a Ghost Admin API JWT. The key is `id:secret` where the secret is hex.
pub fn sign_jwt(admin_key: &str) -> Result<String> {
    let (id, secret) = match admin_key.split(':').collect::<Vec<_>>().as_slice() {
        [id, secret] if !id.is_empty() && !secret.is_empty() => (*id, *secret),
        _ => return Err(Error::msg("Invalid Admin API key: expected the id:secret form.")),
    };
    let secret = hex::decode(secret)
        .map_err(|_| Error::msg("Invalid Admin API key: the secret half is not hexadecimal."))?;

    let iat = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let header = URL_SAFE_NO_PAD.encode(json!({ "alg": "HS256", "typ": "JWT", "kid": id }).to_string());
    let payload = URL_SAFE_NO_PAD
        .encode(json!({ "iat": iat, "exp": iat + TOKEN_TTL_SECONDS, "aud": "/admin/" }).to_string());

    let signing_input = format!("{header}.{payload}");
    let mut mac = Hmac::<Sha256>::new_from_slice(&secret).expect("HMAC accepts any key length");
    mac.update(signing_input.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Ok(format!("{signing_input}.{sig}"))
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Map a raw Admin API object into our own shape.
pub fn map_doc(raw: &Value, doc_type: DocType, site_url: &str) -> Result<GhostDoc> {
    let id = raw
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::msg("Ghost returned a document missing an id."))?;

    // An unknown status is safer treated as a draft: it links to the editor
    // rather than to a URL that might not resolve.
    let status = DocStatus::parse(str_of(raw, "status")).unwrap_or(DocStatus::Draft);

    let tags = raw
        .get("tags")
        .and_then(Value::as_array)
        .map(|ts| {
            ts.iter().map(|t| str_of(t, "slug")).filter(|s| !s.is_empty()).map(String::from).collect()
        })
        .unwrap_or_default();

    let title = str_of(raw, "title");
    Ok(GhostDoc {
        id: id.to_string(),
        doc_type,
        status,
        title: if title.is_empty() { "(untitled)".into() } else { title.into() },
        slug: str_of(raw, "slug").into(),
        url: raw.get("url").and_then(Value::as_str).map(String::from),
        editor_url: format!("{site_url}/ghost/#/editor/{}/{id}", doc_type.as_str()),
        plaintext: str_of(raw, "plaintext").into(),
        tags,
        published_at: raw.get("published_at").and_then(Value::as_str).map(String::from),
        updated_at: str_of(raw, "updated_at").into(),
    })
}

#[derive(Debug, Clone, Default)]
pub struct FetchPageOptions {
    pub doc_type: Option<DocType>,
    pub page: u32,
    pub limit: Option<u32>,
    pub filter: Option<String>,
    pub order: Option<String>,
    /// Request only id and updated_at. Used by prune.
    pub fields_only: bool,
}

#[derive(Debug, Clone)]
pub struct FetchPageResult {
    pub docs: Vec<GhostDoc>,
    pub pages: u32,
    pub total: u64,
}

/// Anything that can hand back a page of documents. The real client talks to
/// Ghost; tests substitute a fake.
pub trait PageSource {
    fn fetch_page(&self, o: &FetchPageOptions) -> Result<FetchPageResult>;
}

/// The HTTP layer, split out so tests can stand in for the network.
/// `Err` means a network-level failure; any HTTP status comes back as `Ok`.
pub trait Transport {
    fn get(&self, url: &str, headers: &[(&str, &str)]) -> std::result::Result<(u16, String), String>;
}

pub struct UreqTransport {
    agent: ureq::Agent,
}

impl Default for UreqTransport {
    fn default() -> Self {
        UreqTransport { agent: ureq::AgentBuilder::new().timeout(TIMEOUT).build() }
    }
}

impl Transport for UreqTransport {
    fn get(&self, url: &str, headers: &[(&str, &str)]) -> std::result::Result<(u16, String), String> {
        let mut req = self.agent.get(url);
        for (k, v) in headers {
            req = req.set(k, v);
        }
        match req.call() {
            Ok(res) => {
                let status = res.status();
                res.into_string().map(|body| (status, body)).map_err(|e| e.to_string())
            }
            Err(ureq::Error::Status(code, res)) => Ok((code, res.into_string().unwrap_or_default())),
            Err(e) => Err(e.to_string()),
        }
    }
}

pub struct GhostClient<T: Transport = UreqTransport> {
    site_url: String,
    admin_key: String,
    transport: T,
    retry_delays: Vec<Duration>,
}

impl GhostClient<UreqTransport> {
    pub fn new(site_url: &str, admin_key: &str) -> Self {
        GhostClient::with_transport(site_url, admin_key, UreqTransport::default(), DEFAULT_RETRY_DELAYS.to_vec())
    }
}

impl<T: Transport> GhostClient<T> {
    pub fn with_transport(site_url: &str, admin_key: &str, transport: T, retry_delays: Vec<Duration>) -> Self {
        GhostClient {
            site_url: site_url.trim_end_matches('/').to_string(),
            admin_key: admin_key.to_string(),
            transport,
            retry_delays,
        }
    }

    fn build_url(&self, o: &FetchPageOptions) -> String {
        let t = o.doc_type.unwrap_or(DocType::Post).as_str();
        let mut url = url::Url::parse(&format!("{}/ghost/api/admin/{t}s/", self.site_url))
            .expect("site URL was normalized at setup");
        {
            let mut p = url.query_pairs_mut();
            p.append_pair("limit", &o.limit.unwrap_or(MAX_PAGE_SIZE).to_string());
            p.append_pair("page", &o.page.to_string());
            if o.fields_only {
                p.append_pair("fields", "id,updated_at");
            } else {
                p.append_pair("formats", "plaintext");
                p.append_pair("include", "tags");
            }
            if let Some(f) = &o.filter {
                p.append_pair("filter", f);
            }
            if let Some(ord) = &o.order {
                p.append_pair("order", ord);
            }
        }
        url.into()
    }

    fn parse(&self, text: &str, doc_type: DocType) -> Result<FetchPageResult> {
        let body: Value = serde_json::from_str(text).map_err(|_| {
            Error::msg(
                "Ghost sent an unreadable response. This usually means the site URL points at something other than a Ghost site.",
            )
        })?;
        if !body.is_object() {
            return Err(Error::msg("Ghost sent an unreadable response."));
        }
        let docs = body
            .get(format!("{}s", doc_type.as_str()))
            .and_then(Value::as_array)
            .map(|arr| arr.iter().map(|d| map_doc(d, doc_type, &self.site_url)).collect::<Result<Vec<_>>>())
            .transpose()?
            .unwrap_or_default();

        let pagination = body.get("meta").and_then(|m| m.get("pagination"));
        let pages = pagination.and_then(|p| p.get("pages")).and_then(Value::as_u64).unwrap_or(1) as u32;
        let total = pagination.and_then(|p| p.get("total")).and_then(Value::as_u64).unwrap_or(docs.len() as u64);
        Ok(FetchPageResult { docs, pages, total })
    }
}

fn describe_error(status: u16, body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|b| b.get("errors")?.get(0)?.get("message")?.as_str().map(String::from))
        .map(|m| format!("Ghost rejected the request: {m}"))
        .unwrap_or_else(|| format!("Ghost returned an unexpected status ({status})."))
}

impl<T: Transport> PageSource for GhostClient<T> {
    fn fetch_page(&self, o: &FetchPageOptions) -> Result<FetchPageResult> {
        let url = self.build_url(o);
        let auth = format!("Ghost {}", sign_jwt(&self.admin_key)?);
        let headers = [("Authorization", auth.as_str()), ("Accept-Version", ACCEPT_VERSION)];
        let attempts = self.retry_delays.len() + 1;
        let mut last_error = String::from("unknown");

        for attempt in 0..attempts {
            let retry = |last_error: &mut String, msg: String| {
                *last_error = msg;
                if let Some(d) = self.retry_delays.get(attempt) {
                    sleep(*d);
                }
            };
            match self.transport.get(&url, &headers) {
                Err(e) => retry(&mut last_error, e),
                Ok((401 | 403, _)) => {
                    return Err(Error::msg(
                        "Your Ghost API key was rejected. Check the integration in Ghost admin under Settings, Integrations.",
                    ));
                }
                Ok((404, _)) => {
                    return Err(Error(format!(
                        "The Ghost Admin API could not be found at {}. Check the site URL.",
                        self.site_url
                    )));
                }
                Ok((s, _)) if s >= 500 => retry(&mut last_error, format!("Ghost returned {s}.")),
                Ok((s, body)) if !(200..300).contains(&s) => return Err(Error(describe_error(s, &body))),
                Ok((_, body)) => return self.parse(&body, o.doc_type.unwrap_or(DocType::Post)),
            }
        }
        Err(Error(format!("Ghost did not respond after {attempts} attempts. Last error: {last_error}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const SITE: &str = "https://birchtree.me";
    const KEY: &str = "6413ab12ef34:0123456789abcdef0123456789abcdef";

    struct Fake {
        responses: RefCell<Vec<std::result::Result<(u16, String), String>>>,
        seen: RefCell<Vec<(String, Vec<(String, String)>)>>,
    }

    impl Fake {
        fn new(responses: Vec<std::result::Result<(u16, String), String>>) -> Self {
            Fake { responses: RefCell::new(responses), seen: RefCell::new(vec![]) }
        }
    }

    impl Transport for &Fake {
        fn get(&self, url: &str, headers: &[(&str, &str)]) -> std::result::Result<(u16, String), String> {
            self.seen.borrow_mut().push((
                url.into(),
                headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ));
            self.responses.borrow_mut().remove(0)
        }
    }

    fn client(f: &Fake) -> GhostClient<&Fake> {
        GhostClient::with_transport(SITE, KEY, f, vec![Duration::ZERO, Duration::ZERO])
    }

    fn fixture() -> String {
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../test/fixtures/posts-page-1.json")).unwrap()
    }

    fn opts(page: u32) -> FetchPageOptions {
        FetchPageOptions { doc_type: Some(DocType::Post), page, ..Default::default() }
    }

    #[test]
    fn jwt_has_kid_aud_and_expiry() {
        let token = sign_jwt(KEY).unwrap();
        let parts: Vec<_> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let dec = |s: &str| -> Value { serde_json::from_slice(&URL_SAFE_NO_PAD.decode(s).unwrap()).unwrap() };
        let (h, p) = (dec(parts[0]), dec(parts[1]));
        assert_eq!(h["kid"], "6413ab12ef34");
        assert_eq!(h["alg"], "HS256");
        assert_eq!(p["aud"], "/admin/");
        assert_eq!(p["exp"].as_u64().unwrap() - p["iat"].as_u64().unwrap(), 300);
    }

    #[test]
    fn jwt_rejects_malformed_keys() {
        for bad in ["nocolon", "", "id:", ":secret", "abc:nothexatall"] {
            assert!(sign_jwt(bad).unwrap_err().0.to_lowercase().contains("admin api key"), "{bad}");
        }
    }

    #[test]
    fn map_doc_cases() {
        let d = map_doc(&json!({"id": "x", "status": "weird"}), DocType::Page, SITE).unwrap();
        assert_eq!(d.status, DocStatus::Draft);
        assert_eq!(d.title, "(untitled)");
        assert_eq!(d.plaintext, "");
        assert!(d.tags.is_empty());
        assert_eq!(d.editor_url, "https://birchtree.me/ghost/#/editor/page/x");
        assert!(map_doc(&json!({"title": "x"}), DocType::Post, SITE).is_err());
        assert!(map_doc(&Value::Null, DocType::Post, SITE).is_err());
    }

    #[test]
    fn fetch_page_builds_url_and_parses() {
        let f = Fake::new(vec![Ok((200, fixture()))]);
        let r = client(&f).fetch_page(&opts(1)).unwrap();
        let (url, headers) = f.seen.borrow()[0].clone();
        for part in ["/ghost/api/admin/posts/", "formats=plaintext", "include=tags", "limit=100", "page=1"] {
            assert!(url.contains(part), "{url} missing {part}");
        }
        assert!(headers.iter().any(|(k, v)| k == "Authorization" && v.starts_with("Ghost ey")));
        assert!(headers.iter().any(|(k, v)| k == "Accept-Version" && v == "v5.0"));
        assert_eq!((r.pages, r.total, r.docs.len()), (3, 250, 2));
        assert_eq!(r.docs[0].title, "Vision Pro, one year later");
        assert_eq!(r.docs[0].tags, ["apple", "vr"]);
        assert_eq!(r.docs[1].status, DocStatus::Draft);
        assert_eq!(r.docs[1].url, None);
    }

    #[test]
    fn fields_only_and_filter() {
        let f = Fake::new(vec![Ok((200, r#"{"posts":[{"id":"a"}]}"#.into()))]);
        let o = FetchPageOptions { fields_only: true, filter: Some("updated_at:>'2024-01-01'".into()), ..opts(1) };
        let r = client(&f).fetch_page(&o).unwrap();
        let url = f.seen.borrow()[0].0.clone();
        assert!(url.contains("fields=id%2Cupdated_at"));
        assert!(url.contains("filter=updated_at%3A%3E%272024-01-01%27"));
        assert!(!url.contains("formats=") && !url.contains("include="));
        assert_eq!(r.docs[0].id, "a");
    }

    #[test]
    fn retries_server_errors_then_succeeds() {
        let f = Fake::new(vec![Err("reset".into()), Ok((502, String::new())), Ok((200, fixture()))]);
        assert_eq!(client(&f).fetch_page(&opts(1)).unwrap().docs.len(), 2);
    }

    #[test]
    fn gives_up_after_all_attempts() {
        let f = Fake::new(vec![Ok((500, String::new())), Ok((500, String::new())), Ok((503, String::new()))]);
        let e = client(&f).fetch_page(&opts(1)).unwrap_err();
        assert!(e.0.contains("after 3 attempts") && e.0.contains("503"), "{e}");
    }

    #[test]
    fn auth_404_and_other_errors_do_not_retry() {
        let f = Fake::new(vec![Ok((401, String::new()))]);
        assert!(client(&f).fetch_page(&opts(1)).unwrap_err().0.contains("rejected"));
        let f = Fake::new(vec![Ok((404, String::new()))]);
        assert!(client(&f).fetch_page(&opts(1)).unwrap_err().0.contains("could not be found"));
        let f = Fake::new(vec![Ok((422, r#"{"errors":[{"message":"Bad filter"}]}"#.into()))]);
        assert_eq!(client(&f).fetch_page(&opts(1)).unwrap_err().0, "Ghost rejected the request: Bad filter");
        let f = Fake::new(vec![Ok((200, "<html>".into()))]);
        assert!(client(&f).fetch_page(&opts(1)).unwrap_err().0.contains("unreadable"));
    }
}
