//! Test doubles: no socket, no clock, no keyring.
//!
//! Everything the provider needs from the outside is a trait, so the whole surface is
//! replaced here and each behavior C04 promises is asserted against a recorded request.

use crate::transport::{HttpRequest, HttpResponse, HttpTransport, Scheduler, TokenBroker};
use async_trait::async_trait;
use mail_core::{MailError, MailResult};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::pin;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

/// Drives one future to completion on the calling thread.
///
/// `Thread::unpark` hands out a permit, so a wake that lands between `poll` and `park` is not
/// lost.
pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    struct ThreadWaker(std::thread::Thread);

    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::park(),
        }
    }
}

/// A scripted HTTP answer. An error *status* is still `Ok`: the exchange produced a response.
pub(crate) fn response(status: u16, body: &str) -> MailResult<HttpResponse> {
    Ok(HttpResponse {
        status,
        headers: Vec::new(),
        body: body.to_string(),
    })
}

pub(crate) fn response_with(
    status: u16,
    headers: &[(&str, &str)],
    body: &str,
) -> MailResult<HttpResponse> {
    Ok(HttpResponse {
        status,
        headers: headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
        body: body.to_string(),
    })
}

pub(crate) fn transport_died(detail: &str) -> MailResult<HttpResponse> {
    Err(crate::transport::no_response(detail))
}

/// The tail of a script that ran dry: a caller that asks for more requests than it scheduled
/// is reporting its own bug, and this makes that legible in the failure.
pub(crate) fn script_exhausted() -> MailResult<HttpResponse> {
    Err(MailError::Other("fake transport has no scripted reply left".into()))
}

/// Yields `rounds` times, waking itself each time, so several futures really are in flight at
/// once under [`block_on`] without a runtime. A `thread::sleep` in that position would
/// serialize the callers on one thread and every measurement of overlap would report one.
struct Ticks {
    rounds: usize,
}

impl Future for Ticks {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.rounds == 0 {
            return Poll::Ready(());
        }
        self.rounds -= 1;
        // `Thread::unpark` leaves a permit, so the park in `block_on` returns at once.
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// A transport that answers from a script and records what it was asked to do.
pub(crate) struct FakeTransport {
    state: Mutex<State>,
    ticks: usize,
}

struct State {
    requests: Vec<HttpRequest>,
    replies: VecDeque<MailResult<HttpResponse>>,
    live: usize,
    peak: usize,
}

impl FakeTransport {
    pub(crate) fn scripted(replies: Vec<MailResult<HttpResponse>>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                requests: Vec::new(),
                replies: replies.into(),
                live: 0,
                peak: 0,
            }),
            ticks: 0,
        })
    }

    /// Answers every call with the same status and body, for routes a test is not about.
    pub(crate) fn always(status: u16, body: &str) -> Arc<Self> {
        let replies = (0..64).map(|_| response(status, body)).collect();
        Self::scripted(replies)
    }

    /// Like [`FakeTransport::scripted`], but each call stays in flight for `ticks` polling
    /// rounds, so a test can observe how many requests were genuinely simultaneous.
    pub(crate) fn pending(
        replies: Vec<MailResult<HttpResponse>>,
        ticks: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                requests: Vec::new(),
                replies: replies.into(),
                live: 0,
                peak: 0,
            }),
            ticks,
        })
    }

    pub(crate) fn requests(&self) -> Vec<HttpRequest> {
        self.state.lock().unwrap().requests.clone()
    }

    pub(crate) fn calls(&self) -> usize {
        self.state.lock().unwrap().requests.len()
    }

    pub(crate) fn url_of(&self, index: usize) -> String {
        self.state
            .lock()
            .unwrap()
            .requests
            .get(index)
            .map(|request| request.url.clone())
            .unwrap_or_default()
    }

    pub(crate) fn query_of(&self, index: usize) -> Vec<(String, String)> {
        self.state
            .lock()
            .unwrap()
            .requests
            .get(index)
            .map(|request| request.query_pairs())
            .unwrap_or_default()
    }

    pub(crate) fn bodies(&self) -> Vec<Option<String>> {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .map(|request| request.body.clone())
            .collect()
    }

    pub(crate) fn peak_in_flight(&self) -> usize {
        self.state.lock().unwrap().peak
    }
}

#[async_trait]
impl HttpTransport for FakeTransport {
    async fn send(&self, request: &HttpRequest) -> MailResult<HttpResponse> {
        let reply = {
            let mut state = self.state.lock().unwrap();
            state.requests.push(request.clone());
            state.live += 1;
            state.peak = state.peak.max(state.live);
            state.replies.pop_front()
        };
        if self.ticks > 0 {
            Ticks { rounds: self.ticks }.await;
        }
        {
            let mut state = self.state.lock().unwrap();
            state.live = state.live.saturating_sub(1);
        }
        reply.unwrap_or_else(script_exhausted)
    }
}

/// Hands out a distinct token per call and counts refresh attempts.
pub(crate) struct FakeBroker {
    issued: AtomicUsize,
    refreshes: AtomicUsize,
    broken: AtomicUsize,
}

impl FakeBroker {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            issued: AtomicUsize::new(0),
            refreshes: AtomicUsize::new(0),
            broken: AtomicUsize::new(0),
        })
    }

    /// A broker whose refresh fails, the way an expired refresh token does.
    pub(crate) fn with_broken_refresh() -> Arc<Self> {
        let broker = FakeBroker::new();
        broker.broken.store(1, Ordering::SeqCst);
        broker
    }

    pub(crate) fn refreshes(&self) -> usize {
        self.refreshes.load(Ordering::SeqCst)
    }

    pub(crate) fn tokens_issued(&self) -> usize {
        self.issued.load(Ordering::SeqCst)
    }
}

impl Default for FakeBroker {
    fn default() -> Self {
        Self {
            issued: AtomicUsize::new(0),
            refreshes: AtomicUsize::new(0),
            broken: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl TokenBroker for FakeBroker {
    async fn access_token(&self) -> MailResult<String> {
        Ok(format!(
            "token-{}",
            self.issued.fetch_add(1, Ordering::SeqCst) + 1
        ))
    }

    async fn refresh(&self) -> MailResult<()> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        if self.broken.load(Ordering::SeqCst) > 0 {
            return Err(MailError::Unauthenticated);
        }
        Ok(())
    }
}

/// Records the delays the retry policy asked for, never waits, and moves its own clock by what
/// it was asked to wait. A fake clock that stands still cannot prove a deadline works.
pub(crate) struct FakeScheduler {
    now: AtomicI64,
    delays: Mutex<Vec<u64>>,
}

impl FakeScheduler {
    pub(crate) fn at(now: i64) -> Arc<Self> {
        Arc::new(Self {
            now: AtomicI64::new(now),
            delays: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn delays(&self) -> Vec<u64> {
        self.delays.lock().unwrap().clone()
    }

    pub(crate) fn total_waited(&self) -> u64 {
        self.delays.lock().unwrap().iter().sum()
    }
}

#[async_trait]
impl Scheduler for FakeScheduler {
    fn now_millis(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }

    async fn sleep(&self, delay: Duration) -> MailResult<()> {
        let millis = delay.as_millis();
        self.delays
            .lock()
            .unwrap()
            .push(u64::try_from(millis).unwrap_or(u64::MAX));
        self.now
            .fetch_add(i64::try_from(millis).unwrap_or(i64::MAX), Ordering::SeqCst);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::Method;

    fn request() -> HttpRequest {
        HttpRequest {
            method: Method::Get,
            url: "https://gmail.googleapis.com/gmail/v1/users/me/profile?quotaUser=me%40x.test"
                .to_string(),
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(30),
        }
    }

    #[test]
    fn the_double_records_every_request_it_was_given() {
        let transport = FakeTransport::scripted(vec![response(200, "{}")]);
        block_on(transport.send(&request())).expect("scripted reply");
        assert_eq!(transport.calls(), 1);
        assert_eq!(
            transport.query_of(0),
            vec![("quotaUser".to_string(), "me@x.test".to_string())]
        );
        assert!(
            block_on(transport.send(&request())).is_err(),
            "the script ran out instead of answering forever"
        );
    }

    #[test]
    fn the_fake_scheduler_records_delays_and_moves_its_own_clock() {
        let clock = FakeScheduler::at(1_700_000_000_000);
        block_on(clock.sleep(Duration::from_millis(2_500))).expect("sleeps");
        assert_eq!(clock.delays(), vec![2_500]);
        assert_eq!(clock.total_waited(), 2_500);
        assert_eq!(clock.now_millis(), 1_700_000_002_500);
    }

    #[test]
    fn a_broken_broker_reports_the_dead_credential_rather_than_a_retry_loop() {
        let broker = FakeBroker::with_broken_refresh();
        assert_eq!(
            block_on(broker.refresh()),
            Err(MailError::Unauthenticated),
            "the caller sees a reauth error, not another attempt"
        );
        assert_eq!(broker.refreshes(), 1);
        assert_eq!(block_on(broker.access_token()).expect("token"), "token-1");
    }
}
