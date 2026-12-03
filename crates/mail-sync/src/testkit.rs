//! Test scaffolding: paths outside the repository, message fixtures, a scripted
//! provider and a poller small enough to keep the dependency list empty.
//!
//! Nothing here touches a network or a second thread.

#![allow(dead_code)]

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use mail_core::{
    AccountId, AccountProfile, AttachmentMeta, Draft, Folder, FolderKind, MailError, MailProvider,
    MailResult, Message, MessageBody, MessageChanges, MessageKey, MessageSummary, OutgoingMessage,
    ProviderCaps, SendReceipt, SendState, SyncBatch, SyncChange, SyncCursor, ThreadKey,
};
use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

/// A database path under `TMPDIR`, which the lane pins outside `/tmp`.
pub fn temp_path(name: &str) -> PathBuf {
    let mut dir = match std::env::var_os("TMPDIR") {
        Some(root) if !root.is_empty() => PathBuf::from(root),
        _ => std::env::temp_dir(),
    };
    dir.push("mail-sync-tests");
    std::fs::create_dir_all(&dir).expect("create the test directory");
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let unique = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("{name}-{}-{unique}", std::process::id()));
    remove_db(&path);
    path
}

/// A SQLite file leaves sidecars behind, and a reused path would otherwise open
/// the previous database.
pub fn remove_db(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let candidate = PathBuf::from(format!("{}{}", path.display(), suffix));
        let _ = std::fs::remove_file(candidate);
    }
}

pub fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(seconds, 0).expect("a valid timestamp")
}

pub fn account(name: &str) -> AccountId {
    AccountId::new(name)
}

pub fn key(account: &AccountId, remote_id: &str) -> MessageKey {
    MessageKey {
        account: account.clone(),
        remote_id: remote_id.to_string(),
    }
}

pub fn profile(account: &AccountId, email: &str, history_id: Option<&str>) -> AccountProfile {
    AccountProfile {
        account: account.clone(),
        email: email.to_string(),
        display_name: email.split('@').next().unwrap_or(email).to_string(),
        history_id: history_id.map(str::to_string),
    }
}

pub fn folder(account: &AccountId, remote_id: &str, kind: FolderKind) -> Folder {
    Folder {
        account: account.clone(),
        remote_id: remote_id.to_string(),
        name: remote_id.to_string(),
        kind,
        unread: 0,
    }
}

pub fn attachment(id: &str, filename: &str, size: u64) -> AttachmentMeta {
    AttachmentMeta {
        id: id.to_string(),
        filename: filename.to_string(),
        mime: "application/pdf".to_string(),
        size,
        inline_cid: None,
    }
}

/// A message with the given sender, subject and plain text. Dates are equal, so a
/// test that cares about order sets `internal_date` itself.
pub fn message(
    account: &AccountId,
    remote_id: &str,
    thread_remote_id: &str,
    from_email: &str,
    subject: &str,
    plain: &str,
    labels: &[&str],
) -> Message {
    Message {
        summary: MessageSummary {
            key: key(account, remote_id),
            thread: ThreadKey {
                account: account.clone(),
                remote_id: thread_remote_id.to_string(),
            },
            from_name: from_email.split('@').next().unwrap_or(from_email).to_string(),
            from_email: from_email.to_string(),
            subject: subject.to_string(),
            preview: plain.chars().take(40).collect(),
            internal_date: at(1_700_000_000),
            unread: true,
            starred: false,
            has_attachment: false,
            folder: FolderKind::Inbox,
        },
        body: MessageBody {
            plain: plain.to_string(),
            sanitized_html: None,
            attachments: Vec::new(),
        },
        rfc_message_id: Some(format!("<{remote_id}@lucina.test>")),
        label_ids: labels.iter().map(|label| label.to_string()).collect(),
    }
}

pub fn inserted(message: Message) -> SyncChange {
    SyncChange::Upsert(message)
}

pub fn removed(account: &AccountId, remote_id: &str) -> SyncChange {
    SyncChange::Deleted {
        key: key(account, remote_id),
    }
}

pub fn relabeled(account: &AccountId, remote_id: &str, changes: MessageChanges) -> SyncChange {
    SyncChange::Labels {
        key: key(account, remote_id),
        changes,
    }
}

pub fn batch(changes: Vec<SyncChange>, cursor: Option<&str>, more: bool) -> SyncBatch {
    SyncBatch {
        changes,
        next_cursor: cursor.map(|history_id| SyncCursor {
            history_id: history_id.to_string(),
        }),
        more,
    }
}

/// `count` new messages, numbered from `start` so pages never overlap.
pub fn upsert_page(account: &AccountId, start: usize, count: usize) -> Vec<SyncChange> {
    (start..start + count)
        .map(|index| {
            inserted(message(
                account,
                &format!("remote-{index}"),
                &format!("thread-{index}"),
                "sender@example.com",
                &format!("Subject {index}"),
                &format!("Body of message {index}"),
                &["INBOX"],
            ))
        })
        .collect()
}

pub fn draft(account: &AccountId, local_id: &str, to: &[&str]) -> Draft {
    Draft {
        account: account.clone(),
        local_id: local_id.to_string(),
        remote_id: Some(format!("DRAFT-{local_id}")),
        to: to.iter().map(|value| value.to_string()).collect(),
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: format!("Draft {local_id}"),
        plain: "unfinished text".to_string(),
        in_reply_to: None,
        references: Vec::new(),
        thread: None,
    }
}

/// `MailError` is not `Clone`, so a scripted failure is a recipe instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    Unauthenticated,
    Offline,
    Permanent(&'static str),
    HistoryExpired,
    Transient(&'static str),
    NotFound,
    RateLimited(u64),
}

impl Fault {
    pub fn error(&self) -> MailError {
        match self {
            Fault::Unauthenticated => MailError::Unauthenticated,
            Fault::Offline => MailError::Offline,
            Fault::Permanent(text) => MailError::Permanent((*text).to_string()),
            Fault::HistoryExpired => MailError::HistoryExpired,
            Fault::Transient(text) => MailError::Transient((*text).to_string()),
            Fault::NotFound => MailError::NotFound,
            Fault::RateLimited(seconds) => MailError::RateLimited {
                retry_after: Some(std::time::Duration::from_secs(*seconds)),
            },
        }
    }

    pub fn exhausted() -> MailError {
        MailError::Permanent("the script is empty".into())
    }
}

struct Idle;

impl Wake for Idle {
    fn wake(self: Arc<Self>) {}
}

/// Drive one future to completion on this thread. Scripted providers resolve
/// immediately, so plain polling is all the runtime this crate needs.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(Idle));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

/// Pages are consumed in order; running out of script is an error, never a hang.
pub struct FakeProvider {
    caps: ProviderCaps,
    profile: Result<AccountProfile, Fault>,
    folders: Result<Vec<Folder>, Fault>,
    pages: Mutex<VecDeque<Result<SyncBatch, Fault>>>,
    cursors: Mutex<Vec<Option<SyncCursor>>>,
    calls: AtomicUsize,
}

impl FakeProvider {
    pub fn new(
        scripted_profile: AccountProfile,
        folders: Vec<Folder>,
        pages: Vec<Result<SyncBatch, Fault>>,
    ) -> FakeProvider {
        FakeProvider {
            caps: ProviderCaps {
                send: true,
                drafts: true,
                labels: true,
                history: true,
                remote_search: true,
            },
            profile: Ok(scripted_profile),
            folders: Ok(folders),
            pages: Mutex::new(pages.into()),
            cursors: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        }
    }

    pub fn profile_fails(&mut self, fault: Fault) {
        self.profile = Err(fault);
    }

    pub fn folders_fails(&mut self, fault: Fault) {
        self.folders = Err(fault);
    }

    pub fn push(&self, page: Result<SyncBatch, Fault>) {
        self.pages.lock().expect("unlock").push_back(page);
    }

    /// Requests that could carry data: profile, folders and history.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub fn cursors(&self) -> Vec<Option<SyncCursor>> {
        self.cursors.lock().expect("unlock").clone()
    }

    fn counted(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl MailProvider for FakeProvider {
    fn caps(&self) -> ProviderCaps {
        self.caps
    }

    async fn profile(&self) -> MailResult<AccountProfile> {
        self.counted();
        self.profile.clone().map_err(|fault| fault.error())
    }

    async fn list_folders(&self) -> MailResult<Vec<Folder>> {
        self.counted();
        self.folders.clone().map_err(|fault| fault.error())
    }

    async fn sync(&self, cursor: Option<SyncCursor>) -> MailResult<SyncBatch> {
        self.counted();
        self.cursors.lock().expect("unlock").push(cursor.clone());
        match self.pages.lock().expect("unlock").pop_front() {
            Some(Ok(page)) => Ok(page),
            Some(Err(fault)) => Err(fault.error()),
            None => Err(Fault::exhausted()),
        }
    }

    async fn fetch_message(&self, _id: &MessageKey) -> MailResult<Message> {
        self.counted();
        Err(MailError::Unsupported("fetch_message"))
    }

    async fn modify_message(&self, _id: &MessageKey, _changes: MessageChanges) -> MailResult<()> {
        self.counted();
        Ok(())
    }

    async fn save_draft(&self, draft: Draft) -> MailResult<Draft> {
        self.counted();
        Ok(draft)
    }

    async fn send_message(&self, message: OutgoingMessage) -> MailResult<SendReceipt> {
        self.counted();
        Ok(SendReceipt {
            state: SendState::Sent,
            remote_id: Some(message.rfc_message_id.clone()),
            rfc_message_id: message.rfc_message_id,
        })
    }
}
