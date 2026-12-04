// The outbox contract (C10): delivery_unknown is never put back on the queue.
// A failure before the request is written may return to queued. A failure
// after the request may have been sent becomes delivery_unknown.
use vstd::prelude::*;

verus! {

/// 0 draft, 1 queued, 2 sending, 3 sent, 4 failed, 5 delivery_unknown.
pub open spec fn is_send_state(state: u8) -> bool {
    state <= 5
}

pub fn after_socket_failure(wrote_request: bool) -> (state: u8)
    ensures
        is_send_state(state),
        wrote_request ==> state == 5,
        !wrote_request ==> state == 1,
{
    if wrote_request {
        5
    } else {
        1
    }
}

/// Automatic resume. delivery_unknown stays delivery_unknown.
pub fn resume(state: u8) -> (next: u8)
    requires
        is_send_state(state),
    ensures
        is_send_state(next),
        state == 5 ==> next == 5,
        state == 4 ==> next == 1,
        state != 4 && state != 5 ==> next == state,
{
    if state == 5 {
        5
    } else if state == 4 {
        1
    } else {
        state
    }
}

} // verus!

fn main() {}
