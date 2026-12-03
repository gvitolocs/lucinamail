//! Contract C04 — the Gmail provider.
//!
//! A typed client for `https://gmail.googleapis.com/gmail/v1/users/me/` that implements
//! [`mail_core::MailProvider`]. Nothing in this crate opens a socket: the transport, the token
//! broker, and the clock are traits the host supplies, so every rule below is asserted against
//! a recorded request rather than against a live mailbox. That is also what lets the tests run
//! with no network, no runtime, and no keyring.
//!
//! What the crate guarantees
//!
//! - Pagination follows `nextPageToken` until it is absent. A page that fails fails the whole
//!   listing; a silent prefix is never returned.
//! - History sync returns the complete batch or an error, and the checkpoint it reports sits at
//!   the last page Gmail served. [`GmailClient::sync`] resolves the messages it names before
//!   handing anything back.
//! - Gmail ids and history ids stay strings. A 19-digit id is never routed through a number.
//! - Bodies and attachment data are base64url, read without assuming padding.
//! - HTTP 401 refreshes the token once and replays a read. A send is not replayed.
//! - HTTP 429, quota-shaped 403s, 408 and 5xx retry idempotent GETs only, with exponential
//!   backoff, jitter, and the server's `Retry-After` when it is the longer wait.
//! - A send that cannot be shown to have failed is reported as
//!   [`SendState::DeliveryUnknown`](mail_core::SendState::DeliveryUnknown) rather than as an
//!   error, so the outbox cannot mistake it for permission to try again.
//! - Concurrency is bounded, default 4, and every request carries a timeout.
//! - The system labels INBOX, STARRED, UNREAD, SENT, TRASH, DRAFT, SPAM map onto domain folder
//!   kinds; other labels remain labels.
//!
//! Two things this version is not
//!
//! - **Polling, not push.** Pub/Sub push is out of scope (C00). Fresh mail arrives because
//!   [`GmailClient::sync`] was called; nothing here is a push channel and it should not be
//!   described as one.
//! - **Not a sanitizer.** [`RawMessage::raw_html`] carries the HTML part as Gmail delivered
//!   it. It is untrusted data and must never be mounted directly; reducing it is C05's job, which
//!   is why [`mail_core::MessageBody::sanitized_html`] is left `None` here.
//!
//! Wiring, for the lead
//!
//! The host constructs the client with an `Arc<dyn HttpTransport>` that speaks real HTTPS, the
//! C03 token broker as `Arc<dyn TokenBroker>`, and a wall clock plus timer as
//! `Arc<dyn Scheduler>`. The OAuth scope is C00's single string
//! `https://www.googleapis.com/auth/gmail.modify`; access tokens stay in memory and refresh
//! tokens stay in the OS keyring, both owned by C03. Setting `config.email` is worth doing: it
//! fills the `quotaUser` attribution parameter and the `From` header.
//!
//! Real Gmail is opt-in and is not needed for any test in this crate. The manual setup — create
//! the project, enable the Gmail API, configure the consent screen as External with the test
//! user, create a Desktop app client, import the JSON through the C03 importer — belongs to the
//! lead. Note that a Google Cloud OAuth client in *testing* mode issues refresh tokens that
//! expire after seven days, so a long-running manual session needs a re-consent.
//!
//! One contract contradiction is resolved here rather than silently: `docs/CONTRACTS.md` asks for
//! a history 404 as `MailError::Permanent` *with* the display string `history checkpoint
//! expired`, and `mail-core` (frozen, C01) renders `Permanent` as `permanent: {0}`. Both cannot
//! hold. This crate returns [`MailError::HistoryExpired`], whose display string is exactly the
//! one C06 matches on, and [`is_history_expired`] accepts either spelling. See
//! `CONTRACT-GAP.md`.

//! One contract contradiction is resolved here rather than silently: `docs/CONTRACTS.md` asks for
//! a history 404 as `MailError::Permanent` *with* the display string `history checkpoint
//! expired`, and `mail-core` (frozen, C01) renders `Permanent` as `permanent: {0}`. Both cannot
//! hold. This crate returns [`MailError::HistoryExpired`], whose display string is exactly the
//! one C06 matches on, and [`is_history_expired`] accepts either spelling. See
//! `CONTRACT-GAP.md`.

pub mod codec;
pub mod json;
pub mod map;
pub mod mime;
pub mod query;
pub mod transport;

mod client;
mod join;
mod retry;
mod semaphore;

#[cfg(test)]
mod testkit;

#[cfg(test)]
mod provider_tests;

pub use client::{
    is_history_expired, DraftStub, GmailClient, GmailConfig, GmailLabel, HistoryBatch,
    HistoryRecord, ListRequest, Page, ThreadStub, BATCH_MODIFY_LIMIT, DEFAULT_CONCURRENCY,
    DEFAULT_PAGE_SIZE, HISTORY_PAGE_SIZE,
};

pub use json::Json;

pub use map::{
    folder_for_label_ids, folder_kind_for_label, is_system_label, label_id_for_kind,
    split_address, RawMessage,
};

pub use mime::{
    address_list, as_message_id, as_message_id_list, encode_subject, raw_upload, rfc822,
    sanitize_header, Rfc822,
};

pub use query::{folder_label_ids, folder_query, needs_spam_and_trash, search_to_gmail_query};

pub use transport::{
    is_no_response, no_response, HttpTransport, HttpRequest, HttpResponse, ImmediateScheduler,
    Method, Scheduler, TokenBroker, DEFAULT_BASE_URL, USERS_ME_PATH,
};

pub use mail_core::{
    AccountId, AccountProfile, AttachmentMeta, Draft, Folder, FolderKind, MailError, MailProvider,
    MailResult, Message, MessageBody, MessageChanges, MessageKey, MessageSummary, OutgoingMessage,
    ProviderCaps, SendReceipt, SendState, SyncBatch, SyncChange, SyncCursor, ThreadKey,
};
