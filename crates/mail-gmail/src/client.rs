//! The typed Gmail client: routes, pagination, and the request pipeline.
//!
//! One place decides when a call is replayed, when it is refused, and how long it waits, so
//! the rules C04 states — 401 refreshes once, 429 and 5xx retry idempotent reads only, a send
//! is never replayed — have exactly one implementation to read.

use crate::json::Json;
use crate::map;
use crate::mime::{self, Rfc822};
use crate::query;
use crate::retry::{self, ErrorBody, HISTORY_EXPIRED_MESSAGE};
use crate::semaphore::Semaphore;
use crate::transport::{
    urlencode, HttpTransport, HttpRequest, Method, Scheduler, TokenBroker, DEFAULT_BASE_URL,
    USERS_ME_PATH,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use mail_core::{
    AccountId, AccountProfile, Draft, Folder, FolderKind, MailError, MailProvider, MailResult,
    Message, MessageChanges, MessageKey, OutgoingMessage, ProviderCaps, SendReceipt, SendState,
    SyncBatch, SyncChange, SyncCursor, ThreadKey,
};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// C04's bound on simultaneous requests.
pub const DEFAULT_CONCURRENCY: usize = 4;

/// A Gmail list page, sized well under the API's own limits.
pub const DEFAULT_PAGE_SIZE: u32 = 100;

/// History pages are cheap and a batch must not be applied in pieces, so they are read wide.
pub const HISTORY_PAGE_SIZE: u32 = 500;

/// Gmail accepts at most 1000 ids in one batchModify.
pub const BATCH_MODIFY_LIMIT: usize = 1000;

#[derive(Debug, Clone)]
pub struct GmailConfig {
    pub account: AccountId,
    /// The mailbox address. Used for `From`, for the `quotaUser` attribution parameter, and
    /// as the display name Gmail's profile endpoint does not return.
    pub email: String,
    pub display_name: String,
    pub base_url: String,
    pub concurrency: usize,
    /// Ceiling for a single HTTP exchange.
    pub request_timeout: Duration,
    /// Ceiling for one logical operation, retries and backoff included.
    pub operation_deadline: Duration,
    pub max_retries: usize,
    pub page_size: u32,
}

impl Default for GmailConfig {
    fn default() -> Self {
        Self {
            account: AccountId::new("gmail"),
            email: String::new(),
            display_name: String::new(),
            base_url: DEFAULT_BASE_URL.to_string(),
            concurrency: DEFAULT_CONCURRENCY,
            request_timeout: Duration::from_secs(30),
            operation_deadline: Duration::from_secs(120),
            max_retries: retry::DEFAULT_MAX_RETRIES,
            page_size: DEFAULT_PAGE_SIZE,
        }
    }
}

/// One page of a list, plus the token naming the next one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_page_token: Option<String>,
}

/// Arguments for a messages, threads, or drafts list.
#[derive(Debug, Clone, Default)]
pub struct ListRequest {
    pub label_ids: Vec<String>,
    pub q: Option<String>,
    pub max_results: Option<u32>,
    pub page_token: Option<String>,
    pub include_spam_trash: bool,
}

impl ListRequest {
    pub fn for_folder(kind: FolderKind, text: &str) -> Self {
        Self {
            label_ids: query::folder_label_ids(kind)
                .map(|label| vec![label.to_string()])
                .unwrap_or_default(),
            q: query::folder_query(kind, text),
            max_results: None,
            page_token: None,
            include_spam_trash: query::needs_spam_and_trash(kind),
        }
    }
}

/// A Gmail label as the API reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GmailLabel {
    pub id: String,
    pub name: String,
    pub kind: FolderKind,
    pub system: bool,
    pub unread: u32,
    pub total: u32,
}

/// One history record: which messages a change touched, and how.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryRecord {
    pub history_id: String,
    pub added: Vec<String>,
    pub deleted: Vec<String>,
    pub thread_ids: Vec<String>,
}

/// A complete history batch, drained across pages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryBatch {
    pub records: Vec<HistoryRecord>,
    /// The newest history id Gmail reported. It becomes the checkpoint only once the caller
    /// has applied every record in this batch.
    pub history_id: String,
}

/// A thread as a list row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadStub {
    pub id: String,
    pub history_id: Option<String>,
}

/// A draft as a list row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftStub {
    pub id: String,
    pub message_id: Option<String>,
    pub thread_id: Option<String>,
}

/// How an attempt ended. The distinction matters for a send: a transport failure and a 5xx
/// both leave delivery unknown, while a 400 or a 401 means Gmail refused the message.
pub(crate) enum Attempt {
    Done(Json),
    /// The exchange produced no status at all.
    Unreached(MailError),
    /// Gmail answered in a way that leaves it unclear whether it took the message.
    Uncertain(MailError),
    /// Gmail answered with a refusal.
    Rejected(MailError),
}

impl Attempt {
    fn into_result(self) -> MailResult<Json> {
        match self {
            Attempt::Done(value) => Ok(value),
            Attempt::Unreached(error) | Attempt::Uncertain(error) | Attempt::Rejected(error) => {
                Err(error)
            }
        }
    }
}

/// The request the pipeline is asked to carry out.
pub(crate) struct Call {
    pub method: Method,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub body: Option<String>,
    /// Set only for `/history`, where a 404 means the checkpoint is gone rather than that one
    /// message is missing.
    pub history: bool,
}

impl Call {
    fn request(method: Method, path: impl Into<String>) -> Self {
        Self {
            method,
            path: path.into(),
            query: Vec::new(),
            body: None,
            history: false,
        }
    }

    fn get(path: impl Into<String>) -> Self {
        Self::request(Method::Get, path)
    }

    fn post(path: impl Into<String>, body: String) -> Self {
        let mut call = Self::request(Method::Post, path);
        call.body = Some(body);
        call
    }

    fn put(path: impl Into<String>, body: String) -> Self {
        let mut call = Self::request(Method::Put, path);
        call.body = Some(body);
        call
    }

    fn with(mut self, name: &str, value: impl Into<String>) -> Self {
        self.query.push((name.to_string(), value.into()));
        self
    }

    fn for_history(mut self) -> Self {
        self.history = true;
        self
    }
}

/// Shared, `Arc`-shippable state: the four dependencies, the concurrency gate, and the
/// configuration the pipeline reads.
pub(crate) struct Core {
    config: GmailConfig,
    transport: Arc<dyn HttpTransport>,
    tokens: Arc<dyn TokenBroker>,
    clock: Arc<dyn Scheduler>,
    gate: Semaphore,
    jitter: Mutex<u64>,
}

impl Core {
    fn now(&self) -> i64 {
        self.clock.now_millis()
    }

    fn quota_user(&self) -> &str {
        self.config.email.trim()
    }

    fn url(&self, call: &Call) -> String {
        let mut url = format!(
            "{}{}{}",
            self.config.base_url.trim_end_matches('/'),
            USERS_ME_PATH,
            call.path
        );
        if !call.query.is_empty() {
            let pairs: Vec<String> = call
                .query
                .iter()
                .map(|(name, value)| format!("{}={}", urlencode(name), urlencode(value)))
                .collect();
            url.push('?');
            url.push_str(&pairs.join("&"));
        }
        url
    }

    fn jitter_percent(&self) -> u64 {
        let mut state = self
            .jitter
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A plain LCG: jitter exists to spread retries across clients, not to resist an
        // attacker, and it keeps this crate free of an RNG dependency.
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (*state >> 32) % (retry::JITTER_PERCENT + 1)
    }

    /// Runs one logical operation: take a slot, attach a token, apply the retry and refresh
    /// policy. The slot is released before any sleep, so a rate-limited call does not hold a
    /// permit while it waits.
    async fn attempt(&self, call: &Call) -> Attempt {
        let idempotent = call.method.is_idempotent_read();
        let deadline = self
            .now()
            .saturating_add(i64::try_from(self.config.operation_deadline.as_millis())
                .unwrap_or(i64::MAX));
        let mut refreshed = false;
        let mut retries = 0usize;

        loop {
            let remaining = deadline - self.now();
            if remaining <= 0 {
                return Attempt::Uncertain(MailError::Transient(
                    "operation deadline exceeded".to_string(),
                ));
            }

            let response = {
                let _permit = self.gate.acquire().await;
                let token = match self.tokens.access_token().await {
                    Ok(token) => token,
                    Err(error) => return Attempt::Rejected(error),
                };
                let mut headers = vec![
                    ("Accept".to_string(), "application/json".to_string()),
                    ("Authorization".to_string(), format!("Bearer {token}")),
                ];
                if call.body.is_some() {
                    headers.push((
                        "Content-Type".to_string(),
                        "application/json".to_string(),
                    ));
                }
                let request = HttpRequest {
                    method: call.method,
                    url: self.url(call),
                    headers,
                    body: call.body.clone(),
                    timeout: self
                        .config
                        .request_timeout
                        .min(Duration::from_millis(remaining as u64)),
                };
                self.transport.send(&request).await
            };

            let response = match response {
                Ok(response) => response,
                Err(error) => {
                    // Only a read may be replayed: a write that died mid-flight may have
                    // landed, and this crate does not guess.
                    if !idempotent || retries >= self.config.max_retries {
                        return Attempt::Unreached(error);
                    }
                    retries += 1;
                    let backoff = retry::backoff_millis(
                        retry::BASE_TRANSIENT_MS,
                        retry::CAP_TRANSIENT_MS,
                        retries - 1,
                        self.jitter_percent(),
                    );
                    if let Err(slept) = self.wait(backoff, deadline).await {
                        return Attempt::Unreached(slept);
                    }
                    continue;
                }
            };

            if (200..300).contains(&response.status) {
                return match parse_body(&response.body) {
                    Ok(value) => Attempt::Done(value),
                    Err(error) => Attempt::Rejected(error),
                };
            }

            if response.status == 401 {
                if refreshed {
                    return Attempt::Rejected(MailError::Unauthenticated);
                }
                refreshed = true;
                if let Err(error) = self.tokens.refresh().await {
                    // An expired refresh token is the dead-credential case, not a retry case.
                    return Attempt::Rejected(error);
                }
                if !idempotent {
                    return Attempt::Rejected(MailError::Unauthenticated);
                }
                continue;
            }

            let error = retry::read_error(&response.body);
            let retry_after = response
                .header("Retry-After")
                .and_then(|value| retry::retry_after_millis(value, self.now()))
                .map(Duration::from_millis);

            if idempotent
                && retries < self.config.max_retries
                && retry::may_retry(true, response.status, &error.reasons)
            {
                retries += 1;
                let (base, cap) = if retry::is_rate_limited(response.status, &error.reasons) {
                    (retry::BASE_RATE_LIMITED_MS, retry::CAP_RATE_LIMITED_MS)
                } else {
                    (retry::BASE_TRANSIENT_MS, retry::CAP_TRANSIENT_MS)
                };
                let delay = retry::next_delay(
                    retry_after,
                    retry::backoff_millis(base, cap, retries - 1, self.jitter_percent()),
                );
                if let Err(slept) = self.wait(delay, deadline).await {
                    return Attempt::Unreached(slept);
                }
                continue;
            }

            let classified = self.classify(response.status, &error, retry_after, call.history);
            return if is_uncertain(response.status) {
                Attempt::Uncertain(classified)
            } else {
                Attempt::Rejected(classified)
            };
        }
    }

    /// Waits the policy asked for, capped by what the operation deadline still allows. A
    /// scheduler that refuses — a cancellation — is the caller's error, not a retry.
    async fn wait(&self, millis: u64, deadline: i64) -> MailResult<()> {
        let remaining = (deadline - self.now()).max(0) as u64;
        self.clock
            .sleep(Duration::from_millis(millis.min(remaining)))
            .await
    }

    fn classify(
        &self,
        status: u16,
        error: &ErrorBody,
        retry_after: Option<Duration>,
        history: bool,
    ) -> MailError {
        if history && status == 404 {
            return history_expired();
        }
        retry::classify(status, error, retry_after)
    }

    async fn json(&self, call: &Call) -> MailResult<Json> {
        self.attempt(call).await.into_result()
    }

    fn date(&self) -> String {
        DateTime::<Utc>::from_timestamp_millis(self.now())
            .unwrap_or_else(Utc::now)
            .to_rfc2822()
    }

    fn raw_for(&self, outgoing: &OutgoingMessage) -> String {
        let date = self.date();
        mime::raw_upload(&Rfc822 {
            draft: &outgoing.draft,
            message_id: &outgoing.rfc_message_id,
            from: self.config.email.as_str(),
            sender_name: self.config.display_name.as_str(),
            date: &date,
        })
    }
}

/// The Gmail provider.
pub struct GmailClient {
    core: Arc<Core>,
}

impl GmailClient {
    pub fn new(
        config: GmailConfig,
        transport: Arc<dyn HttpTransport>,
        tokens: Arc<dyn TokenBroker>,
        clock: Arc<dyn Scheduler>,
    ) -> Self {
        let concurrency = config.concurrency;
        Self {
            core: Arc::new(Core {
                jitter: Mutex::new(clock.now_millis().max(0) as u64),
                gate: Semaphore::new(concurrency),
                config,
                transport,
                tokens,
                clock,
            }),
        }
    }

    pub fn config(&self) -> &GmailConfig {
        &self.core.config
    }

    pub fn caps(&self) -> ProviderCaps {
        ProviderCaps {
            send: true,
            drafts: true,
            labels: true,
            history: true,
            remote_search: true,
        }
    }

    async fn json(&self, call: &Call) -> MailResult<Json> {
        self.core.json(call).await
    }

    // ---- profile -------------------------------------------------------------

    /// `GET /profile`. Also the only endpoint that reports the current history id.
    pub async fn profile_json(&self) -> MailResult<Json> {
        self.json(&Call::get("/profile")).await
    }

    /// The checkpoint to record before a first listing, so history is never replayed twice.
    pub async fn history_checkpoint(&self) -> MailResult<SyncCursor> {
        let profile = self.profile_json().await?;
        let history_id = profile
            .text_field("historyId")
            .filter(|value| is_history_id(value))
            .ok_or_else(|| {
                MailError::Other("gmail profile is missing a usable historyId".to_string())
            })?
            .to_string();
        Ok(SyncCursor { history_id })
    }

    pub async fn account_profile(&self) -> MailResult<AccountProfile> {
        let profile = self.profile_json().await?;
        let email = profile
            .string("emailAddress")
            .filter(|value| !value.is_empty())
            .unwrap_or(self.config().email.as_str())
            .to_string();
        let history_id = profile
            .text_field("historyId")
            .filter(|value| is_history_id(value))
            .map(str::to_string);
        Ok(AccountProfile {
            account: self.core.config.account.clone(),
            email,
            display_name: self.core.config.display_name.clone(),
            history_id,
        })
    }

    // ---- labels and folders --------------------------------------------------

    /// `GET /labels`.
    pub async fn labels(&self) -> MailResult<Vec<GmailLabel>> {
        let body = self.json(&Call::get("/labels")).await?;
        Ok(body
            .array_of("labels")
            .iter()
            .filter_map(read_label)
            .collect())
    }

    /// `GET /labels/{id}`.
    pub async fn label(&self, id: &str) -> MailResult<GmailLabel> {
        let body = self
            .json(&Call::get(format!("/labels/{}", urlencode(id))))
            .await?;
        read_label(&body).ok_or(MailError::NotFound)
    }

    /// One row per folder the mailbox has, plus the user's labels.
    ///
    /// `UNREAD` is deliberately absent: it maps onto the inbox kind for placing a message, and
    /// listing it as a folder would produce a second inbox. System labels that are flags or
    /// categories (IMPORTANT, CATEGORY_*) are absent for the same reason.
    pub async fn folders(&self) -> MailResult<Vec<Folder>> {
        let account = self.core.config.account.clone();
        Ok(self
            .labels()
            .await?
            .into_iter()
            .filter(|label| label.kind != FolderKind::Label || !label.system)
            .filter(|label| label.id != "UNREAD")
            .map(|label| Folder {
                account: account.clone(),
                remote_id: label.id,
                name: label.name,
                kind: label.kind,
                unread: label.unread,
            })
            .collect())
    }

    // ---- messages ------------------------------------------------------------

    /// `GET /messages`, one page.
    pub async fn message_page(&self, request: &ListRequest) -> MailResult<Page<String>> {
        let body = self.list_call("/messages", request).await?;
        Ok(Page {
            items: ids_of(&body, "messages"),
            next_page_token: page_token(&body),
        })
    }

    /// `GET /threads`, one page.
    pub async fn thread_page(&self, request: &ListRequest) -> MailResult<Page<ThreadStub>> {
        let body = self.list_call("/threads", request).await?;
        Ok(Page {
            items: body
                .array_of("threads")
                .iter()
                .filter_map(|thread| {
                    Some(ThreadStub {
                        id: thread.text_field("id")?.to_string(),
                        history_id: thread.text_field("historyId").map(str::to_string),
                    })
                })
                .collect(),
            next_page_token: page_token(&body),
        })
    }

    /// `GET /drafts`, one page.
    pub async fn draft_page(&self, request: &ListRequest) -> MailResult<Page<DraftStub>> {
        let body = self.list_call("/drafts", request).await?;
        Ok(Page {
            items: body
                .array_of("drafts")
                .iter()
                .filter_map(|draft| {
                    let message = draft.field("message");
                    Some(DraftStub {
                        id: draft.text_field("id")?.to_string(),
                        message_id: message
                            .and_then(|message| message.text_field("id"))
                            .map(str::to_string),
                        thread_id: message
                            .and_then(|message| message.text_field("threadId"))
                            .map(str::to_string),
                    })
                })
                .collect(),
            next_page_token: page_token(&body),
        })
    }

    /// Follows `nextPageToken` until it is absent, keeping Gmail's order.
    ///
    /// A failure on any page is this call's failure. A truncated id list is never handed back
    /// as if it were the whole answer.
    pub async fn all_message_ids(&self, mut request: ListRequest) -> MailResult<Vec<String>> {
        let mut ids: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        loop {
            let page = self.message_page(&request).await?;
            for id in page.items {
                if seen.insert(id.clone()) {
                    ids.push(id);
                }
            }
            match page.next_page_token {
                None => return Ok(ids),
                Some(token) => request.page_token = Some(token),
            }
        }
    }

    /// Follows `nextPageToken` across threads until it is absent.
    pub async fn all_thread_ids(&self, mut request: ListRequest) -> MailResult<Vec<ThreadStub>> {
        let mut found: Vec<ThreadStub> = Vec::new();
        loop {
            let page = self.thread_page(&request).await?;
            found.extend(page.items);
            match page.next_page_token {
                None => return Ok(found),
                Some(token) => request.page_token = Some(token),
            }
        }
    }

    async fn list_call(&self, path: &str, request: &ListRequest) -> MailResult<Json> {
        let mut call = Call::get(path.to_string());
        if request.include_spam_trash {
            call = call.with("includeSpamTrash", "true");
        }
        for label in &request.label_ids {
            call = call.with("labelIds", label);
        }
        if let Some(q) = request.q.as_deref().filter(|value| !value.is_empty()) {
            call = call.with("q", q);
        }
        call = call.with(
            "maxResults",
            request
                .max_results
                .unwrap_or(self.core.config.page_size)
                .to_string(),
        );
        if let Some(token) = request.page_token.as_deref() {
            call = call.with("pageToken", token);
        }
        if !self.core.quota_user().is_empty() {
            call = call.with("quotaUser", self.core.quota_user());
        }
        self.json(&call).await
    }

    /// `GET /messages/{id}?format=full`. Gmail ids are strings and stay strings.
    pub async fn message_json(&self, id: &str) -> MailResult<Json> {
        self.json(&message_call(&self.core, id)).await
    }

    /// The whole message, with unsanitized HTML kept for C05 to reduce.
    pub async fn fetch(&self, key: &MessageKey) -> MailResult<map::RawMessage> {
        let body = self.message_json(&key.remote_id).await?;
        map::full_message(&self.core.config.account, &body)
    }

    /// `GET /messages/{id}/attachments/{id}` — base64url in, bytes out.
    pub async fn attachment(&self, message_id: &str, attachment_id: &str) -> MailResult<Vec<u8>> {
        let call = Call::get(format!(
            "/messages/{}/attachments/{}",
            urlencode(message_id),
            urlencode(attachment_id)
        ))
        .with("size", "full");
        let body = self.json(&call).await?;
        let data = body.string("data").unwrap_or_default();
        crate::codec::decode_base64url(data)
            .map_err(|error| MailError::Other(format!("attachment is not base64url: {error}")))
    }

    // ---- threads -------------------------------------------------------------

    /// `GET /threads/{id}?format=full`.
    pub async fn thread_json(&self, id: &str) -> MailResult<Json> {
        let mut call = Call::get(format!("/threads/{}", urlencode(id))).with("format", "full");
        if !self.core.quota_user().is_empty() {
            call = call.with("quotaUser", self.core.quota_user());
        }
        self.json(&call).await
    }

    /// Every message of a conversation, in Gmail's order.
    pub async fn fetch_thread(&self, key: &ThreadKey) -> MailResult<Vec<Message>> {
        let thread = self.thread_json(&key.remote_id).await?;
        let account = self.core.config.account.clone();
        let mut messages: Vec<Message> = Vec::new();
        for message in map::thread_messages(&thread) {
            messages.push(map::full_message(&account, message)?.message);
        }
        Ok(messages)
    }

    // ---- history -------------------------------------------------------------

    /// `GET /history`, drained across every page.
    ///
    /// The returned checkpoint sits at the last page Gmail served, and any page that fails
    /// makes the whole call fail: handing back a prefix would let the caller record a
    /// checkpoint it had not applied.
    pub async fn history(&self, start_history_id: &str) -> MailResult<HistoryBatch> {
        if !is_history_id(start_history_id) {
            // History ids are strings of digits. A value that is not digits is a caller bug,
            // and sending it would cost a request to learn the same thing.
            return Err(MailError::Permanent(format!(
                "history id must be digits, got {start_history_id:?}"
            )));
        }
        let mut records: Vec<HistoryRecord> = Vec::new();
        let mut latest = start_history_id.to_string();
        let mut token: Option<String> = None;
        loop {
            let mut call = Call::get("/history")
                .with("startHistoryId", start_history_id)
                .with("maxResults", HISTORY_PAGE_SIZE.to_string())
                .with("historyType", "messageAdded")
                .with("historyType", "messageDeleted")
                .with("historyType", "labelAdded")
                .with("historyType", "labelRemoved")
                .for_history();
            if let Some(value) = token.as_deref() {
                call = call.with("pageToken", value);
            }
            let body = self.json(&call).await?;
            for record in body.array_of("history") {
                records.push(read_history_record(record));
            }
            if let Some(history_id) = body
                .text_field("historyId")
                .filter(|value| is_history_id(value))
            {
                latest = history_id.to_string();
            }
            match page_token(&body) {
                None => return Ok(HistoryBatch { records, history_id: latest }),
                Some(next) => token = Some(next),
            }
        }
    }

    // ---- label changes -------------------------------------------------------

    /// `POST /messages/{id}/modify`.
    pub async fn modify(
        &self,
        id: &str,
        add_label_ids: &[String],
        remove_label_ids: &[String],
    ) -> MailResult<()> {
        if add_label_ids.is_empty() && remove_label_ids.is_empty() {
            return Ok(());
        }
        self.json(&Call::post(
            format!("/messages/{}/modify", urlencode(id)),
            modify_body(add_label_ids, remove_label_ids),
        ))
        .await?;
        Ok(())
    }

    /// `POST /messages/batchModify`, chunked to Gmail's own limit.
    pub async fn batch_modify(
        &self,
        ids: &[String],
        add_label_ids: &[String],
        remove_label_ids: &[String],
    ) -> MailResult<()> {
        if ids.is_empty() || (add_label_ids.is_empty() && remove_label_ids.is_empty()) {
            return Ok(());
        }
        for chunk in ids.chunks(BATCH_MODIFY_LIMIT) {
            self.json(&Call::post(
                "/messages/batchModify".to_string(),
                batch_modify_body(chunk, add_label_ids, remove_label_ids),
            ))
            .await?;
        }
        Ok(())
    }

    /// `POST /messages/{id}/trash`.
    pub async fn trash(&self, id: &str) -> MailResult<()> {
        self.json(&Call::post(
            format!("/messages/{}/trash", urlencode(id)),
            String::new(),
        ))
        .await?;
        Ok(())
    }

    /// `POST /messages/{id}/untrash`.
    pub async fn untrash(&self, id: &str) -> MailResult<()> {
        self.json(&Call::post(
            format!("/messages/{}/untrash", urlencode(id)),
            String::new(),
        ))
        .await?;
        Ok(())
    }

    // ---- drafts --------------------------------------------------------------

    /// `POST /drafts`.
    pub async fn create_draft(&self, raw: &str, thread_id: Option<&str>) -> MailResult<Json> {
        self.json(&Call::post(
            "/drafts".to_string(),
            draft_body(raw, thread_id),
        ))
        .await
    }

    /// `PUT /drafts/{id}`.
    pub async fn update_draft(
        &self,
        id: &str,
        raw: &str,
        thread_id: Option<&str>,
    ) -> MailResult<Json> {
        self.json(&Call::put(
            format!("/drafts/{}", urlencode(id)),
            draft_body(raw, thread_id),
        ))
        .await
    }

    /// `DELETE /drafts/{id}`.
    pub async fn delete_draft(&self, id: &str) -> MailResult<()> {
        self.json(&Call::request(
            Method::Delete,
            format!("/drafts/{}", urlencode(id)),
        ))
        .await?;
        Ok(())
    }

    /// `POST /drafts/send`. A draft already exists remotely, so this files the reply in its
    /// conversation rather than posting a second message.
    async fn send_draft(&self, outgoing: &OutgoingMessage) -> Attempt {
        let raw = self.core.raw_for(outgoing);
        let id = outgoing
            .draft
            .remote_id
            .as_deref()
            .unwrap_or_default()
            .to_string();
        let body = format!(
            "{{\"id\":{},\"message\":{{{}}}}}",
            json_string(&id),
            message_fields(&raw, thread_id_of(outgoing))
        );
        self.core
            .attempt(&Call::post("/drafts/send".to_string(), body))
            .await
    }

    // ---- send ----------------------------------------------------------------

    /// `POST /messages/send`. Never replayed: once Gmail has the bytes, a retry risks a second
    /// copy of the same mail.
    async fn send_raw(&self, outgoing: &OutgoingMessage) -> Attempt {
        let raw = self.core.raw_for(outgoing);
        let body = format!(
            "{{{}}}",
            message_fields(&raw, thread_id_of(outgoing))
        );
        self.core
            .attempt(&Call::post("/messages/send".to_string(), body))
            .await
    }

    /// Maps an attempt onto what the outbox needs. A send whose delivery is unknown is a
    /// receipt, not an error, precisely so C10 cannot read it as permission to try again.
    fn send_receipt(&self, attempt: Attempt, rfc_message_id: String) -> MailResult<SendReceipt> {
        match attempt {
            Attempt::Done(body) => Ok(SendReceipt {
                state: SendState::Sent,
                remote_id: body.text_field("id").map(str::to_string),
                rfc_message_id,
            }),
            Attempt::Unreached(_) | Attempt::Uncertain(_) => Ok(SendReceipt {
                // The Message-ID this send used is returned so a later pass can look for the
                // mail in Sent.
                state: SendState::DeliveryUnknown,
                remote_id: None,
                rfc_message_id,
            }),
            Attempt::Rejected(error) => Err(error),
        }
    }
}

fn message_call(core: &Core, id: &str) -> Call {
    let mut call = Call::get(format!("/messages/{}", urlencode(id))).with("format", "full");
    if !core.quota_user().is_empty() {
        call = call.with("quotaUser", core.quota_user());
    }
    call
}

/// Resolves message ids concurrently, bounded by the same gate every other request uses.
async fn fetch_many(core: Arc<Core>, ids: Vec<String>) -> Vec<MailResult<Message>> {
    let tasks = ids
        .into_iter()
        .map(|id| {
            let core = Arc::clone(&core);
            async move {
                let account = core.config.account.clone();
                core.json(&message_call(&core, &id))
                    .await
                    .and_then(|body| map::full_message(&account, &body))
                    .map(|raw| raw.message)
            }
        })
        .collect();
    crate::join::join_all(tasks).await
}

fn thread_id_of(outgoing: &OutgoingMessage) -> Option<&str> {
    outgoing
        .draft
        .thread
        .as_ref()
        .map(|thread| thread.remote_id.as_str())
}

fn is_uncertain(status: u16) -> bool {
    status == 408 || (500..600).contains(&status)
}

/// Gmail ids and history ids are strings of digits, never numbers.
fn is_history_id(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn ids_of(body: &Json, collection: &str) -> Vec<String> {
    body.array_of(collection)
        .iter()
        .filter_map(|entry| entry.text_field("id").map(str::to_string))
        .collect()
}

fn page_token(body: &Json) -> Option<String> {
    body.string("nextPageToken")
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn parse_body(text: &str) -> MailResult<Json> {
    if text.trim().is_empty() {
        return Ok(Json::Object(Vec::new()));
    }
    Json::parse(text)
        .map_err(|error| MailError::Other(format!("gmail response was not json: {error}")))
}

fn read_label(label: &Json) -> Option<GmailLabel> {
    let id = label.text_field("id")?.to_string();
    let name = label.string("name").unwrap_or(id.as_str()).to_string();
    let system = label.string("type") == Some("system") || map::is_system_label(&id);
    let unread = label
        .field("messagesUnread")
        .and_then(Json::as_u32)
        .or_else(|| label.field("threadsUnread").and_then(Json::as_u32))
        .unwrap_or(0);
    let total = label
        .field("messagesTotal")
        .and_then(Json::as_u32)
        .or_else(|| label.field("threadsTotal").and_then(Json::as_u32))
        .unwrap_or(0);
    Some(GmailLabel {
        kind: map::folder_kind_for_label(&id).unwrap_or(FolderKind::Label),
        id,
        name,
        system,
        unread,
        total,
    })
}

fn read_history_record(record: &Json) -> HistoryRecord {
    let ids = |key: &str| -> Vec<String> {
        record
            .array_of(key)
            .iter()
            .filter_map(|entry| {
                entry
                    .text_field("id")
                    .or_else(|| entry.as_text())
                    .map(str::to_string)
            })
            .collect()
    };
    HistoryRecord {
        history_id: record.text_field("id").unwrap_or_default().to_string(),
        added: ids("messages"),
        deleted: ids("messagesDeleted"),
        thread_ids: ids("threadIds"),
    }
}

/// The frozen C01 spelling of the string C06 matches on. See `CONTRACT-GAP.md`.
pub(crate) fn history_expired() -> MailError {
    MailError::HistoryExpired
}

/// True for either spelling of an expired checkpoint, so a caller reconciles on both.
pub fn is_history_expired(error: &MailError) -> bool {
    match error {
        MailError::HistoryExpired => true,
        MailError::Permanent(text) => text == HISTORY_EXPIRED_MESSAGE,
        _ => false,
    }
}

fn modify_body(add: &[String], remove: &[String]) -> String {
    format!(
        "{{\"addLabelIds\":{},\"removeLabelIds\":{}}}",
        json_array(add),
        json_array(remove)
    )
}

fn batch_modify_body(ids: &[String], add: &[String], remove: &[String]) -> String {
    format!(
        "{{\"ids\":{},\"addLabelIds\":{},\"removeLabelIds\":{}}}",
        json_array(ids),
        json_array(add),
        json_array(remove)
    )
}

fn draft_body(raw: &str, thread_id: Option<&str>) -> String {
    format!("{{\"message\":{{{}}}}}", message_fields(raw, thread_id))
}

fn message_fields(raw: &str, thread_id: Option<&str>) -> String {
    let mut fields = format!("\"raw\":{}", json_string(raw));
    if let Some(thread_id) = thread_id {
        // The Gmail thread id is passed through, never invented: an absent value starts a new
        // conversation.
        fields.push_str(&format!(
            ",\"threadId\":{}",
            json_string(thread_id)
        ));
    }
    fields
}

fn json_array(values: &[String]) -> String {
    let joined = values
        .iter()
        .map(|value| json_string(value))
        .collect::<Vec<String>>()
        .join(",");
    format!("[{joined}]")
}

/// The only place a domain string reaches a request body, so escaping happens once.
pub(crate) fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", control as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

#[async_trait]
impl MailProvider for GmailClient {
    fn caps(&self) -> ProviderCaps {
        GmailClient::caps(self)
    }

    async fn profile(&self) -> MailResult<AccountProfile> {
        self.account_profile().await
    }

    async fn list_folders(&self) -> MailResult<Vec<Folder>> {
        self.folders().await
    }

    /// Reads every history page, then resolves the messages those pages added.
    ///
    /// A message that 404s while being resolved left the mailbox during the batch, so it
    /// becomes a deletion rather than a failed sync. Any other failure aborts the call, which
    /// keeps the caller from advancing a checkpoint over work it did not do.
    async fn sync(&self, cursor: Option<SyncCursor>) -> MailResult<SyncBatch> {
        let cursor = match cursor {
            Some(cursor) => cursor,
            // Without a checkpoint there is no history to walk. The caller establishes the
            // baseline with a listing, so this hands back the history id to start from.
            None => {
                let checkpoint = self.history_checkpoint().await?;
                return Ok(SyncBatch {
                    changes: Vec::new(),
                    next_cursor: Some(checkpoint),
                    more: false,
                });
            }
        };

        let batch = self.history(&cursor.history_id).await?;
        let mut added: Vec<String> = Vec::new();
        let mut seen_added: HashSet<String> = HashSet::new();
        let mut deleted: Vec<String> = Vec::new();
        let mut seen_deleted: HashSet<String> = HashSet::new();
        for record in &batch.records {
            for id in &record.added {
                if seen_added.insert(id.clone()) {
                    added.push(id.clone());
                }
            }
            for id in &record.deleted {
                if seen_deleted.insert(id.clone()) {
                    deleted.push(id.clone());
                }
            }
        }

        let resolved = fetch_many(Arc::clone(&self.core), added.clone()).await;

        let mut changes: Vec<SyncChange> = Vec::new();
        let mut failure: Option<MailError> = None;
        for (index, outcome) in resolved.into_iter().enumerate() {
            match outcome {
                // A deletion later in the batch wins: history reported both, and the last
                // word Gmail gave is that the message is gone.
                Ok(message) if !seen_deleted.contains(&message.key.remote_id) => {
                    changes.push(SyncChange::Upsert(message))
                }
                Ok(_) => {}
                Err(MailError::NotFound) => {
                    let id = &added[index];
                    if seen_deleted.insert(id.clone()) {
                        deleted.push(id.clone());
                    }
                }
                Err(error) => {
                    if failure.is_none() {
                        failure = Some(error);
                    }
                }
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }

        for id in deleted {
            changes.push(SyncChange::Deleted {
                key: MessageKey {
                    account: self.core.config.account.clone(),
                    remote_id: id,
                },
            });
        }

        Ok(SyncBatch {
            changes,
            next_cursor: Some(SyncCursor {
                history_id: batch.history_id,
            }),
            more: false,
        })
    }

    async fn fetch_message(&self, id: &MessageKey) -> MailResult<Message> {
        Ok(self.fetch(id).await?.message)
    }

    /// Label changes first, then the trash transition: trashing a message that was also being
    /// starred must not lose the star operation.
    async fn modify_message(&self, id: &MessageKey, changes: MessageChanges) -> MailResult<()> {
        let mut add: Vec<String> = Vec::new();
        let mut remove: Vec<String> = Vec::new();
        match changes.unread {
            Some(true) => add.push("UNREAD".to_string()),
            Some(false) => remove.push("UNREAD".to_string()),
            None => {}
        }
        match changes.starred {
            Some(true) => add.push("STARRED".to_string()),
            Some(false) => remove.push("STARRED".to_string()),
            None => {}
        }
        add.extend(changes.add_labels.iter().cloned());
        remove.extend(changes.remove_labels.iter().cloned());
        if add.is_empty() && remove.is_empty() && changes.trash.is_none() {
            // Nothing was asked for, so nothing is sent. A modify with empty arrays is a
            // request that changes nothing and costs a slot.
            return Ok(());
        }

        self.modify(&id.remote_id, &add, &remove).await?;

        match changes.trash {
            Some(true) => self.trash(&id.remote_id).await,
            Some(false) => self.untrash(&id.remote_id).await,
            None => Ok(()),
        }
    }

    async fn save_draft(&self, draft: Draft) -> MailResult<Draft> {
        let outgoing = OutgoingMessage {
            draft: draft.clone(),
            rfc_message_id: String::new(),
        };
        let raw = self.core.raw_for(&outgoing);
        let thread_id = thread_id_of(&outgoing);
        let known = draft
            .remote_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let body = match known.as_deref() {
            Some(id) => self.update_draft(id, &raw, thread_id).await?,
            None => self.create_draft(&raw, thread_id).await?,
        };
        let remote_id = body
            .text_field("id")
            .or_else(|| {
                body.field("message")
                    .and_then(|message| message.text_field("id"))
            })
            .map(str::to_string)
            .or(known);
        Ok(Draft {
            remote_id,
            ..draft
        })
    }

    /// One attempt, and one only.
    ///
    /// A transport failure is reported as `delivery_unknown` rather than as an error even though
    /// the request may never have left the process. That is deliberate: only the transport knows
    /// whether the bytes were written, this crate cannot ask, and guessing wrong duplicates a
    /// real mail. The outbox (C10) reconciles the uncertain case by looking for the returned
    /// `rfc_message_id` in Sent.
    async fn send_message(&self, message: OutgoingMessage) -> MailResult<SendReceipt> {
        let rfc_message_id = message.rfc_message_id.clone();
        let known_draft = message
            .draft
            .remote_id
            .as_deref()
            .is_some_and(|id| !id.is_empty());
        let attempt = if known_draft {
            self.send_draft(&message).await
        } else {
            self.send_raw(&message).await
        };
        self.send_receipt(attempt, rfc_message_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gmail_ids_are_strings_and_history_ids_are_digits_only() {
        assert!(is_history_id("18446744073709551615"));
        assert!(!is_history_id(""));
        assert!(!is_history_id("18446744073709551615.0"));
        assert!(!is_history_id("1e5"));
        assert!(!is_history_id("-1"));
    }

    #[test]
    fn a_body_value_cannot_close_its_own_json_field() {
        assert_eq!(
            json_string("a\"},\"admin\":true,{\"b"),
            "\"a\\\"},\\\"admin\\\":true,{\\\"b\""
        );
        assert_eq!(json_string("line\nbreak\ttab\u{1}"), "\"line\\nbreak\\ttab\\u0001\"");
    }

    #[test]
    fn only_a_5xx_and_408_leave_send_delivery_undetermined() {
        for status in [408u16, 500, 502, 503] {
            assert!(is_uncertain(status), "{status} may have been taken");
        }
        for status in [200u16, 400, 401, 403, 404, 429] {
            assert!(!is_uncertain(status), "{status} is a definite answer");
        }
    }
}
