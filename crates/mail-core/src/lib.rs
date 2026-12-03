//! Contract C01. Other crates depend on these types and do not change them.
//!
//! Every persistent identity carries [`AccountId`]. Send outcomes use only
//! [`SendState`]. Search text is parsed here so storage never reinterprets operators.

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum MailError {
    #[error("not authenticated")]
    Unauthenticated,
    #[error("offline")]
    Offline,
    #[error("rate limited")]
    RateLimited { retry_after: Option<Duration> },
    #[error("permanent: {0}")]
    Permanent(String),
    #[error("history checkpoint expired")]
    HistoryExpired,
    #[error("transient: {0}")]
    Transient(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("not found")]
    NotFound,
    #[error("unsupported capability: {0}")]
    Unsupported(&'static str),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Other(String),
}

pub type MailResult<T> = Result<T, MailError>;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AccountId(String);

impl AccountId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn generate() -> Self {
        Self(Uuid::new_v4().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MessageKey {
    pub account: AccountId,
    pub remote_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ThreadKey {
    pub account: AccountId,
    pub remote_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FolderKind {
    Inbox,
    Starred,
    Snoozed,
    Drafts,
    Sent,
    Archive,
    Trash,
    Spam,
    Label,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub account: AccountId,
    pub remote_id: String,
    pub name: String,
    pub kind: FolderKind,
    pub unread: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountProfile {
    pub account: AccountId,
    pub email: String,
    pub display_name: String,
    pub history_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSummary {
    pub key: MessageKey,
    pub thread: ThreadKey,
    pub from_name: String,
    pub from_email: String,
    pub subject: String,
    pub preview: String,
    pub internal_date: DateTime<Utc>,
    pub unread: bool,
    pub starred: bool,
    pub has_attachment: bool,
    pub folder: FolderKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub id: String,
    pub filename: String,
    pub mime: String,
    pub size: u64,
    pub inline_cid: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageBody {
    pub plain: String,
    pub sanitized_html: Option<String>,
    pub attachments: Vec<AttachmentMeta>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub summary: MessageSummary,
    pub body: MessageBody,
    pub rfc_message_id: Option<String>,
    pub label_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageChanges {
    pub unread: Option<bool>,
    pub starred: Option<bool>,
    pub add_labels: Vec<String>,
    pub remove_labels: Vec<String>,
    pub trash: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SendState {
    Draft,
    Queued,
    Sending,
    Sent,
    Failed,
    DeliveryUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub account: AccountId,
    pub local_id: String,
    pub remote_id: Option<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub plain: String,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub thread: Option<ThreadKey>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingMessage {
    pub draft: Draft,
    pub rfc_message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendReceipt {
    pub state: SendState,
    pub remote_id: Option<String>,
    pub rfc_message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncCursor {
    pub history_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncChange {
    Upsert(Message),
    Deleted { key: MessageKey },
    Labels { key: MessageKey, changes: MessageChanges },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncBatch {
    pub changes: Vec<SyncChange>,
    pub next_cursor: Option<SyncCursor>,
    pub more: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCaps {
    pub send: bool,
    pub drafts: bool,
    pub labels: bool,
    pub history: bool,
    pub remote_search: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchTerm {
    From(String),
    To(String),
    Subject(String),
    Before(NaiveDate),
    After(NaiveDate),
    HasAttachment,
    IsUnread,
    IsStarred,
    In(String),
    Account(String),
    Label(String),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    pub terms: Vec<SearchTerm>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SearchParseError {
    #[error("bad date in {operator}: {value}")]
    BadDate { operator: &'static str, value: String },
    #[error("missing value for {0}")]
    MissingValue(&'static str),
}

pub fn parse_search(input: &str) -> Result<SearchQuery, SearchParseError> {
    let mut terms = Vec::new();
    for (quoted, raw) in split_terms(input) {
        if raw.is_empty() {
            continue;
        }
        if quoted {
            terms.push(SearchTerm::Text(raw));
            continue;
        }
        if let Some(value) = raw.strip_prefix("from:") {
            need(value, "from:")?;
            terms.push(SearchTerm::From(value.to_string()));
        } else if let Some(value) = raw.strip_prefix("to:") {
            need(value, "to:")?;
            terms.push(SearchTerm::To(value.to_string()));
        } else if let Some(value) = raw.strip_prefix("subject:") {
            need(value, "subject:")?;
            terms.push(SearchTerm::Subject(value.to_string()));
        } else if let Some(value) = raw.strip_prefix("before:") {
            terms.push(SearchTerm::Before(date(value, "before:")?));
        } else if let Some(value) = raw.strip_prefix("after:") {
            terms.push(SearchTerm::After(date(value, "after:")?));
        } else if raw == "has:attachment" {
            terms.push(SearchTerm::HasAttachment);
        } else if raw == "is:unread" {
            terms.push(SearchTerm::IsUnread);
        } else if raw == "is:starred" {
            terms.push(SearchTerm::IsStarred);
        } else if let Some(value) = raw.strip_prefix("in:") {
            need(value, "in:")?;
            terms.push(SearchTerm::In(value.to_string()));
        } else if let Some(value) = raw.strip_prefix("account:") {
            need(value, "account:")?;
            terms.push(SearchTerm::Account(value.to_string()));
        } else if let Some(value) = raw.strip_prefix("label:") {
            need(value, "label:")?;
            terms.push(SearchTerm::Label(value.to_string()));
        } else {
            terms.push(SearchTerm::Text(raw));
        }
    }
    Ok(SearchQuery { terms })
}

fn need<'a>(value: &'a str, operator: &'static str) -> Result<&'a str, SearchParseError> {
    if value.is_empty() {
        Err(SearchParseError::MissingValue(operator))
    } else {
        Ok(value)
    }
}

fn date(value: &str, operator: &'static str) -> Result<NaiveDate, SearchParseError> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| SearchParseError::BadDate {
        operator,
        value: value.to_string(),
    })
}

fn split_terms(input: &str) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut was_quoted = false;
    for ch in input.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                was_quoted = true;
            }
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push((was_quoted, std::mem::take(&mut cur)));
                    was_quoted = false;
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push((was_quoted, cur));
    }
    out
}

#[async_trait]
pub trait MailProvider: Send + Sync {
    fn caps(&self) -> ProviderCaps;

    async fn profile(&self) -> MailResult<AccountProfile>;
    async fn list_folders(&self) -> MailResult<Vec<Folder>>;
    async fn sync(&self, cursor: Option<SyncCursor>) -> MailResult<SyncBatch>;
    async fn fetch_message(&self, id: &MessageKey) -> MailResult<Message>;
    async fn modify_message(&self, id: &MessageKey, changes: MessageChanges) -> MailResult<()>;
    async fn save_draft(&self, draft: Draft) -> MailResult<Draft>;
    async fn send_message(&self, message: OutgoingMessage) -> MailResult<SendReceipt>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_product_examples() {
        let q = parse_search("from:github.com is:unread").unwrap();
        assert_eq!(
            q.terms,
            vec![
                SearchTerm::From("github.com".into()),
                SearchTerm::IsUnread,
            ]
        );
        let q = parse_search("subject:invoice has:attachment").unwrap();
        assert_eq!(
            q.terms,
            vec![
                SearchTerm::Subject("invoice".into()),
                SearchTerm::HasAttachment,
            ]
        );
        let q = parse_search("after:2026-01-01 before:2027-01-01 account:personal subject:meeting")
            .unwrap();
        assert_eq!(q.terms.len(), 4);
        assert!(matches!(q.terms[0], SearchTerm::After(_)));
        assert!(matches!(q.terms[1], SearchTerm::Before(_)));
    }

    #[test]
    fn rejects_a_bad_date_and_keeps_quoted_text_together() {
        assert!(matches!(
            parse_search("after:01-02-2026"),
            Err(SearchParseError::BadDate { .. })
        ));
        let q = parse_search("\"from:not-an-operator\" is:starred").unwrap();
        assert_eq!(
            q.terms,
            vec![
                SearchTerm::Text("from:not-an-operator".into()),
                SearchTerm::IsStarred,
            ]
        );
    }

    #[test]
    fn message_key_keeps_the_account() {
        let key = MessageKey {
            account: AccountId::new("personal"),
            remote_id: "abc".into(),
        };
        assert_eq!(key.account.as_str(), "personal");
        assert_ne!(SendState::DeliveryUnknown, SendState::Queued);
    }
}
