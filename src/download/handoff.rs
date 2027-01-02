use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffAuthHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct OriginHandoffAuth {
    pub origin: String,
    pub headers: Vec<HandoffAuthHeader>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffAuth {
    #[serde(default)]
    pub headers: Vec<HandoffAuthHeader>,
    #[serde(default, rename = "originAuth")]
    pub origin_auth: Vec<OriginHandoffAuth>,
    #[serde(skip)]
    pub chain: RedirectChain,
}

/// What the redirects of one download have crossed. Shared by every clone,
/// so later requests straight to a redirect target remember it.
#[derive(Debug, Clone, Default)]
pub struct RedirectChain {
    crossed_sites: Arc<AtomicBool>,
}

impl RedirectChain {
    pub(crate) fn crossed_sites(&self) -> bool {
        self.crossed_sites.load(Ordering::SeqCst)
    }

    pub(crate) fn visit(&self, job_url: &str, url: &str, seen: bool) {
        if !seen && job_url != url && !same_site(job_url, url) {
            self.crossed_sites.store(true, Ordering::SeqCst);
        }
    }
}

impl PartialEq for RedirectChain {
    fn eq(&self, other: &Self) -> bool {
        self.crossed_sites() == other.crossed_sites()
    }
}

impl Eq for RedirectChain {}

/// Names the `SameSite=Strict` cookies inside an entry's `Cookie` header,
/// separated by `;`. A cookie without a name is listed as `=value`. Never
/// sent on the wire.
pub const STRICT_COOKIES_MARKER: &str = "X-RusticDL-Strict-Cookies";

/// Origins on other sites that the browser visited for this download,
/// separated by spaces. Visiting one is not a crossing: the browser already
/// chose the cookies for that hop. Never sent on the wire.
pub const SEEN_HOPS_MARKER: &str = "X-RusticDL-Seen-Hops";

fn is_marker(header: &HandoffAuthHeader, marker: &str) -> bool {
    header.name.trim().eq_ignore_ascii_case(marker)
}

fn browser_saw(auth: &HandoffAuth, url: &str) -> bool {
    let Some(origin) = http_origin(url) else {
        return false;
    };
    auth.origin_auth
        .iter()
        .flat_map(|entry| &entry.headers)
        .filter(|h| is_marker(h, SEEN_HOPS_MARKER))
        .flat_map(|h| h.value.split_whitespace())
        .any(|seen| http_origin(seen).as_deref() == Some(origin.as_str()))
}

/// Whether the marker entry `name` stands for `pair` of a `Cookie` header.
fn marks(name: &str, pair: &str) -> bool {
    match pair.split_once('=') {
        Some((own, _)) if !own.trim().is_empty() => own.trim() == name,
        Some(_) => pair == name,
        None => name.strip_prefix('=') == Some(pair),
    }
}

/// Same rule the extension applies: equal scheme, and equal hosts or a
/// parent/child pair.
fn same_site(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (url::Url::parse(a), url::Url::parse(b)) else {
        return false;
    };
    if a.scheme() != b.scheme() {
        return false;
    }
    match (a.host(), b.host()) {
        (Some(url::Host::Domain(x)), Some(url::Host::Domain(y))) => {
            x == y || x.ends_with(&format!(".{y}")) || y.ends_with(&format!(".{x}"))
        }
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

#[derive(Debug, Clone)]
pub struct EnqueueOutcome {
    pub job_id: String,
    pub filename: String,
    pub status: EnqueueStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueStatus {
    Queued,
    DuplicateExistingJob,
}

impl EnqueueStatus {
    pub fn as_protocol(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::DuplicateExistingJob => "duplicate_existing_job",
        }
    }
}

const ALLOWED_HANDOFF_HEADERS: &[&str] = &[
    "cookie",
    "authorization",
    "referer",
    "origin",
    "user-agent",
    "accept",
    "accept-language",
];

pub fn is_allowed_handoff_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    ALLOWED_HANDOFF_HEADERS.contains(&lower.as_str())
        || lower.starts_with("sec-fetch-")
        || lower.starts_with("sec-ch-ua")
}

fn http_origin(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw).ok()?;
    match parsed.origin() {
        url::Origin::Tuple(..) => Some(parsed.origin().ascii_serialization()),
        url::Origin::Opaque(_) => None,
    }
}

fn is_secret_handoff_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "cookie" || lower == "authorization"
}

pub fn handoff_headers_for_request<'a>(
    job_url: &str,
    request_url: &str,
    handoff_auth: Option<&'a HandoffAuth>,
) -> Vec<&'a HandoffAuthHeader> {
    let Some(auth) = handoff_auth else {
        return Vec::new();
    };
    if auth.headers.is_empty() && auth.origin_auth.is_empty() {
        return Vec::new();
    }

    let job_origin = http_origin(job_url);
    let req_origin = http_origin(request_url);
    let same_origin = job_origin.is_some() && job_origin == req_origin;

    // Only the download's origin and one final origin may carry auth. The
    // extension lists the final origin right after the download's.
    let origin_entry = req_origin.as_ref().and_then(|origin| {
        let mut entries = auth.origin_auth.iter().filter(|e| !e.origin.is_empty());
        if same_origin {
            entries.find(|entry| &entry.origin == origin)
        } else {
            entries
                .find(|entry| Some(&entry.origin) != job_origin.as_ref())
                .filter(|entry| &entry.origin == origin)
        }
    });

    let mut out = Vec::new();
    if same_origin {
        for header in &auth.headers {
            if origin_entry.is_some() && is_secret_handoff_header(&header.name) {
                continue;
            }
            out.push(header);
        }
    }
    if let Some(entry) = origin_entry {
        for header in &entry.headers {
            if is_allowed_handoff_header(&header.name) {
                out.push(header);
            }
        }
    }
    out
}

/// Headers for one request of a redirect chain. Once the chain has crossed
/// sites by a hop the browser did not follow, `SameSite=Strict` cookies stay
/// behind.
pub(crate) fn chain_headers_for_request<'a>(
    job_url: &str,
    request_url: &str,
    handoff_auth: Option<&'a HandoffAuth>,
) -> Vec<Cow<'a, HandoffAuthHeader>> {
    let Some(auth) = handoff_auth else {
        return Vec::new();
    };
    if job_url != request_url && !auth.chain.crossed_sites() {
        auth.chain
            .visit(job_url, request_url, browser_saw(auth, request_url));
    }
    let headers = handoff_headers_for_request(job_url, request_url, Some(auth));
    let strict: Vec<&str> = if auth.chain.crossed_sites() {
        let origin = http_origin(request_url);
        auth.origin_auth
            .iter()
            .filter(|entry| Some(&entry.origin) == origin.as_ref())
            .flat_map(|entry| &entry.headers)
            .chain(&auth.headers)
            .filter(|h| is_marker(h, STRICT_COOKIES_MARKER))
            .flat_map(|h| h.value.split(';'))
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect()
    } else {
        Vec::new()
    };
    headers
        .into_iter()
        .filter_map(|header| {
            if strict.is_empty() || !header.name.trim().eq_ignore_ascii_case("cookie") {
                return Some(Cow::Borrowed(header));
            }
            let kept: Vec<&str> = header
                .value
                .split(';')
                .map(str::trim)
                .filter(|pair| !pair.is_empty() && !strict.iter().any(|name| marks(name, pair)))
                .collect();
            (!kept.is_empty()).then(|| {
                Cow::Owned(HandoffAuthHeader {
                    name: header.name.clone(),
                    value: kept.join("; "),
                })
            })
        })
        .collect()
}

// Inst-FS / Drive tokens are one-use; the real GET then 401s with the "fresh token" message.
pub fn should_pin_preflight_url(handoff_auth: Option<&HandoffAuth>) -> bool {
    handoff_auth.is_none()
}

pub fn session_url_after_auth_denied<'a>(
    job_url: &'a str,
    current_url: &'a str,
    handoff_auth: Option<&HandoffAuth>,
    already_replayed: bool,
) -> Option<&'a str> {
    if already_replayed || handoff_auth.is_none() {
        return None;
    }
    if job_url == current_url {
        return None;
    }
    Some(job_url)
}

pub fn handoff_auth_for_request_url<'a>(
    job_url: &str,
    request_url: &str,
    handoff_auth: Option<&'a HandoffAuth>,
) -> Option<&'a HandoffAuth> {
    let auth = handoff_auth?;
    if auth.headers.is_empty() {
        return None;
    }
    let job = url::Url::parse(job_url).ok()?;
    let req = url::Url::parse(request_url).ok()?;
    if job.origin() == req.origin() {
        Some(auth)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(value: &str) -> HandoffAuthHeader {
        HandoffAuthHeader {
            name: "Cookie".into(),
            value: value.into(),
        }
    }

    #[test]
    fn same_origin_keeps_legacy_cookie_when_origin_auth_absent() {
        let auth = HandoffAuth {
            headers: vec![cookie("canvas=1")],
            ..Default::default()
        };
        let headers = handoff_headers_for_request(
            "https://school.instructure.com/files/1/download",
            "https://school.instructure.com/files/1/download",
            Some(&auth),
        );
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].value, "canvas=1");
    }

    #[test]
    fn cross_origin_strips_legacy_cookie() {
        let auth = HandoffAuth {
            headers: vec![cookie("canvas=secret")],
            ..Default::default()
        };
        let headers = handoff_headers_for_request(
            "https://school.instructure.com/files/1/download",
            "https://drive.google.com/uc?id=abc",
            Some(&auth),
        );
        assert!(headers.is_empty());
    }

    #[test]
    fn origin_auth_cookie_follows_matching_redirect_origin() {
        let auth = HandoffAuth {
            headers: vec![cookie("canvas=secret")],
            origin_auth: vec![
                OriginHandoffAuth {
                    origin: "https://school.instructure.com".into(),
                    headers: vec![cookie("canvas=secret")],
                },
                OriginHandoffAuth {
                    origin: "https://drive.google.com".into(),
                    headers: vec![cookie("SID=drive")],
                },
            ],
            ..Default::default()
        };
        let canvas = handoff_headers_for_request(
            "https://school.instructure.com/files/1/download",
            "https://school.instructure.com/files/1/download?download_frd=1",
            Some(&auth),
        );
        assert_eq!(canvas.len(), 1);
        assert_eq!(canvas[0].value, "canvas=secret");

        let drive = handoff_headers_for_request(
            "https://school.instructure.com/files/1/download",
            "https://drive.google.com/uc?export=download&id=abc",
            Some(&auth),
        );
        assert_eq!(drive.len(), 1);
        assert_eq!(drive[0].value, "SID=drive");
    }

    #[test]
    fn legacy_whole_set_filter_still_same_origin_only() {
        let auth = HandoffAuth {
            headers: vec![cookie("canvas=secret")],
            ..Default::default()
        };
        assert!(handoff_auth_for_request_url(
            "https://school.instructure.com/files/1/download",
            "https://school.instructure.com/files/1/download",
            Some(&auth),
        )
        .is_some());
        assert!(handoff_auth_for_request_url(
            "https://school.instructure.com/files/1/download",
            "https://drive.google.com/uc?id=abc",
            Some(&auth),
        )
        .is_none());
    }

    #[test]
    fn preflight_pin_skipped_when_handoff_present() {
        let auth = HandoffAuth {
            headers: vec![cookie("canvas=1")],
            ..Default::default()
        };
        assert!(!should_pin_preflight_url(Some(&auth)));
        assert!(should_pin_preflight_url(None));
    }

    #[test]
    fn auth_denied_replays_session_url_once() {
        let auth = HandoffAuth {
            headers: vec![cookie("canvas=1")],
            ..Default::default()
        };
        let job = "https://school.instructure.com/files/1/download";
        let burned = "https://inst-fs.example/files/abc?token=used";
        assert_eq!(
            session_url_after_auth_denied(job, burned, Some(&auth), false),
            Some(job)
        );
        assert_eq!(
            session_url_after_auth_denied(job, burned, Some(&auth), true),
            None
        );
        assert_eq!(
            session_url_after_auth_denied(job, job, Some(&auth), false),
            None
        );
        assert_eq!(
            session_url_after_auth_denied(job, burned, None, false),
            None
        );
    }
}
