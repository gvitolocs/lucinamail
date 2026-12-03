//! Bounded in-flight requests, without pulling in a runtime.
//!
//! Gmail counts concurrent requests per user, and C04 fixes the default at four. The gate
//! below is written against `std::task::Waker` so it works under whatever executor the
//! desktop app runs, and it is fair in the common case: a freed permit wakes a queued
//! caller. Under a race a newcomer can claim the permit first, which costs ordering but
//! never the cap.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

pub(crate) struct Semaphore {
    state: Mutex<State>,
}

struct State {
    available: usize,
    waiters: VecDeque<Waker>,
}

impl Semaphore {
    pub(crate) fn new(permits: usize) -> Self {
        Self {
            state: Mutex::new(State {
                available: permits.max(1),
                waiters: VecDeque::new(),
            }),
        }
    }

    pub(crate) fn acquire(&self) -> Acquire<'_> {
        Acquire { gate: self }
    }

    pub(crate) fn available(&self) -> usize {
        self.lock().available
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // A panic elsewhere must not wedge the mailbox shut; the guarded fields stay valid.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Takes a permit, or queues the caller and returns false. Doing both under one lock is
    /// what keeps a release that races this call from leaving a caller asleep forever.
    fn claim_or_queue(&self, waker: &Waker) -> bool {
        let mut state = self.lock();
        if state.available > 0 {
            state.available -= 1;
            return true;
        }
        state.waiters.push_back(waker.clone());
        false
    }

    fn release(&self) {
        let mut state = self.lock();
        state.available += 1;
        let woken = state.waiters.pop_front();
        drop(state);
        if let Some(waker) = woken {
            waker.wake();
        }
    }
}

/// One held permit. Dropping it frees the slot.
pub(crate) struct Permit<'a> {
    gate: &'a Semaphore,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.gate.release();
    }
}

pub(crate) struct Acquire<'a> {
    gate: &'a Semaphore,
}

impl<'a> Future for Acquire<'a> {
    type Output = Permit<'a>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Permit<'a>> {
        let gate: &'a Semaphore = self.gate;
        if gate.claim_or_queue(cx.waker()) {
            Poll::Ready(Permit { gate })
        } else {
            Poll::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Semaphore;
    use crate::testkit::block_on;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    #[test]
    fn never_admits_more_than_four_callers_at_once() {
        let gate = Arc::new(Semaphore::new(4));
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(Barrier::new(16));

        let workers: Vec<_> = (0..16)
            .map(|_| {
                let gate = Arc::clone(&gate);
                let live = Arc::clone(&live);
                let peak = Arc::clone(&peak);
                let start = Arc::clone(&start);
                std::thread::spawn(move || {
                    start.wait();
                    block_on(async {
                        let _permit = gate.acquire().await;
                        let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(2));
                        live.fetch_sub(1, Ordering::SeqCst);
                    })
                })
            })
            .collect();

        for worker in workers {
            worker.join().expect("every caller is eventually admitted");
        }
        assert!(
            peak.load(Ordering::SeqCst) <= 4,
            "peak in-flight was {}",
            peak.load(Ordering::SeqCst)
        );
        assert_eq!(live.load(Ordering::SeqCst), 0);
        assert_eq!(gate.available(), 4);
    }

    #[test]
    fn a_caller_that_waits_is_admitted_once_the_holder_finishes() {
        let gate = Arc::new(Semaphore::new(1));
        let holder = block_on(gate.acquire());
        assert_eq!(gate.available(), 0);

        let waiting = Arc::clone(&gate);
        let joiner = std::thread::spawn(move || block_on(async move { waiting.acquire().await }));
        std::thread::sleep(Duration::from_millis(20));
        drop(holder);

        let _permit = joiner.join().expect("the waiter acquires the freed slot");
        assert_eq!(gate.available(), 0);
    }

    #[test]
    fn dropping_a_permit_returns_the_slot() {
        let gate = Semaphore::new(2);
        let permit = block_on(gate.acquire());
        assert_eq!(gate.available(), 1);
        drop(permit);
        assert_eq!(gate.available(), 2);
    }
}
