//! Error classification and the retry clock.
//!
//! Gmail reports the same problem in two shapes: an HTTP status, and an `error.errors[]`
//! reason that sometimes disagrees with it (a per-user quota blowout arrives as 403, not
//! 429). These functions are pure so the policy is readable and the numbers are checkable
//! without a clock or a socket.

use chrono::{DateTime, Utc};
use mail_core::MailError;
use std::time::Duration;

use crate::json::Json;

/// Attempts after the first are capped here; a rate-limited Gmail call is not hammered.
pub(crate) const DEFAULT_MAX_RETRIES: usize = 3;

/// Zero's `retryable` ladder: 2 s base, 60 s cap.
pub(crate) const BASE_TRANSIENT_MS: u64 = 2_000;
pub(crate) const CAP_TRANSIENT_MS: u64 = 60_000;

/// Zero's `rate_limited` ladder: 60 s base, 1 h cap.
pub(crate) const BASE_RATE_LIMITED_MS: u64 = 60_000;
pub(crate) const CAP_RATE_LIMITED_MS: u64 = 3_600_000;

/// `2 ** attempt` stops growing here, matching Zero's `Math.min(attempts, 10)`.
pub(crate) const MAX_EXPONENT: u32 = 10;

/// Extra spread, as a percentage of the computed backoff.
pub(crate) const JITTER_PERCENT: u64 = 25;

/// The 403/400 reasons that mean "slow down", not "you are forbidden".
pub(crate) const RATE_LIMIT_REASONS: [&str; 6] = [
    "userRateLimitExceeded",
    "rateLimitExceeded",
    "quotaExceeded",
    "dailyLimitExceeded",
    "backendError",
    "limitExceeded",
];

/// The message Gmail uses when a history checkpoint has been evicted, and the string C06
/// matches on to reconcile instead of wiping.
pub(crate) const HISTORY_EXPIRED_MESSAGE: &str = "history checkpoint expired";

#[derive(Debug, Clone, Default)]
pub(crate) struct ErrorBody {
    pub message: String,
    pub reasons: Vec<String>,
}

/// Pulls the message and reasons out of Gmail's error envelope.
pub(crate) fn read_error(body: &str) -> ErrorBody {
    let parsed = Json::parse(body).ok();
    let error = parsed.as_ref().and_then(|json| json.field("error"));
    let mut out = ErrorBody::default();
    if let Some(error) = error {
        out.message = error.string("message").unwrap_or_default().to_string();
        out.reasons = error
            .array_of("errors")
            .iter()
            .filter_map(|entry| entry.string("reason").map(str::to_string))
            .collect();
        if out.message.is_empty() {
            out.message = out
                .reasons
                .first()
                .cloned()
                .unwrap_or_else(|| "gmail returned an error".to_string());
        }
    } else if !body.trim().is_empty() && body.len() <= 512 {
        out.message = body.trim().to_string();
    } else {
        out.message = "gmail returned an error".to_string();
    }
    out
}

impl ErrorBody {
    /// Google's OAuth endpoint reports a dead refresh token as `invalid_grant`, in a body
    /// that is not the Gmail error envelope.
    pub(crate) fn is_invalid_grant(&self) -> bool {
        self.message.contains("invalid_grant")
            || self.reasons.iter().any(|reason| reason.as_str() == "invalid_grant")
    }
}

pub(crate) fn is_rate_limited(status: u16, reasons: &[String]) -> bool {
    if status == 429 {
        return true;
    }
    if status == 403 {
        return reasons
            .iter()
            .any(|reason| RATE_LIMIT_REASONS.contains(&reason.as_str()));
    }
    false
}

/// 408 is deliberately retryable even though it is a 4xx: the request may still have been
/// handled, so only idempotent calls reach this.
pub(crate) fn is_transient_status(status: u16) -> bool {
    status == 408 || (500..600).contains(&status)
}

/// Maps a response that will not be retried onto the domain error C06 and C10 branch on.
pub(crate) fn classify(status: u16, error: &ErrorBody, retry_after: Option<Duration>) -> MailError {
    if status == 401 || error.is_invalid_grant() {
        return MailError::Unauthenticated;
    }
    if is_rate_limited(status, &error.reasons) {
        return MailError::RateLimited { retry_after };
    }
    match status {
        404 => MailError::NotFound,
        409 => MailError::Conflict(text_or(error, status)),
        code if is_transient_status(code) => MailError::Transient(text_or(error, code)),
        400..=499 => MailError::Permanent(text_or(error, status)),
        _ => MailError::Other(text_or(error, status)),
    }
}

fn text_or(error: &ErrorBody, status: u16) -> String {
    if error.message.is_empty() {
        format!("gmail responded {status}")
    } else {
        error.message.clone()
    }
}

/// `Retry-After` in both forms: delta-seconds, which may be fractional, and an HTTP date.
pub(crate) fn retry_after_millis(value: &str, now_millis: i64) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if is_delta_seconds(value) {
        let seconds = value.parse::<f64>().ok()?;
        if !seconds.is_finite() || seconds < 0.0 {
            return None;
        }
        return Some((seconds * 1000.0) as u64);
    }
    let deadline = DateTime::parse_from_rfc2822(value)
        .map(|when| when.with_timezone(&Utc).timestamp_millis())
        .ok()?;
    Some(u64::try_from(deadline - now_millis).unwrap_or(0))
}

/// Digits with at most one fractional part, so `-5` and `1e3` are not read as seconds.
fn is_delta_seconds(value: &str) -> bool {
    let mut seen_dot = false;
    let mut seen_digit = false;
    for byte in value.bytes() {
        if byte == b'.' {
            if seen_dot {
                return false;
            }
            seen_dot = true;
        } else if byte.is_ascii_digit() {
            seen_digit = true;
        } else {
            return false;
        }
    }
    seen_digit
}

/// Exponential backoff, `min(cap, base * 2 ** min(attempt, 10))`.
pub(crate) fn backoff_millis(base: u64, cap: u64, attempt: usize, jitter_percent: u64) -> u64 {
    let exponent = u32::try_from(attempt).unwrap_or(u32::MAX).min(MAX_EXPONENT);
    let grown = base.saturating_mul(1u64 << exponent);
    let capped = grown.min(cap);
    let jitter = capped.saturating_mul(jitter_percent.min(100)) / 100;
    capped.saturating_add(jitter)
}

/// A server-supplied `Retry-After` wins when it is the longer wait.
pub(crate) fn next_delay(retry_after: Option<Duration>, backoff: u64) -> u64 {
    match retry_after {
        Some(after) => u64::try_from(after.as_millis()).unwrap_or(u64::MAX).max(backoff),
        None => backoff,
    }
}

/// The single place that decides whether an operation may be replayed. A send is never
/// replayed: once Gmail has had the bytes, a retry risks a second delivery.
pub(crate) fn may_retry(idempotent: bool, status: u16, reasons: &[String]) -> bool {
    idempotent && (is_rate_limited(status, reasons) || is_transient_status(status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn error(message: &str, reasons: &[&str]) -> ErrorBody {
        ErrorBody {
            message: message.to_string(),
            reasons: reasons.iter().map(|reason| reason.to_string()).collect(),
        }
    }

    #[test]
    fn reads_gmails_error_envelope() {
        let body = r#"{"error":{"code":403,"message":"User rate limit exceeded","errors":[{"reason":"userRateLimitExceeded","message":"x"},{"reason":"backendError"}]}}"#;
        let parsed = read_error(body);
        assert_eq!(parsed.message, "User rate limit exceeded");
        assert_eq!(parsed.reasons, vec!["userRateLimitExceeded", "backendError"]);
    }

    #[test]
    fn a_403_with_a_quota_reason_is_rate_limited_not_permanent() {
        let err = classify(403, &error("slow down", &["quotaExceeded"]), None);
        assert_eq!(err, MailError::RateLimited { retry_after: None });
        let err = classify(403, &error("forbidden", &["authError"]), None);
        assert_eq!(err, MailError::Permanent("forbidden".to_string()));
    }

    #[test]
    fn a_429_carries_its_retry_after_into_the_domain_error() {
        let after = Some(Duration::from_secs(30));
        let err = classify(429, &error("Too Many Requests", &[]), after);
        assert_eq!(err, MailError::RateLimited { retry_after: after });
    }

    #[test]
    fn server_side_failures_stay_transient_and_client_side_ones_permanent() {
        assert_eq!(
            classify(503, &error("upstream unavailable", &[]), None),
            MailError::Transient("upstream unavailable".to_string())
        );
        assert_eq!(
            classify(408, &error("timeout", &[]), None),
            MailError::Transient("timeout".to_string())
        );
        assert_eq!(
            classify(400, &error("Bad Request", &[]), None),
            MailError::Permanent("Bad Request".to_string())
        );
        assert_eq!(classify(404, &error("Not Found", &[]), None), MailError::NotFound);
    }

    #[test]
    fn an_expired_or_dead_credential_never_looks_transient() {
        assert_eq!(classify(401, &error("Unauthorized", &[]), None), MailError::Unauthenticated);
        assert_eq!(
            classify(400, &error("invalid_grant", &[]), None),
            MailError::Unauthenticated,
            "a dead refresh token must not enter a retry loop"
        );
    }

    #[test]
    fn retry_after_accepts_seconds_and_an_http_date() {
        assert_eq!(retry_after_millis("7", 0), Some(7_000));
        assert_eq!(retry_after_millis("7.5", 0), Some(7_500));
        let now = DateTime::parse_from_rfc2822("Wed, 21 Oct 2015 07:28:00 GMT")
            .unwrap()
            .with_timezone(&Utc)
            .timestamp_millis();
        assert_eq!(
            retry_after_millis("Wed, 21 Oct 2015 07:29:00 GMT", now),
            Some(60_000)
        );
        assert_eq!(retry_after_millis("Wed, 21 Oct 2015 07:27:00 GMT", now), Some(0));
        assert_eq!(retry_after_millis("not a date", now), None);
        assert_eq!(retry_after_millis("", now), None);
    }

    #[test]
    fn backoff_doubles_to_its_cap_and_jitter_only_adds() {
        assert_eq!(backoff_millis(BASE_TRANSIENT_MS, CAP_TRANSIENT_MS, 0, 0), 2_000);
        assert_eq!(backoff_millis(BASE_TRANSIENT_MS, CAP_TRANSIENT_MS, 1, 0), 4_000);
        assert_eq!(backoff_millis(BASE_TRANSIENT_MS, CAP_TRANSIENT_MS, 2, 0), 8_000);
        assert_eq!(
            backoff_millis(BASE_TRANSIENT_MS, CAP_TRANSIENT_MS, 40, 0),
            CAP_TRANSIENT_MS
        );
        assert_eq!(
            backoff_millis(BASE_RATE_LIMITED_MS, CAP_RATE_LIMITED_MS, 0, 0),
            BASE_RATE_LIMITED_MS
        );
        let plain = backoff_millis(BASE_TRANSIENT_MS, CAP_TRANSIENT_MS, 2, 0);
        let jittered = backoff_millis(BASE_TRANSIENT_MS, CAP_TRANSIENT_MS, 2, JITTER_PERCENT);
        assert!(jittered > plain && jittered <= plain * 125 / 100);
    }

    #[test]
    fn a_longer_retry_after_overrides_the_local_backoff() {
        assert_eq!(next_delay(Some(Duration::from_secs(1)), 8_000), 8_000);
        assert_eq!(next_delay(Some(Duration::from_secs(30)), 8_000), 30_000);
        assert_eq!(next_delay(None, 8_000), 8_000);
    }

    #[test]
    fn only_idempotent_reads_are_replayed_and_sends_never_are() {
        assert!(may_retry(true, 429, &[]));
        assert!(may_retry(true, 503, &[]));
        assert!(may_retry(true, 408, &[]));
        assert!(!may_retry(true, 403, &["authError".to_string()]));
        assert!(!may_retry(false, 429, &[]), "a send is not retried");
        assert!(!may_retry(false, 503, &[]), "a send is not retried");
    }
}
