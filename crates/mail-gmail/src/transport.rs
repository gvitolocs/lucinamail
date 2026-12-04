//! The seams this crate needs from the host: HTTP, tokens, and time.
//!
//! C04 describes a typed Gmail client, and the client owns everything Gmail-specific —
//! routes, pagination, retry policy, concurrency, decoding. The three things below are
//! deliberately *not* Gmail-specific and are supplied by the composition root, which keeps
//! this crate free of an HTTP stack and keeps every behavior assertable without a socket.

use async_trait::async_trait;
use mail_core::{MailError, MailResult};
use std::time::Duration;

/// The Gmail API root for the signed-in user. C04 fixes this host.
pub const DEFAULT_BASE_URL: &str = "https://gmail.googleapis.com";

/// Everything under `/gmail/v1/users/me` is addressed through this prefix.
pub const USERS_ME_PATH: &str = "/gmail/v1/users/me";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
}

impl Method {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
        }
    }

    /// Only a GET is safe to replay: Gmail reads are idempotent, and every write in this
    /// crate that could duplicate work — send, trash, batchModify — is a POST or a PUT.
    pub(crate) fn is_idempotent_read(self) -> bool {
        matches!(self, Method::Get)
    }
}

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: Method,
    /// Absolute URL, percent-encoded, query included.
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    /// Per-request ceiling. A request that cannot finish inside it must fail.
    pub timeout: Duration,
}

impl HttpRequest {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }

    /// The decoded query, for callers that need to inspect what was asked for.
    pub fn query_pairs(&self) -> Vec<(String, String)> {
        match self.url.split_once('?') {
            Some((_, query)) => query
                .split('&')
                .filter(|pair| !pair.is_empty())
                .map(|pair| match pair.split_once('=') {
                    Some((name, value)) => (percent_decode(name), percent_decode(value)),
                    None => (percent_decode(pair), String::new()),
                })
                .collect(),
            None => Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl HttpResponse {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }
}

fn find_header(headers: &[(String, String)], name: &str) -> Option<&str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Percent-encodes a query value. Gmail's `q` carries spaces, colons and quotes, none of
/// which may appear raw in a URL.
pub fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn percent_decode(value: &str) -> String {
    // Bytes throughout: a query that was not produced by `urlencode` can hold multi-byte
    // sequences, and slicing a &str at a non-boundary would panic.
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 3 <= bytes.len() => {
                let hex = &bytes[index + 1..index + 3];
                match std::str::from_utf8(hex).ok().and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                    Some(byte) => {
                        out.push(byte);
                        index += 3;
                    }
                    None => {
                        out.push(b'%');
                        index += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            other => {
                out.push(other);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Performs one HTTP exchange.
///
/// An `Err` here means the exchange produced no response at all — connection reset, DNS, the
/// transport's own timeout. The caller distinguishes "no response" from "Gmail answered" so a
/// send becomes `delivery_unknown` instead of being retried.
#[async_trait]
pub trait HttpTransport: Send + Sync {
    async fn send(&self, request: &HttpRequest) -> MailResult<HttpResponse>;
}

/// Supplies and renews the Gmail access token. C03 implements this against the keyring.
///
/// `access_token` returns the cached in-memory token without a network round trip;
/// `refresh` is called at most once per operation, and only after a 401.
#[async_trait]
pub trait TokenBroker: Send + Sync {
    async fn access_token(&self) -> MailResult<String>;
    async fn refresh(&self) -> MailResult<()>;
}

/// Clock and sleeper, so backoff is observable in a test instead of becoming a runtime
/// dependency.
#[async_trait]
pub trait Scheduler: Send + Sync {
    /// Wall-clock milliseconds since the Unix epoch, used for `Retry-After` dates and the
    /// outgoing `Date:` header.
    fn now_millis(&self) -> i64;

    /// Waits out a retry delay. An implementation must return
    /// `Err(MailError::Cancelled)` when the caller stops the sync.
    async fn sleep(&self, delay: Duration) -> MailResult<()>;
}

/// A scheduler that never advances and never waits.
pub struct ImmediateScheduler {
    now: i64,
}

impl ImmediateScheduler {
    pub fn new(now: i64) -> Self {
        Self { now }
    }
}

impl Default for ImmediateScheduler {
    fn default() -> Self {
        Self::new(0)
    }
}

#[async_trait]
impl Scheduler for ImmediateScheduler {
    fn now_millis(&self) -> i64 {
        self.now
    }

    async fn sleep(&self, _delay: Duration) -> MailResult<()> {
        Ok(())
    }
}

/// Names a failure that produced no HTTP response, which is the one class of send failure
/// that always means "we do not know whether Gmail took it".
pub fn no_response(detail: impl Into<String>) -> MailError {
    MailError::Transient(format!("no response: {}", detail.into()))
}

/// True when an error came from the transport rather than from a Gmail status line.
pub fn is_no_response(error: &MailError) -> bool {
    matches!(error, MailError::Transient(text) if text.starts_with("no response:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(url: &str) -> HttpRequest {
        HttpRequest {
            method: Method::Get,
            url: url.to_string(),
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(1),
        }
    }

    #[test]
    fn header_lookup_ignores_case_the_way_http_requires() {
        let response = HttpResponse {
            status: 429,
            headers: vec![("retry-after".to_string(), "3".to_string())],
            body: String::new(),
        };
        assert_eq!(response.header("Retry-After"), Some("3"));
        assert_eq!(response.header("missing"), None);

        let request = HttpRequest {
            method: Method::Get,
            url: "https://gmail.googleapis.com/gmail/v1/users/me/profile".to_string(),
            headers: vec![("AUTHORIZATION".to_string(), "Bearer x".to_string())],
            body: None,
            timeout: Duration::from_secs(1),
        };
        assert_eq!(request.header("authorization"), Some("Bearer x"));
        assert_eq!(Method::Delete.as_str(), "DELETE");
    }

    #[test]
    fn a_gmail_query_survives_the_trip_through_the_url() {
        let query = "from:github.com is:unread in:archive \"a b&c=d\"";
        let url = format!(
            "https://gmail.googleapis.com/gmail/v1/users/me/threads?q={}",
            urlencode(query)
        );
        let request = get(&url);
        assert!(!request.url.contains(' '), "spaces must be encoded");
        assert!(!request.url.contains('"'));
        let pairs = request.query_pairs();
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, "q");
        assert_eq!(pairs[0].1, query);
    }

    #[test]
    fn only_reads_are_classified_as_replayable() {
        assert!(Method::Get.is_idempotent_read());
        assert!(!Method::Post.is_idempotent_read());
        assert!(!Method::Put.is_idempotent_read());
        assert!(!Method::Delete.is_idempotent_read());
    }

    #[test]
    fn a_transport_failure_is_distinguishable_from_a_gmail_status() {
        let error = no_response("connection reset");
        assert!(is_no_response(&error));
        assert!(
            !is_no_response(&MailError::Transient("gmail responded 503".to_string())),
            "a 503 means Gmail received the request"
        );
    }
}
