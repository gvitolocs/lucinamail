// The sync schedule contract (C06): offline never fetches, manual has no
// timer, and a rate limit cannot shorten the mode interval or pass the ceiling.
use vstd::prelude::*;

verus! {

pub struct Next {
    pub request: bool,
    pub delay: Option<u64>,
}

pub open spec fn mode_base(mode: u8) -> Option<u64> {
    if mode == 0 {
        None
    } else if mode == 1 {
        Some(45)
    } else if mode == 2 {
        Some(300)
    } else if mode == 3 {
        Some(900)
    } else {
        None
    }
}

pub fn base_seconds(mode: u8) -> (seconds: Option<u64>)
    ensures seconds == mode_base(mode)
{
    if mode == 0 {
        None
    } else if mode == 1 {
        Some(45)
    } else if mode == 2 {
        Some(300)
    } else if mode == 3 {
        Some(900)
    } else {
        None
    }
}

/// `hint` is the provider's Retry-After. The result stays at least the mode
/// interval and at most one hour.
pub fn rate_delay(base: u64, hint: u64) -> (delay: u64)
    requires
        base == 45 || base == 300 || base == 900,
    ensures
        delay >= base,
        delay <= 3600,
{
    let capped = if hint > 3600 {
        3600
    } else {
        hint
    };
    if capped > base {
        capped
    } else {
        base
    }
}

/// `mode` is 0 manual, 1 active, 2 background, 3 battery.
/// `last` is 0 clear, 1 failed, 2 rate-limited with no hint.
/// A hint uses `rate_delay` instead of this function.
pub fn next_delay(mode: u8, online: bool, last: u8) -> (next: Next)
    ensures
        !online ==> !next.request && next.delay is None,
        online && mode == 0 ==> next.request && next.delay is None,
        online && mode == 1 && last == 0 ==> next.delay == Some(45u64),
        online && mode == 2 && last == 0 ==> next.delay == Some(300u64),
        online && mode == 3 && last == 0 ==> next.delay == Some(900u64),
        online && mode == 1 && last == 2 ==> next.delay == Some(90u64),
        online && mode == 2 && last == 2 ==> next.delay == Some(600u64),
        online && mode == 3 && last == 2 ==> next.delay == Some(1800u64),
{
    if !online {
        Next { request: false, delay: None }
    } else {
        match base_seconds(mode) {
            None => Next { request: true, delay: None },
            Some(seconds) => {
                let delay = if last == 2 {
                    seconds * 2
                } else {
                    seconds
                };
                Next { request: true, delay: Some(delay) }
            },
        }
    }
}

} // verus!

fn main() {}
