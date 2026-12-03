//! One test per behavior C04 promises, each asserted against the requests the client actually
//! asked the transport to make. Nothing here touches a socket, a clock, or a keyring.

use crate::client::{
    is_history_expired, GmailClient, GmailConfig, ListRequest, DEFAULT_CONCURRENCY,
};
use crate::json::Json;
use crate::testkit::{
    block_on, response, response_with, transport_died, FakeBroker, FakeScheduler, FakeTransport,
};
use crate::transport::{no_response, HttpTransport, HttpResponse, Method, Scheduler, TokenBroker};
use mail_core::{
    AccountId, Draft, FolderKind, MailError, MailProvider, MailResult, MessageChanges, MessageKey,
    OutgoingMessage, SendState, SyncChange, SyncCursor, ThreadKey,
};
use std::sync::Arc;
use std::time::Duration;

const NOW: i64 = 1_700_000_000_000;

fn config() -> GmailConfig {
    GmailConfig {
        account: AccountId::new("personal"),
        email: "me@x.test".to_string(),
        display_name: "Me".to_string(),
        ..GmailConfig::default()
    }
}

struct Harness {
    transport: Arc<FakeTransport>,
    broker: Arc<FakeBroker>,
    clock: Arc<FakeScheduler>,
    client: GmailClient,
}

impl Harness {
    fn scripted(replies: Vec<MailResult<HttpResponse>>) -> Self {
        Self::build(FakeTransport::scripted(replies), FakeBroker::new(), config())
    }

    fn pending(replies: Vec<MailResult<HttpResponse>>, ticks: usize) -> Self {
        Self::build(
            FakeTransport::pending(replies, ticks),
            FakeBroker::new(),
            config(),
        )
    }

    fn with_config(replies: Vec<MailResult<HttpResponse>>, config: GmailConfig) -> Self {
        Self::build(FakeTransport::scripted(replies), FakeBroker::new(), config)
    }

    fn with_broker(replies: Vec<MailResult<HttpResponse>>, broker: Arc<FakeBroker>) -> Self {
        Self::build(FakeTransport::scripted(replies), broker, config())
    }

    fn build(
        transport: Arc<FakeTransport>,
        broker: Arc<FakeBroker>,
        config: GmailConfig,
    ) -> Self {
        let clock = FakeScheduler::at(NOW);
        let client = GmailClient::new(
            config,
            Arc::clone(&transport) as Arc<dyn HttpTransport>,
            Arc::clone(&broker) as Arc<dyn TokenBroker>,
            Arc::clone(&clock) as Arc<dyn Scheduler>,
        );
        Self {
            transport,
            broker,
            clock,
            client,
        }
    }

    fn param(&self, index: usize, name: &str) -> Option<String> {
        self.transport
            .query_of(index)
            .into_iter()
            .find(|(have, _)| have == name)
            .map(|(_, value)| value)
    }

    fn params(&self, index: usize, name: &str) -> Vec<String> {
        self.transport
            .query_of(index)
            .into_iter()
            .filter(|(have, _)| have == name)
            .map(|(_, value)| value)
            .collect()
    }

    fn body(&self, index: usize) -> String {
        self.transport
            .bodies()
            .get(index)
            .and_then(|body| body.clone())
            .unwrap_or_default()
    }

    fn url(&self, index: usize) -> String {
        self.transport.url_of(index)
    }

    fn method(&self, index: usize) -> Method {
        self.transport.requests()[index].method
    }

    fn header(&self, index: usize, name: &str) -> Option<String> {
        self.transport.requests()[index]
            .header(name)
            .map(str::to_string)
    }
}

/// A `messages.get?format=full` body, small enough to read in a test.
fn full(id: &str) -> String {
    format!(
        r#"{{"id":"{id}","threadId":"thread-{id}","labelIds":["INBOX","UNREAD"],
"snippet":"note {id}","internalDate":"1700000000000",
"payload":{{"mimeType":"text/plain","headers":[
{{"name":"From","value":"Ada Lovelace <ada@x.test>"}},
{{"name":"Subject","value":"Build {id}"}}],
"body":{{"data":"aGVsbG8","size":5}}}}}}"#
    )
}

fn ok_full(id: &str) -> MailResult<HttpResponse> {
    response(200, &full(id))
}

// ---- pagination ------------------------------------------------------------

#[test]
fn pagination_follows_next_page_token_until_it_is_absent() {
    let h = Harness::scripted(vec![
        response(200, r#"{"messages":[{"id":"a"},{"id":"b"}],"nextPageToken":"p2"}"#),
        response(200, r#"{"messages":[{"id":"c"}],"nextPageToken":"p3"}"#),
        response(200, r#"{"messages":[{"id":"d"}]}"#),
    ]);
    let ids = block_on(h.client.all_message_ids(ListRequest::default())).expect("drained");
    assert_eq!(ids, vec!["a", "b", "c", "d"]);
    assert_eq!(h.transport.calls(), 3, "every page until the token is gone");
    assert_eq!(h.param(1, "pageToken").as_deref(), Some("p2"));
    assert_eq!(h.param(2, "pageToken").as_deref(), Some("p3"));
    assert_eq!(
        h.url(0),
        "https://gmail.googleapis.com/gmail/v1/users/me/messages?maxResults=100&quotaUser=me%40x.test",
        "the users/me prefix, the page size, and the attribution parameter are all on the wire"
    );
}

#[test]
fn a_page_that_fails_fails_the_whole_listing_instead_of_returning_a_prefix() {
    let h = Harness::scripted(vec![
        response(200, r#"{"messages":[{"id":"a"}],"nextPageToken":"p2"}"#),
        response(400, r#"{"error":{"code":400,"message":"bad page token"}}"#),
    ]);
    let error = block_on(h.client.all_message_ids(ListRequest::default())).unwrap_err();
    assert_eq!(error, MailError::Permanent("bad page token".to_string()));
    assert_eq!(h.transport.calls(), 2);
}

#[test]
fn a_trash_view_asks_for_the_labels_gmail_hides_by_default() {
    let h = Harness::scripted(vec![response(200, r#"{"messages":[{"id":"t"}]}"#)]);
    let request = ListRequest::for_folder(FolderKind::Trash, "");
    block_on(h.client.message_page(&request)).expect("page");
    assert_eq!(h.param(0, "includeSpamTrash").as_deref(), Some("true"));
    assert_eq!(h.param(0, "labelIds").as_deref(), Some("TRASH"));
}

#[test]
fn a_search_reaches_gmail_as_one_q_string_with_its_labels() {
    let h = Harness::scripted(vec![response(200, r#"{"messages":[]}"#)]);
    let query = mail_core::parse_search("from:github.com is:unread").expect("parsed");
    let request = ListRequest {
        q: crate::query::search_to_gmail_query(&query),
        max_results: Some(50),
        ..ListRequest::default()
    };
    block_on(h.client.message_page(&request)).expect("page");
    assert_eq!(
        h.param(0, "q").as_deref(),
        Some("from:github.com is:unread"),
        "the operators are Gmail's own, so the server and the local index agree"
    );
    assert_eq!(h.param(0, "maxResults").as_deref(), Some("50"));
}

// ---- ids, bodies, and the shape of a message -------------------------------

#[test]
fn ids_too_large_for_a_number_stay_strings() {
    let h = Harness::scripted(vec![response(
        200,
        r#"{"emailAddress":"me@x.test","historyId":"18446744073709551615","totalMessages":1234567890123}"#,
    )]);
    let checkpoint = block_on(h.client.history_checkpoint()).expect("checkpoint");
    assert_eq!(checkpoint.history_id, "18446744073709551615");

    let big = r#"{"id":"1795123456789012345","threadId":"1795999999999999999","labelIds":["INBOX"],"payload":{"headers":[{"name":"From","value":"a@x.test"}]}}"#;
    let h = Harness::scripted(vec![response(200, big)]);
    let message = block_on(h.client.message_json("1795123456789012345")).expect("message");
    assert_eq!(message.text_field("threadId"), Some("1795999999999999999"));
    let fetched = block_on(h.client.fetch_message(&MessageKey {
        account: AccountId::new("personal"),
        remote_id: "1795123456789012345".to_string(),
    }))
    .expect("fetched");
    assert_eq!(fetched.summary.thread.remote_id, "1795999999999999999");
    assert_eq!(fetched.summary.key.remote_id, "1795123456789012345");
}

#[test]
fn a_body_is_read_from_base64url_that_has_no_padding() {
    let h = Harness::scripted(vec![ok_full("m1")]);
    let message = block_on(h.client.fetch_message(&MessageKey {
        account: AccountId::new("personal"),
        remote_id: "m1".to_string(),
    }))
    .expect("message");
    assert_eq!(message.body.plain, "hello", "aGVsbG8= minus its pad");
    assert_eq!(message.summary.from_email, "ada@x.test");
    assert_eq!(message.summary.from_name, "Ada Lovelace");
    assert_eq!(message.summary.subject, "Build m1");
    assert!(message.summary.unread);
    assert_eq!(message.summary.folder, FolderKind::Inbox);
}

#[test]
fn an_html_part_is_handed_over_unsanitized_for_c05_to_reduce() {
    let body = r#"{
        "id":"m2","threadId":"t2","labelIds":["INBOX"],
        "payload":{"mimeType":"multipart/alternative","headers":[{"name":"From","value":"a@x.test"}],
          "parts":[
            {"mimeType":"text/plain","filename":"","body":{"data":"aGVsbG8"}},
            {"mimeType":"text/html","filename":"","body":{"data":"PGI+aGk8L2I+"}},
            {"mimeType":"image/png","filename":"logo.png",
             "headers":[{"name":"Content-ID","value":"<cid-9>"}],
             "body":{"attachmentId":"att-1","size":8}}
          ]}}"#;
    let h = Harness::scripted(vec![response(200, body)]);
    let raw = block_on(h.client.fetch(&MessageKey {
        account: AccountId::new("personal"),
        remote_id: "m2".to_string(),
    }))
    .expect("raw message");
    assert_eq!(raw.raw_html.as_deref(), Some("<b>hi</b>"));
    assert_eq!(
        raw.message.body.sanitized_html, None,
        "this crate does not own sanitizing, so it must not claim to have done it"
    );
    assert_eq!(raw.message.body.plain, "hello");
    assert_eq!(raw.message.body.attachments.len(), 1);
    let attachment = &raw.message.body.attachments[0];
    assert_eq!((attachment.id.as_str(), attachment.filename.as_str(), attachment.size), ("att-1", "logo.png", 8));
    assert_eq!(attachment.inline_cid.as_deref(), Some("cid-9"));
    assert!(raw.message.summary.has_attachment);
}

#[test]
fn an_attachment_download_returns_decoded_bytes() {
    let h = Harness::scripted(vec![response(200, r#"{"data":"-_8A","size":3}"#)]);
    let bytes = block_on(h.client.attachment("m1", "att-1")).expect("bytes");
    assert_eq!(bytes, vec![0xfb, 0xff, 0x00], "the url-safe alphabet, unpadded");
    assert_eq!(h.url(0), "https://gmail.googleapis.com/gmail/v1/users/me/messages/m1/attachments/att-1?size=full");
}

#[test]
fn a_thread_is_read_as_its_messages_in_order() {
    let body = format!(
        r#"{{"id":"t9","messages":[{},{}]}}"#,
        full("first"),
        full("second")
    );
    let h = Harness::scripted(vec![response(200, &body)]);
    let messages = block_on(
        h.client.fetch_thread(&ThreadKey {
            account: AccountId::new("personal"),
            remote_id: "t9".to_string(),
        }),
    )
    .expect("thread");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].summary.key.remote_id, "first");
    assert_eq!(messages[1].summary.key.remote_id, "second");
    assert_eq!(h.param(0, "format").as_deref(), Some("full"));
}

// ---- history ---------------------------------------------------------------

#[test]
fn history_walks_every_page_and_returns_the_newest_checkpoint() {
    let h = Harness::scripted(vec![
        response(
            200,
            r#"{"history":[{"id":"10","messages":[{"id":"a"}]}],"historyId":"10","nextPageToken":"p2"}"#,
        ),
        response(
            200,
            r#"{"history":[{"id":"20","messagesDeleted":[{"id":"b"}]}],"historyId":"20"}"#,
        ),
    ]);
    let batch = block_on(h.client.history("9")).expect("batch");
    assert_eq!(h.transport.calls(), 2);
    assert_eq!(batch.records.len(), 2);
    assert_eq!(batch.records[0].added, vec!["a".to_string()]);
    assert_eq!(batch.records[1].deleted, vec!["b".to_string()]);
    assert_eq!(batch.history_id, "20", "the checkpoint sits at the last page Gmail served");
    assert_eq!(h.param(0, "startHistoryId").as_deref(), Some("9"));
    assert_eq!(h.param(1, "pageToken").as_deref(), Some("p2"));
}

#[test]
fn an_expired_history_checkpoint_is_not_reported_as_a_missing_message() {
    let h = Harness::scripted(vec![response(
        404,
        r#"{"error":{"code":404,"message":"History is not available for the specified user.","errors":[{"reason":"failedPrecondition"}]}}"#,
    )]);
    let error = block_on(h.client.history("7")).unwrap_err();
    assert!(is_history_expired(&error), "C06 reconciles on this, it must not wipe");
    assert_eq!(
        error.to_string(),
        "history checkpoint expired",
        "the display string the contract names"
    );
    assert_eq!(
        h.transport.calls(),
        1,
        "an expired checkpoint is definitive; retrying cannot make history come back"
    );
}

#[test]
fn a_404_on_a_message_is_still_a_plain_not_found() {
    let h = Harness::scripted(vec![response(
        404,
        r#"{"error":{"code":404,"message":"Email not found"}}"#,
    )]);
    let key = MessageKey {
        account: AccountId::new("personal"),
        remote_id: "gone".to_string(),
    };
    assert_eq!(
        block_on(h.client.fetch_message(&key)).err(),
        Some(MailError::NotFound)
    );
    assert_eq!(h.transport.calls(), 1);
}

#[test]
fn a_history_id_that_is_not_digits_is_refused_before_the_request() {
    let h = Harness::scripted(vec![]);
    let error = block_on(h.client.history("1e19")).unwrap_err();
    assert!(matches!(error, MailError::Permanent(_)), "{error:?}");
    assert_eq!(h.transport.calls(), 0);
}

#[test]
fn a_sync_without_a_checkpoint_returns_the_checkpoint_and_no_changes() {
    let h = Harness::scripted(vec![response(200, r#"{"historyId":"42"}"#)]);
    let batch = block_on(h.client.sync(None)).expect("baseline");
    assert!(batch.changes.is_empty());
    assert_eq!(batch.next_cursor.map(|cursor| cursor.history_id), Some("42".to_string()));
    assert!(!batch.more);
    assert_eq!(h.transport.calls(), 1);
}

#[test]
fn a_sync_deletes_a_message_that_history_deleted_after_adding_it() {
    let h = Harness::scripted(vec![
        response(
            200,
            r#"{"history":[{"id":"5","messages":[{"id":"a"}]},{"id":"6","messagesDeleted":[{"id":"a"}]}],"historyId":"6"}"#,
        ),
        ok_full("a"),
    ]);
    let batch = block_on(h.client.sync(Some(SyncCursor {
        history_id: "4".to_string(),
    })))
    .expect("batch");
    assert_eq!(
        batch.changes,
        vec![SyncChange::Deleted {
            key: MessageKey {
                account: AccountId::new("personal"),
                remote_id: "a".to_string(),
            },
        }],
        "the last word Gmail gave is that it is gone"
    );
    assert_eq!(batch.next_cursor.unwrap().history_id, "6");
}

#[test]
fn a_message_that_vanishes_mid_batch_becomes_a_deletion() {
    let h = Harness::scripted(vec![
        response(
            200,
            r#"{"history":[{"id":"8","messages":[{"id":"a"},{"id":"b"}]}],"historyId":"8"}"#,
        ),
        response(404, r#"{"error":{"code":404,"message":"Email not found"}}"#),
        ok_full("b"),
    ]);
    let batch = block_on(h.client.sync(Some(SyncCursor {
        history_id: "7".to_string(),
    })))
    .expect("batch");
    let deleted: Vec<String> = batch
        .changes
        .iter()
        .filter_map(|change| match change {
            SyncChange::Deleted { key } => Some(key.remote_id.clone()),
            _ => None,
        })
        .collect();
    let upserted: Vec<String> = batch
        .changes
        .iter()
        .filter_map(|change| match change {
            SyncChange::Upsert(message) => Some(message.summary.key.remote_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(deleted, vec!["a".to_string()]);
    assert_eq!(upserted, vec!["b".to_string()]);
}

#[test]
fn a_sync_that_cannot_resolve_a_message_returns_no_cursor() {
    let h = Harness::scripted(vec![
        response(
            200,
            r#"{"history":[{"id":"8","messages":[{"id":"a"},{"id":"b"}]}],"historyId":"8"}"#,
        ),
        ok_full("a"),
        response(403, r#"{"error":{"code":403,"message":"insufficient"}}"#),
    ]);
    let error = block_on(h.client.sync(Some(SyncCursor {
        history_id: "7".to_string(),
    })))
    .expect_err("the batch is incomplete");
    assert_eq!(error, MailError::Permanent("insufficient".to_string()));
}

#[test]
fn resolving_history_keeps_at_most_four_requests_in_flight() {
    let records: Vec<String> = (0..6)
        .map(|index| format!(r#"{{"id":"9","messages":[{{"id":"m{index}"}}]}}"#))
        .collect();
    let mut replies = vec![format!(
        r#"{{"history":[{}],"historyId":"9"}}"#,
        records.join(",")
    )];
    replies.extend((0..6).map(|index| full(&format!("m{index}"))));
    let h = Harness::pending(
        replies
            .iter()
            .map(|body| response(200, body))
            .collect::<Vec<_>>(),
        2,
    );
    let batch = block_on(h.client.sync(Some(SyncCursor {
        history_id: "8".to_string(),
    })))
    .expect("batch");
    assert_eq!(batch.changes.len(), 6);
    assert_eq!(h.transport.calls(), 7);
    assert_eq!(
        h.transport.peak_in_flight(),
        DEFAULT_CONCURRENCY,
        "the fan-out is bounded, and it does use the whole window"
    );
}

// ---- 401 ------------------------------------------------------------------

#[test]
fn a_401_refreshes_the_token_once_and_replays_the_read() {
    let h = Harness::scripted(vec![
        response(401, r#"{"error":{"code":401,"message":"Invalid Credentials"}}"#),
        response(200, r#"{"historyId":"1"}"#),
    ]);
    let profile = block_on(h.client.profile_json()).expect("profile after refresh");
    assert_eq!(profile.text_field("historyId"), Some("1"));
    assert_eq!(h.broker.refreshes(), 1, "exactly one refresh");
    assert_eq!(h.transport.calls(), 2);
    assert_eq!(h.header(0, "Authorization").as_deref(), Some("Bearer token-1"));
    assert_eq!(
        h.header(1, "Authorization").as_deref(),
        Some("Bearer token-2"),
        "the replay is made with the refreshed token, not the one that was refused"
    );
}

#[test]
fn a_second_401_ends_the_operation_instead_of_refreshing_again() {
    let h = Harness::scripted(vec![
        response(401, r#"{"error":{"code":401,"message":"Invalid Credentials"}}"#),
        response(401, r#"{"error":{"code":401,"message":"Invalid Credentials"}}"#),
        response(200, r#"{"historyId":"1"}"#),
    ]);
    assert_eq!(
        block_on(h.client.profile_json()).err(),
        Some(MailError::Unauthenticated)
    );
    assert_eq!(h.broker.refreshes(), 1);
    assert_eq!(h.transport.calls(), 2, "the third reply was never asked for");
}

#[test]
fn a_dead_refresh_token_surfaces_as_unauthenticated_without_a_retry_loop() {
    let h = Harness::with_broker(
        vec![response(401, r#"{"error":{"code":401,"message":"Invalid Credentials"}}"#)],
        FakeBroker::with_broken_refresh(),
    );
    assert_eq!(
        block_on(h.client.profile_json()).err(),
        Some(MailError::Unauthenticated)
    );
    assert_eq!(h.broker.refreshes(), 1);
    assert_eq!(h.transport.calls(), 1);
}

// ---- 429 and 5xx ----------------------------------------------------------

#[test]
fn a_rate_limited_read_waits_for_retry_after_when_it_is_the_longer_wait() {
    let mut config = config();
    config.operation_deadline = Duration::from_secs(600);
    let h = Harness::with_config(
        vec![
            response_with(429, &[("Retry-After", "120")], r#"{"error":{"code":429}}"#),
            response(200, r#"{"historyId":"3"}"#),
        ],
        config,
    );
    block_on(h.client.profile_json()).expect("profile after backing off");
    assert_eq!(
        h.clock.delays(),
        vec![120_000],
        "the server-supplied wait beats the local ladder"
    );
    assert_eq!(h.transport.calls(), 2);
}

#[test]
fn a_quota_403_is_treated_as_rate_limiting_and_waits_the_long_ladder() {
    let h = Harness::scripted(vec![
        response(
            403,
            r#"{"error":{"code":403,"message":"Quota exceeded","errors":[{"reason":"userRateLimitExceeded"}]}}"#,
        ),
        response(200, r#"{"historyId":"3"}"#),
    ]);
    block_on(h.client.profile_json()).expect("profile after the quota wait");
    let waited = h.clock.total_waited();
    assert!(
        (60_000..=75_000).contains(&waited),
        "60 s with at most 25 % jitter, not the 2 s transient step: {waited}"
    );
}

#[test]
fn a_transient_read_retries_with_backoff_and_then_gives_up() {
    let h = Harness::scripted(vec![
        response(503, r#"{"error":{"code":503,"message":"backend unavailable"}}"#),
        response(500, r#"{"error":{"code":500,"message":"internal"}}"#),
        response(502, r#"{"error":{"code":502,"message":"bad gateway"}}"#),
        response(504, r#"{"error":{"code":504,"message":"gateway timeout"}}"#),
    ]);
    let error = block_on(h.client.profile_json()).expect_err("retries run out");
    assert_eq!(error, MailError::Transient("gateway timeout".to_string()));
    assert_eq!(h.transport.calls(), 4, "the first try plus three retries");
    let delays = h.clock.delays();
    assert_eq!(delays.len(), 3);
    assert!((2_000..=2_500).contains(&delays[0]), "{delays:?}");
    assert!((4_000..=5_000).contains(&delays[1]), "{delays:?}");
    assert!((8_000..=10_000).contains(&delays[2]), "{delays:?}");
}

#[test]
fn a_transient_read_that_recovers_keeps_the_page_it_was_given() {
    let h = Harness::scripted(vec![
        response(500, r#"{"error":{"code":500,"message":"internal"}}"#),
        response(200, r#"{"messages":[{"id":"a"}],"nextPageToken":"p2"}"#),
        response(200, r#"{"messages":[{"id":"b"}]}"#),
    ]);
    let ids = block_on(h.client.all_message_ids(ListRequest::default())).expect("drained");
    assert_eq!(ids, vec!["a", "b"]);
    assert_eq!(h.transport.calls(), 3);
}

#[test]
fn a_read_that_dies_mid_flight_is_retried_and_reports_the_transport_error() {
    let h = Harness::scripted(vec![transport_died("connection reset"), response(200, r#"{"historyId":"4"}"#)]);
    block_on(h.client.profile_json()).expect("recovered");
    assert_eq!(h.transport.calls(), 2);
    assert_eq!(h.clock.delays().len(), 1);
}

#[test]
fn every_request_carries_a_timeout() {
    let h = Harness::scripted(vec![response(200, r#"{"historyId":"4"}"#)]);
    block_on(h.client.profile_json()).expect("profile");
    let request = &h.transport.requests()[0];
    assert_eq!(request.timeout, Duration::from_secs(30));
}

// ---- sending --------------------------------------------------------------

fn outgoing(remote_id: Option<&str>) -> OutgoingMessage {
    OutgoingMessage {
        draft: Draft {
            account: AccountId::new("personal"),
            local_id: "d-1".to_string(),
            remote_id: remote_id.map(str::to_string),
            to: vec!["someone@x.test".to_string()],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Re: Build".to_string(),
            plain: "hello".to_string(),
            in_reply_to: Some("<parent@x.test>".to_string()),
            references: vec!["<root@x.test>".to_string()],
            // A reply carries the conversation it belongs to whether or not it is a saved
            // draft, so the thread must not be derived from `remote_id`.
            thread: Some(ThreadKey {
                account: AccountId::new("personal"),
                remote_id: "t7".to_string(),
            }),
        },
        rfc_message_id: "<mine@lucinamail.local>".to_string(),
    }
}

#[test]
fn a_send_is_not_retried_after_a_server_error() {
    let h = Harness::scripted(vec![
        response(503, r#"{"error":{"code":503,"message":"backend unavailable"}}"#),
        response(200, r#"{"id":"sent-1"}"#),
    ]);
    let receipt = block_on(h.client.send_message(outgoing(None))).expect("receipt");
    assert_eq!(receipt.state, SendState::DeliveryUnknown);
    assert_eq!(receipt.remote_id, None);
    assert_eq!(receipt.rfc_message_id, "<mine@lucinamail.local>");
    assert_eq!(
        h.transport.calls(),
        1,
        "a second attempt could deliver the same mail twice"
    );
    assert!(h.clock.delays().is_empty(), "and there is no retry to wait for");
}

#[test]
fn a_send_that_fails_after_the_socket_accepted_reports_delivery_unknown() {
    let h = Harness::scripted(vec![no_response_reply("connection reset after the write")]);
    let receipt = block_on(h.client.send_message(outgoing(None))).expect("receipt");
    assert_eq!(receipt.state, SendState::DeliveryUnknown);
    assert_eq!(h.transport.calls(), 1);
    assert_eq!(h.method(0), Method::Post);
    assert_eq!(
        h.url(0),
        "https://gmail.googleapis.com/gmail/v1/users/me/messages/send"
    );
}

#[test]
fn a_send_gmail_refused_is_an_error_rather_than_an_unknown_outcome() {
    let h = Harness::scripted(vec![response(
        400,
        r#"{"error":{"code":400,"message":"Received header address does not comply with RFC5322"}}"#,
    )]);
    let error = block_on(h.client.send_message(outgoing(None))).expect_err("refused");
    assert_eq!(
        error,
        MailError::Permanent("Received header address does not comply with RFC5322".to_string())
    );
    assert_eq!(h.transport.calls(), 1);
}

#[test]
fn a_send_rejected_with_401_is_not_replayed_after_the_refresh() {
    let h = Harness::scripted(vec![response(
        401,
        r#"{"error":{"code":401,"message":"Invalid Credentials"}}"#,
    )]);
    assert_eq!(
        block_on(h.client.send_message(outgoing(None))).err(),
        Some(MailError::Unauthenticated)
    );
    assert_eq!(h.broker.refreshes(), 1, "the token is fixed for what comes next");
    assert_eq!(h.transport.calls(), 1, "but this send is not replayed");
}

#[test]
fn an_accepted_send_reports_the_gmail_message_id() {
    let h = Harness::scripted(vec![response(
        200,
        r#"{"id":"sent-9","threadId":"t7","labelIds":["SENT"]}"#,
    )]);
    let receipt = block_on(h.client.send_message(outgoing(None))).expect("receipt");
    assert_eq!(receipt.state, SendState::Sent);
    assert_eq!(receipt.remote_id.as_deref(), Some("sent-9"));
    let body = h.body(0);
    let json = Json::parse(&body).expect("request body is json");
    assert_eq!(json.field("threadId").and_then(Json::as_text), Some("t7"));
    let raw = json.string("raw").expect("raw rfc822");
    let decoded = crate::codec::decode_base64url(raw).expect("base64url");
    let text = String::from_utf8(decoded).expect("utf-8");
    assert!(text.contains("In-Reply-To: <parent@x.test>"), "{text}");
    assert!(text.contains("Message-ID: <mine@lucinamail.local>"), "{text}");
    assert!(text.contains("To: someone@x.test"), "{text}");
}

#[test]
fn a_send_from_a_known_draft_goes_through_drafts_send_once() {
    let h = Harness::scripted(vec![response(200, r#"{"id":"sent-3"}"#)]);
    let receipt = block_on(h.client.send_message(outgoing(Some("draft-3")))).expect("receipt");
    assert_eq!(receipt.state, SendState::Sent);
    assert_eq!(h.transport.calls(), 1);
    assert_eq!(
        h.url(0),
        "https://gmail.googleapis.com/gmail/v1/users/me/drafts/send"
    );
    let body = Json::parse(&h.body(0)).expect("json");
    assert_eq!(body.string("id"), Some("draft-3"));
    assert_eq!(
        body.field("message").and_then(|message| message.string("threadId")),
        Some("t7")
    );
}

#[test]
fn a_write_is_not_retried_even_when_gmail_asks_to_come_back() {
    let h = Harness::scripted(vec![
        response_with(429, &[("Retry-After", "5")], r#"{"error":{"code":429}}"#),
        response(200, r#"{"id":"draft-1"}"#),
    ]);
    let error = block_on(h.client.save_draft(plain_draft(None))).expect_err("the write was refused");
    assert!(
        matches!(error, MailError::RateLimited { .. }),
        "{error:?}"
    );
    assert_eq!(h.transport.calls(), 1, "a draft create may have landed; it is not replayed");
    assert!(h.clock.delays().is_empty());
}

// ---- drafts ---------------------------------------------------------------

fn plain_draft(remote_id: Option<&str>) -> Draft {
    Draft {
        account: AccountId::new("personal"),
        local_id: "local-1".to_string(),
        remote_id: remote_id.map(str::to_string),
        to: vec!["someone@x.test".to_string()],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: "Hi".to_string(),
        plain: "hello".to_string(),
        in_reply_to: None,
        references: Vec::new(),
        thread: None,
    }
}

#[test]
fn a_draft_without_a_remote_id_is_created_and_the_remote_id_comes_back() {
    let h = Harness::scripted(vec![response(
        200,
        r#"{"id":"draft-7","message":{"id":"msg-7","threadId":"t7"}}"#,
    )]);
    let saved = block_on(h.client.save_draft(plain_draft(None))).expect("saved");
    assert_eq!(saved.remote_id.as_deref(), Some("draft-7"));
    assert_eq!(saved.local_id, "local-1", "the local identity is what the caller keys on");
    assert_eq!(h.method(0), Method::Post);
    assert_eq!(h.url(0), "https://gmail.googleapis.com/gmail/v1/users/me/drafts");
    let body = Json::parse(&h.body(0)).expect("json");
    let raw = body
        .field("message")
        .and_then(|message| message.string("raw"))
        .expect("raw");
    let text = String::from_utf8(crate::codec::decode_base64url(raw).expect("decoded")).expect("utf-8");
    assert!(text.contains("Subject: Hi"), "{text}");
    assert!(
        body.field("message")
            .and_then(|message| message.string("threadId"))
            .is_none(),
        "a draft with no conversation must not invent one"
    );
}

#[test]
fn a_draft_that_already_exists_remotely_is_updated_in_place() {
    let h = Harness::scripted(vec![response(200, r#"{"id":"draft-7"}"#)]);
    block_on(h.client.save_draft(plain_draft(Some("draft-7")))).expect("saved");
    assert_eq!(h.method(0), Method::Put);
    assert_eq!(
        h.url(0),
        "https://gmail.googleapis.com/gmail/v1/users/me/drafts/draft-7"
    );
}

#[test]
fn a_draft_list_row_keeps_its_message_and_thread() {
    let h = Harness::scripted(vec![response(
        200,
        r#"{"drafts":[{"id":"d1","message":{"id":"m1","threadId":"t1"}}],"nextPageToken":"p2"}"#,
    )]);
    let page = block_on(h.client.draft_page(&ListRequest::default())).expect("page");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].message_id.as_deref(), Some("m1"));
    assert_eq!(page.items[0].thread_id.as_deref(), Some("t1"));
    assert_eq!(page.next_page_token.as_deref(), Some("p2"));
}

#[test]
fn deleting_a_draft_uses_the_delete_verb() {
    let h = Harness::scripted(vec![response(200, "{}")]);
    block_on(h.client.delete_draft("d 1")).expect("deleted");
    assert_eq!(h.method(0), Method::Delete);
    assert_eq!(
        h.url(0),
        "https://gmail.googleapis.com/gmail/v1/users/me/drafts/d%201"
    );
}

// ---- labels, folders, and changes ----------------------------------------

#[test]
fn the_seven_system_labels_become_folders_and_the_rest_stay_labels() {
    let body = r#"{"labels":[
        {"id":"INBOX","name":"Inbox","type":"system","messagesUnread":4,"messagesTotal":40},
        {"id":"UNREAD","name":"Unread","type":"system","messagesUnread":4,"messagesTotal":4},
        {"id":"STARRED","name":"Starred","type":"system","messagesUnread":0,"messagesTotal":2},
        {"id":"SNOOZED","name":"Snoozed","type":"system","messagesUnread":1,"messagesTotal":1},
        {"id":"SENT","name":"Sent","type":"system"},
        {"id":"DRAFT","name":"Drafts","type":"system"},
        {"id":"TRASH","name":"Bin","type":"system"},
        {"id":"SPAM","name":"Junk","type":"system"},
        {"id":"IMPORTANT","name":"Important","type":"system"},
        {"id":"CATEGORY_UPDATES","name":"Updates","type":"system"},
        {"id":"Label_1","name":"Work","type":"user","messagesTotal":3}
    ]}"#;
    let h = Harness::scripted(vec![response(200, body)]);
    let folders = block_on(h.client.list_folders()).expect("folders");
    let ids: Vec<&str> = folders.iter().map(|folder| folder.remote_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["INBOX", "STARRED", "SENT", "DRAFT", "TRASH", "SPAM", "Label_1"]
    );
    let inbox = folders
        .iter()
        .find(|folder| folder.remote_id == "INBOX")
        .expect("inbox");
    assert_eq!((inbox.kind, inbox.unread), (FolderKind::Inbox, 4));
    assert_eq!(inbox.name, "Inbox");
    assert_eq!(
        folders
            .iter()
            .find(|folder| folder.remote_id == "TRASH")
            .map(|folder| (folder.name.as_str(), folder.kind)),
        Some(("Bin", FolderKind::Trash)),
        "the id is the stable key; the visible name is localized"
    );
    assert_eq!(
        folders
            .iter()
            .find(|folder| folder.remote_id == "Label_1")
            .map(|folder| folder.kind),
        Some(FolderKind::Label),
        "a user label is a label, not a folder kind"
    );
    assert!(
        !ids.contains(&"UNREAD"),
        "unread is a flag; a second inbox row would be wrong"
    );
    assert!(!ids.contains(&"IMPORTANT"));
    assert!(!ids.contains(&"CATEGORY_UPDATES"));
    assert!(
        !ids.contains(&"SNOOZED"),
        "C04 names seven labels to map, and SNOOZED is not one of them, so it stays a label and \
         drops out of the folder rows; see CONTRACT-GAP.md"
    );
}

#[test]
fn a_single_label_read_reports_its_counts() {
    let h = Harness::scripted(vec![response(
        200,
        r#"{"id":"Label_1","name":"Work","type":"user","threadsUnread":2,"threadsTotal":9}"#,
    )]);
    let label = block_on(h.client.label("Label_1")).expect("label");
    assert_eq!((label.unread, label.total), (2, 9));
    assert!(!label.system);
    assert_eq!(label.kind, FolderKind::Label);
}

#[test]
fn an_unread_and_star_change_is_one_modify_and_the_trash_follows_it() {
    let h = Harness::scripted(vec![response(200, "{}"), response(200, "{}")]);
    block_on(
        h.client.modify_message(
            &MessageKey {
                account: AccountId::new("personal"),
                remote_id: "m1".to_string(),
            },
            MessageChanges {
                unread: Some(false),
                starred: Some(true),
                add_labels: vec!["Label_1".to_string()],
                remove_labels: Vec::new(),
                trash: Some(true),
            },
        ),
    )
    .expect("modified");

    let first = Json::parse(&h.body(0)).expect("json");
    assert_eq!(
        first
            .field("addLabelIds")
            .map(Json::items)
            .unwrap_or_default()
            .iter()
            .filter_map(Json::as_text)
            .collect::<Vec<&str>>(),
        vec!["STARRED", "Label_1"]
    );
    assert_eq!(
        first
            .field("removeLabelIds")
            .map(Json::items)
            .unwrap_or_default()
            .iter()
            .filter_map(Json::as_text)
            .collect::<Vec<&str>>(),
        vec!["UNREAD"]
    );
    assert_eq!(h.url(0), "https://gmail.googleapis.com/gmail/v1/users/me/messages/m1/modify");
    assert_eq!(
        h.url(1),
        "https://gmail.googleapis.com/gmail/v1/users/me/messages/m1/trash",
        "the star must not be lost by trashing first"
    );
}

#[test]
fn untrashing_uses_the_reverse_route_and_no_modify() {
    let h = Harness::scripted(vec![response(200, "{}")]);
    block_on(
        h.client.modify_message(
            &MessageKey {
                account: AccountId::new("personal"),
                remote_id: "m1".to_string(),
            },
            MessageChanges {
                unread: None,
                starred: None,
                add_labels: Vec::new(),
                remove_labels: Vec::new(),
                trash: Some(false),
            },
        ),
    )
    .expect("untrashed");
    assert_eq!(h.transport.calls(), 1);
    assert_eq!(
        h.url(0),
        "https://gmail.googleapis.com/gmail/v1/users/me/messages/m1/untrash"
    );
}

#[test]
fn a_change_that_asks_for_nothing_costs_no_request() {
    let h = Harness::scripted(vec![]);
    block_on(
        h.client.modify_message(
            &MessageKey {
                account: AccountId::new("personal"),
                remote_id: "m1".to_string(),
            },
            MessageChanges::default(),
        ),
    )
    .expect("nothing to do");
    assert_eq!(h.transport.calls(), 0);
}

#[test]
fn a_batch_modify_is_chunked_to_the_api_limit() {
    let ids: Vec<String> = (0..1_001).map(|index| format!("m{index}")).collect();
    let h = Harness::scripted(vec![response(200, "{}"), response(200, "{}")]);
    block_on(h.client.batch_modify(&ids, &["Label_1".to_string()], &[])).expect("batched");
    assert_eq!(
        h.url(0),
        "https://gmail.googleapis.com/gmail/v1/users/me/messages/batchModify"
    );
    assert_eq!(h.transport.calls(), 2, "1000 ids, then the remaining one");
    let first = Json::parse(&h.body(0)).expect("json");
    assert_eq!(first.field("ids").map(|ids| ids.items().len()), Some(1_000));
    let second = Json::parse(&h.body(1)).expect("json");
    assert_eq!(second.field("ids").map(|ids| ids.items().len()), Some(1));
    assert_eq!(
        second
            .field("addLabelIds")
            .map(|labels| labels.items().iter().filter_map(Json::as_text).collect::<Vec<&str>>()),
        Some(vec!["Label_1"])
    );
}

#[test]
fn a_batch_modify_of_nothing_sends_nothing() {
    let h = Harness::scripted(vec![]);
    block_on(h.client.batch_modify(&[], &["Label_1".to_string()], &[])).expect("empty");
    assert_eq!(h.transport.calls(), 0);
}

#[test]
fn the_provider_declares_what_gmail_can_do() {
    let h = Harness::scripted(vec![]);
    let caps = h.client.caps();
    assert!(
        caps.send && caps.drafts && caps.labels && caps.history && caps.remote_search,
        "every one of these is a route this crate implements"
    );
}

#[test]
fn a_profile_names_the_account_it_belongs_to() {
    let h = Harness::scripted(vec![response(
        200,
        r#"{"emailAddress":"other@x.test","historyId":"55","totalMessages":7}"#,
    )]);
    let profile = block_on(h.client.profile()).expect("profile");
    assert_eq!(profile.account, AccountId::new("personal"));
    assert_eq!(profile.email, "other@x.test");
    assert_eq!(profile.display_name, "Me");
    assert_eq!(profile.history_id.as_deref(), Some("55"));
}

fn no_response_reply(detail: &str) -> MailResult<HttpResponse> {
    Err(no_response(detail))
}

#[test]
fn a_deadline_shorter_than_the_retry_wait_stops_the_loop() {
    let mut config = config();
    config.operation_deadline = Duration::from_millis(3_000);
    let h = Harness::with_config(
        vec![
            response(500, r#"{"error":{"code":500,"message":"internal"}}"#),
            response(500, r#"{"error":{"code":500,"message":"internal"}}"#),
            response(500, r#"{"error":{"code":500,"message":"internal"}}"#),
            response(500, r#"{"error":{"code":500,"message":"internal"}}"#),
        ],
        config,
    );
    let error = block_on(h.client.profile_json()).expect_err("gives up");
    assert_eq!(
        h.clock.total_waited(),
        3_000,
        "the waits are capped by the deadline, so a retry loop cannot outlive the operation"
    );
    assert_eq!(h.transport.calls(), 2, "one try, one short retry, then the deadline");
    assert_eq!(
        error,
        MailError::Transient("operation deadline exceeded".to_string())
    );
}
