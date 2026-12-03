//! Sync timing, as a pure function of the mode, the connection and the last
//! result. Nothing in this crate starts a thread or arms a timer: the caller
//! owns the clock, calls [`next_request`], and calls
//! [`run_once`](crate::sync::run_once) when the returned delay elapses.
//!
//! This is polling, not push. There is no push channel in this version.

use crate::error::SyncError;
use mail_core::MailError;
use std::time::Duration;

pub const ACTIVE_SECONDS: u64 = 45;
pub const BACKGROUND_SECONDS: u64 = 300;
pub const BATTERY_SECONDS: u64 = 900;

/// A provider cannot park sync forever with a bogus `Retry-After`.
pub const RATE_LIMIT_CEILING_SECONDS: u64 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    /// The user asks; nothing happens on its own.
    Manual,
    /// The window has focus and mail is being read.
    Active,
    /// The app is open and idle.
    Background,
    /// Running on battery.
    Battery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connectivity {
    Online,
    Offline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastRun {
    /// No previous attempt, or the previous attempt succeeded.
    Clear,
    /// Any other failure: the mode interval stands.
    Failed,
    /// Rate limited, with the provider's hint when it gave one.
    RateLimited(Option<Duration>),
}

impl LastRun {
    pub fn from_error(error: Option<&SyncError>) -> LastRun {
        match error {
            None => LastRun::Clear,
            Some(SyncError::Provider(MailError::RateLimited { retry_after })) => {
                LastRun::RateLimited(*retry_after)
            }
            Some(_) => LastRun::Failed,
        }
    }

    /// Rebuilds the input from `sync_state.last_error`, which stores the class
    /// label and never the provider text.
    pub fn from_class(class: Option<&str>) -> LastRun {
        match class {
            None => LastRun::Clear,
            Some("rate_limited") => LastRun::RateLimited(None),
            Some(_) => LastRun::Failed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NextRequest {
    /// False means issue no request at all, which is the offline rule.
    pub request: bool,
    /// None means no timer. The caller syncs because it was asked to, or because
    /// connectivity changed, not because a clock fired.
    pub delay: Option<Duration>,
}

impl SyncMode {
    pub fn base_interval(self) -> Option<Duration> {
        match self {
            SyncMode::Manual => None,
            SyncMode::Active => Some(Duration::from_secs(ACTIVE_SECONDS)),
            SyncMode::Background => Some(Duration::from_secs(BACKGROUND_SECONDS)),
            SyncMode::Battery => Some(Duration::from_secs(BATTERY_SECONDS)),
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            SyncMode::Manual => "manual",
            SyncMode::Active => "active",
            SyncMode::Background => "background",
            SyncMode::Battery => "battery",
        }
    }

    pub fn from_code(code: &str) -> Option<SyncMode> {
        match code {
            "manual" => Some(SyncMode::Manual),
            "active" => Some(SyncMode::Active),
            "background" => Some(SyncMode::Background),
            "battery" => Some(SyncMode::Battery),
            _ => None,
        }
    }
}

/// The whole scheduling contract, in one deterministic call.
pub fn next_request(
    mode: SyncMode,
    connectivity: Connectivity,
    last: LastRun,
) -> NextRequest {
    if connectivity == Connectivity::Offline {
        // No request, and no clock: connectivity is the event that re-runs this
        // function, so arming a timer here would only guess at the reconnect.
        return NextRequest {
            request: false,
            delay: None,
        };
    }
    let Some(base) = mode.base_interval() else {
        return NextRequest {
            request: true,
            delay: None,
        };
    };
    let delay = match last {
        LastRun::RateLimited(Some(hint)) => {
            let ceiling = Duration::from_secs(RATE_LIMIT_CEILING_SECONDS);
            base.max(hint.min(ceiling))
        }
        LastRun::RateLimited(None) => base * 2,
        LastRun::Clear | LastRun::Failed => base,
    };
    NextRequest {
        request: true,
        delay: Some(delay),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds(value: u64) -> Duration {
        Duration::from_secs(value)
    }

    #[test]
    fn manual_mode_has_no_timer() {
        for last in [LastRun::Clear, LastRun::Failed, LastRun::RateLimited(Some(seconds(5)))] {
            let next = next_request(SyncMode::Manual, Connectivity::Online, last);
            assert!(next.request, "a manual press still fetches");
            assert_eq!(next.delay, None, "and nothing ever fires on its own: {next:?}");
        }
        assert_eq!(SyncMode::Manual.base_interval(), None);
    }

    #[test]
    fn the_timer_is_45_seconds_active_5_minutes_background_15_minutes_on_battery() {
        assert_eq!(
            next_request(SyncMode::Active, Connectivity::Online, LastRun::Clear).delay,
            Some(seconds(45))
        );
        assert_eq!(
            next_request(SyncMode::Background, Connectivity::Online, LastRun::Clear).delay,
            Some(seconds(300))
        );
        assert_eq!(
            next_request(SyncMode::Battery, Connectivity::Online, LastRun::Clear).delay,
            Some(seconds(900))
        );
    }

    #[test]
    fn offline_issues_no_request() {
        for mode in [
            SyncMode::Manual,
            SyncMode::Active,
            SyncMode::Background,
            SyncMode::Battery,
        ] {
            let next = next_request(mode, Connectivity::Offline, LastRun::Clear);
            assert!(!next.request, "{mode:?} offline must not fetch");
            assert_eq!(next.delay, None, "{mode:?} offline arms no clock");
        }
    }

    #[test]
    fn a_rate_limit_lengthens_the_next_delay_and_never_shortens_it() {
        let hinted = next_request(SyncMode::Active, Connectivity::Online, LastRun::RateLimited(Some(seconds(120))));
        assert_eq!(hinted.delay, Some(seconds(120)));
        let short = next_request(SyncMode::Active, Connectivity::Online, LastRun::RateLimited(Some(seconds(5))));
        assert_eq!(short.delay, Some(seconds(45)), "the mode interval is the floor");
        let blind = next_request(SyncMode::Active, Connectivity::Online, LastRun::RateLimited(None));
        assert_eq!(blind.delay, Some(seconds(90)));
        let absurd = next_request(
            SyncMode::Active,
            Connectivity::Online,
            LastRun::RateLimited(Some(seconds(86_400))),
        );
        assert_eq!(absurd.delay, Some(seconds(RATE_LIMIT_CEILING_SECONDS)));
    }

    #[test]
    fn any_other_failure_keeps_the_mode_interval() {
        for last in [LastRun::Clear, LastRun::Failed] {
            assert_eq!(
                next_request(SyncMode::Background, Connectivity::Online, last).delay,
                Some(seconds(300))
            );
        }
        let from_error = LastRun::from_error(Some(&SyncError::Provider(MailError::Transient(
            "connection reset".into(),
        ))));
        assert_eq!(from_error, LastRun::Failed);
        let from_class = LastRun::from_class(Some("rate_limited"));
        assert_eq!(from_class, LastRun::RateLimited(None));
        assert_eq!(LastRun::from_class(None), LastRun::Clear);
    }
}
