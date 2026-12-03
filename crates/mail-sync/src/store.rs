//! Writing and reading the cache. Every message write takes an account with it.
//!
//! A message, its body, its labels and its attachment metadata commit in one
//! transaction, so a reader never sees a body without its message or a message
//! without its labels.

use crate::db::Db;
use crate::error::StorageError;
use chrono::{DateTime, Utc};
use mail_core::{
    AccountId, AccountProfile, AttachmentMeta, Draft, Folder, FolderKind, Message, MessageBody,
    MessageChanges, MessageKey, MessageSummary, SendState, SyncChange, SyncCursor, ThreadKey,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeMap, BTreeSet};

/// Rows a reconcile must leave alone. Reading them back into the outcome is the
/// point: the caller can see the drafts and the outbox are still there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PreservedCounts {
    pub messages: u64,
    pub drafts: u64,
    pub outbox: u64,
    pub pending_operations: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncState {
    pub cursor: Option<SyncCursor>,
    pub initial_complete: bool,
    pub last_sync_at: DateTime<Utc>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxEntry {
    pub account: AccountId,
    pub local_id: String,
    pub rfc_message_id: String,
    pub state: SendState,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewOutboxEntry<'a> {
    pub account: &'a AccountId,
    pub local_id: &'a str,
    pub rfc_message_id: &'a str,
    pub state: SendState,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AppliedCounts {
    pub upserted: u64,
    pub deleted: u64,
    pub label_changes: u64,
    pub label_changes_skipped: u64,
}

/// Which messages a search expression should return. Operator translation is
/// contract C07; this is the storage-side filter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageFilter {
    pub unread: Option<bool>,
    pub starred: Option<bool>,
    pub folder: Option<FolderKind>,
}

pub(crate) fn folder_code(kind: FolderKind) -> &'static str {
    match kind {
        FolderKind::Inbox => "inbox",
        FolderKind::Starred => "starred",
        FolderKind::Snoozed => "snoozed",
        FolderKind::Drafts => "drafts",
        FolderKind::Sent => "sent",
        FolderKind::Archive => "archive",
        FolderKind::Trash => "trash",
        FolderKind::Spam => "spam",
        FolderKind::Label => "label",
    }
}

pub(crate) fn folder_from_code(code: &str) -> Result<FolderKind, StorageError> {
    Ok(match code {
        "inbox" => FolderKind::Inbox,
        "starred" => FolderKind::Starred,
        "snoozed" => FolderKind::Snoozed,
        "drafts" => FolderKind::Drafts,
        "sent" => FolderKind::Sent,
        "archive" => FolderKind::Archive,
        "trash" => FolderKind::Trash,
        "spam" => FolderKind::Spam,
        "label" => FolderKind::Label,
        other => {
            return Err(StorageError::Corrupt {
                column: "folder",
                value: other.to_string(),
            })
        }
    })
}

pub(crate) fn send_state_code(state: SendState) -> &'static str {
    match state {
        SendState::Draft => "draft",
        SendState::Queued => "queued",
        SendState::Sending => "sending",
        SendState::Sent => "sent",
        SendState::Failed => "failed",
        SendState::DeliveryUnknown => "delivery_unknown",
    }
}

pub(crate) fn send_state_from_code(code: &str) -> Result<SendState, StorageError> {
    Ok(match code {
        "draft" => SendState::Draft,
        "queued" => SendState::Queued,
        "sending" => SendState::Sending,
        "sent" => SendState::Sent,
        "failed" => SendState::Failed,
        "delivery_unknown" => SendState::DeliveryUnknown,
        other => {
            return Err(StorageError::Corrupt {
                column: "send_state",
                value: other.to_string(),
            })
        }
    })
}

/// Newline-joined list. A line break cannot appear in an address or a Message-ID,
/// so a joined column round-trips.
/// An address seen on a message, for recipient completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contact {
    pub email: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactHits {
    pub contacts: Vec<Contact>,
    pub has_more: bool,
}

/// `LIKE` wildcards in typed text are characters, not operators.
pub(crate) fn escape_like(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Newline-joined list. A line break cannot appear in an address or a Message-ID,
/// so a joined column round-trips.
pub(crate) fn join_lines(values: &[String]) -> String {
    values.join("\n")
}

pub(crate) fn split_lines(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn millis(at: DateTime<Utc>) -> i64 {
    at.timestamp_millis()
}

fn timestamp(ms: i64) -> Result<DateTime<Utc>, StorageError> {
    DateTime::from_timestamp_millis(ms).ok_or(StorageError::Corrupt {
        column: "internal_date_ms",
        value: ms.to_string(),
    })
}

fn sender_document(from_name: &str, from_email: &str) -> String {
    match (from_name.trim(), from_email.trim()) {
        ("", email) => email.to_string(),
        (name, "") => name.to_string(),
        (name, email) => format!("{name} <{email}>"),
    }
}

pub(crate) const MESSAGE_SELECT: &str = "
SELECT m.id, m.remote_id, t.remote_id, m.from_name, m.from_email, m.subject, m.preview,
       m.internal_date_ms, m.unread, m.starred, m.has_attachment, m.folder, m.rfc_message_id
FROM messages m JOIN threads t ON t.id = m.thread_id";

pub(crate) struct MessageRow {
    id: i64,
    remote_id: String,
    thread_remote_id: String,
    from_name: String,
    from_email: String,
    subject: String,
    preview: String,
    internal_date_ms: i64,
    unread: bool,
    starred: bool,
    has_attachment: bool,
    folder: String,
    rfc_message_id: Option<String>,
}

pub(crate) fn read_message_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MessageRow> {
    Ok(MessageRow {
        id: row.get(0)?,
        remote_id: row.get(1)?,
        thread_remote_id: row.get(2)?,
        from_name: row.get(3)?,
        from_email: row.get(4)?,
        subject: row.get(5)?,
        preview: row.get(6)?,
        internal_date_ms: row.get(7)?,
        unread: row.get(8)?,
        starred: row.get(9)?,
        has_attachment: row.get(10)?,
        folder: row.get(11)?,
        rfc_message_id: row.get(12)?,
    })
}

pub(crate) fn summary_of(account: &AccountId, row: &MessageRow) -> Result<MessageSummary, StorageError> {
    Ok(MessageSummary {
        key: MessageKey {
            account: account.clone(),
            remote_id: row.remote_id.clone(),
        },
        thread: ThreadKey {
            account: account.clone(),
            remote_id: row.thread_remote_id.clone(),
        },
        from_name: row.from_name.clone(),
        from_email: row.from_email.clone(),
        subject: row.subject.clone(),
        preview: row.preview.clone(),
        internal_date: timestamp(row.internal_date_ms)?,
        unread: row.unread,
        starred: row.starred,
        has_attachment: row.has_attachment,
        folder: folder_from_code(&row.folder)?,
    })
}

fn message_id(conn: &Connection, account: &str, remote_id: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM messages WHERE account_id = ?1 AND remote_id = ?2",
        params![account, remote_id],
        |row| row.get::<_, i64>(0),
    )
    .optional()
}

fn thread_id(conn: &Connection, account: &str, remote_id: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM threads WHERE account_id = ?1 AND remote_id = ?2",
        params![account, remote_id],
        |row| row.get::<_, i64>(0),
    )
    .optional()
}

fn thread_remote_of(conn: &Connection, row_id: i64) -> rusqlite::Result<String> {
    conn.query_row(
        "SELECT t.remote_id FROM messages m JOIN threads t ON t.id = m.thread_id WHERE m.id = ?1",
        params![row_id],
        |row| row.get::<_, String>(0),
    )
}

fn account_exists(conn: &Connection, account: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT 1 FROM accounts WHERE account_id = ?1",
        params![account],
        |_| Ok(()),
    )
    .optional()
    .map(|found| found.is_some())
}

fn write_labels(
    conn: &Connection,
    message_row_id: i64,
    account: &str,
    label_ids: &[String],
) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM message_labels WHERE message_id = ?1",
        params![message_row_id],
    )?;
    let unique: BTreeSet<&str> = label_ids
        .iter()
        .map(String::as_str)
        .filter(|label_id| !label_id.is_empty())
        .collect();
    for label_id in unique {
        conn.execute(
            "INSERT INTO message_labels (message_id, label_id) VALUES (?1, ?2)
             ON CONFLICT(message_id, label_id) DO NOTHING",
            params![message_row_id, label_id],
        )?;
        // A provider display name is contract C04's data; until it arrives the
        // label id is its own name, so the label list survives a reload.
        conn.execute(
            "INSERT INTO labels (account_id, label_id, name) VALUES (?1, ?2, ?3)
             ON CONFLICT(account_id, label_id) DO NOTHING",
            params![account, label_id, label_id],
        )?;
    }
    Ok(())
}

fn write_attachments(
    conn: &Connection,
    message_row_id: i64,
    attachments: &[AttachmentMeta],
) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM attachments WHERE message_id = ?1",
        params![message_row_id],
    )?;
    let unique: BTreeMap<&str, &AttachmentMeta> = attachments
        .iter()
        .map(|meta| (meta.id.as_str(), meta))
        .collect();
    for (attachment_id, meta) in unique {
        conn.execute(
            "INSERT INTO attachments
                (message_id, attachment_id, filename, mime, size_bytes, inline_cid)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                message_row_id,
                attachment_id,
                meta.filename,
                meta.mime,
                i64::try_from(meta.size).unwrap_or(i64::MAX),
                meta.inline_cid
            ],
        )?;
    }
    Ok(())
}

/// The search document: subject, sender, recipients and plain text. The HTML
/// body is deliberately absent, so markup cannot become a search hit.
fn write_search_row(
    conn: &Connection,
    message_row_id: i64,
    subject: &str,
    sender: &str,
    recipients: &str,
    plain: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM messages_fts WHERE rowid = ?1",
        params![message_row_id],
    )?;
    conn.execute(
        "INSERT INTO messages_fts (rowid, subject, sender, recipients, plain)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![message_row_id, subject, sender, recipients, plain],
    )?;
    Ok(())
}

/// Port of the contact rule in Zero: the address is the key lower-cased, and an
/// empty display name never erases a known one.
fn observe_contact(
    conn: &Connection,
    account: &str,
    email: &str,
    name: &str,
    seen_ms: i64,
) -> rusqlite::Result<()> {
    let email = email.trim().to_lowercase();
    if email.is_empty() {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO contacts (account_id, email, name, last_seen_ms) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(account_id, email) DO UPDATE SET
            name = CASE WHEN length(excluded.name) > 0 THEN excluded.name ELSE contacts.name END,
            last_seen_ms = MAX(contacts.last_seen_ms, excluded.last_seen_ms)",
        params![account, email, name.trim(), seen_ms],
    )?;
    Ok(())
}

fn count_row(conn: &Connection, sql: &str, account: &str) -> rusqlite::Result<u64> {
    let value: i64 = conn.query_row(sql, params![account], |row| row.get(0))?;
    Ok(value.max(0) as u64)
}

impl Db {
    /// Registers or refreshes an account. The sync checkpoint row is created here
    /// so `sync_state` is one row per account from the first stored row.
    pub fn put_profile(
        &mut self,
        profile: &AccountProfile,
        at: DateTime<Utc>,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO accounts (account_id, email, display_name, profile_history_id, added_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(account_id) DO UPDATE SET
                email = excluded.email,
                display_name = excluded.display_name,
                profile_history_id = COALESCE(excluded.profile_history_id, accounts.profile_history_id)",
            params![
                profile.account.as_str(),
                profile.email,
                profile.display_name,
                profile.history_id,
                millis(at)
            ],
        )?;
        self.conn.execute(
            "INSERT INTO sync_state (account_id, cursor, initial_complete, last_sync_at_ms, last_error)
             VALUES (?1, NULL, 0, 0, NULL) ON CONFLICT(account_id) DO NOTHING",
            params![profile.account.as_str()],
        )?;
        Ok(())
    }

    pub fn put_folder(&mut self, folder: &Folder) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO folders (account_id, remote_id, name, kind, unread) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(account_id, remote_id) DO UPDATE SET
                name = excluded.name, kind = excluded.kind, unread = excluded.unread",
            params![
                folder.account.as_str(),
                folder.remote_id,
                folder.name,
                folder_code(folder.kind),
                i64::from(folder.unread)
            ],
        )?;
        Ok(())
    }

    pub fn folder(
        &self,
        account: &AccountId,
        remote_id: &str,
    ) -> Result<Option<Folder>, StorageError> {
        let found = self
            .conn
            .query_row(
                "SELECT name, kind, unread FROM folders WHERE account_id = ?1 AND remote_id = ?2",
                params![account.as_str(), remote_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((name, kind, unread)) = found else {
            return Ok(None);
        };
        Ok(Some(Folder {
            account: account.clone(),
            remote_id: remote_id.to_string(),
            name,
            kind: folder_from_code(&kind)?,
            unread: u32::try_from(unread).unwrap_or(u32::MAX),
        }))
    }

    pub fn put_label(
        &mut self,
        account: &AccountId,
        label_id: &str,
        name: &str,
    ) -> Result<(), StorageError> {
        if label_id.is_empty() {
            return Err(StorageError::Corrupt {
                column: "label_id",
                value: label_id.to_string(),
            });
        }
        self.conn.execute(
            "INSERT INTO labels (account_id, label_id, name) VALUES (?1, ?2, ?3)
             ON CONFLICT(account_id, label_id) DO UPDATE SET name = excluded.name",
            params![account.as_str(), label_id, name],
        )?;
        Ok(())
    }

    pub fn labels(&self, account: &AccountId) -> Result<Vec<(String, String)>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT label_id, name FROM labels WHERE account_id = ?1 ORDER BY label_id",
        )?;
        let rows = stmt.query_map(params![account.as_str()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Autocomplete over observed addresses. The typed text is escaped rather than
    /// trusted, and one extra row is read so a truncated list can say so.
    pub fn search_contacts(
        &self,
        account: &AccountId,
        query: &str,
        limit: u32,
    ) -> Result<ContactHits, StorageError> {
        let pattern = format!("%{}%", escape_like(query.trim()));
        let limit = limit.max(1);
        let mut stmt = self.conn.prepare(
            r#"SELECT email, name FROM contacts
               WHERE account_id = ?1 AND (email LIKE ?2 ESCAPE '\' OR name LIKE ?2 ESCAPE '\')
               ORDER BY email LIMIT ?3"#,
        )?;
        let rows = stmt.query_map(params![account.as_str(), pattern, limit + 1], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut found: Vec<Contact> = Vec::new();
        for row in rows {
            let (email, name) = row?;
            found.push(Contact {
                email,
                name: (!name.is_empty()).then_some(name),
            });
        }
        let has_more = found.len() > limit as usize;
        found.truncate(limit as usize);
        Ok(ContactHits {
            contacts: found,
            has_more,
        })
    }

    /// Idempotent: writing the same message twice leaves one row per table.
    pub fn put_message(&mut self, message: &Message) -> Result<(), StorageError> {
        let account = message.summary.key.account.as_str().to_string();
        let remote_id = message.summary.key.remote_id.clone();
        let thread_remote_id = message.summary.thread.remote_id.clone();
        let internal_date_ms = millis(message.summary.internal_date);
        let sender = sender_document(&message.summary.from_name, &message.summary.from_email);
        // The frozen domain carries no recipient list, so this indexed column is
        // written empty until C01 adds one. See CONTRACT-GAP.md.
        let recipients = String::new();
        let subject = message.summary.subject.clone();
        let preview = message.summary.preview.clone();
        let from_name = message.summary.from_name.clone();
        let from_email = message.summary.from_email.clone();
        let plain = message.body.plain.clone();
        let html = message.body.sanitized_html.clone();
        let rfc_message_id = message.rfc_message_id.clone();
        let label_ids = message.label_ids.clone();
        let attachments = message.body.attachments.clone();
        let unread = message.summary.unread;
        let starred = message.summary.starred;
        let has_attachment = message.summary.has_attachment;
        let folder = folder_code(message.summary.folder);

        // Checked outside the write so the caller hears "unknown account" rather
        // than a bare foreign-key failure.
        if !account_exists(&self.conn, &account)? {
            return Err(StorageError::UnknownAccount);
        }
        self.conn.transaction(|tx| {
            tx.execute(
                "INSERT INTO threads (account_id, remote_id, latest_at_ms) VALUES (?1, ?2, ?3)
                 ON CONFLICT(account_id, remote_id) DO UPDATE SET
                    latest_at_ms = MAX(threads.latest_at_ms, excluded.latest_at_ms)",
                params![account, thread_remote_id, internal_date_ms],
            )?;
            let row_id = thread_id(tx, &account, &thread_remote_id)?
                .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            tx.execute(
                "INSERT INTO messages
                    (account_id, remote_id, thread_id, from_name, from_email, subject, preview,
                     recipients, internal_date_ms, unread, starred, has_attachment, folder, rfc_message_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                 ON CONFLICT(account_id, remote_id) DO UPDATE SET
                    thread_id = excluded.thread_id,
                    from_name = excluded.from_name,
                    from_email = excluded.from_email,
                    subject = excluded.subject,
                    preview = excluded.preview,
                    recipients = excluded.recipients,
                    internal_date_ms = excluded.internal_date_ms,
                    unread = excluded.unread,
                    starred = excluded.starred,
                    has_attachment = excluded.has_attachment,
                    folder = excluded.folder,
                    rfc_message_id = excluded.rfc_message_id",
                params![
                    account,
                    remote_id,
                    row_id,
                    from_name,
                    from_email,
                    subject,
                    preview,
                    recipients,
                    internal_date_ms,
                    unread,
                    starred,
                    has_attachment,
                    folder,
                    rfc_message_id
                ],
            )?;
            let message_row_id =
                message_id(tx, &account, &remote_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            tx.execute(
                "INSERT INTO message_bodies (message_id, plain, sanitized_html) VALUES (?1, ?2, ?3)
                 ON CONFLICT(message_id) DO UPDATE SET
                    plain = excluded.plain, sanitized_html = excluded.sanitized_html",
                params![message_row_id, plain, html],
            )?;
            write_labels(tx, message_row_id, &account, &label_ids)?;
            write_attachments(tx, message_row_id, &attachments)?;
            write_search_row(
                tx,
                message_row_id,
                &subject,
                &sender,
                &recipients,
                &plain,
            )?;
            observe_contact(tx, &account, &from_email, &from_name, internal_date_ms)?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn message(&self, key: &MessageKey) -> Result<Option<Message>, StorageError> {
        let sql = format!("{MESSAGE_SELECT} WHERE m.account_id = ?1 AND m.remote_id = ?2");
        let mut stmt = self.conn.prepare(&sql)?;
        let row = stmt
            .query_row(params![key.account.as_str(), key.remote_id], read_message_row)
            .optional()?;
        let Some(row) = row else { return Ok(None) };

        let label_ids = self.string_column(
            "SELECT label_id FROM message_labels WHERE message_id = ?1 ORDER BY label_id",
            row.id,
        )?;
        let attachments = self.read_attachments(row.id)?;
        let body = self
            .conn
            .query_row(
                "SELECT plain, sanitized_html FROM message_bodies WHERE message_id = ?1",
                params![row.id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?
            .ok_or(StorageError::Corrupt {
                column: "message_bodies",
                value: row.remote_id.clone(),
            })?;
        Ok(Some(Message {
            summary: summary_of(&key.account, &row)?,
            body: MessageBody {
                plain: body.0,
                sanitized_html: body.1,
                attachments,
            },
            rfc_message_id: row.rfc_message_id,
            label_ids,
        }))
    }

    pub fn summary(&self, key: &MessageKey) -> Result<Option<MessageSummary>, StorageError> {
        let sql = format!("{MESSAGE_SELECT} WHERE m.account_id = ?1 AND m.remote_id = ?2");
        let mut stmt = self.conn.prepare(&sql)?;
        let row = stmt
            .query_row(params![key.account.as_str(), key.remote_id], read_message_row)
            .optional()?;
        match row {
            None => Ok(None),
            Some(row) => summary_of(&key.account, &row).map(Some),
        }
    }

    /// Newest first, which is the order the message list renders.
    pub fn summaries(
        &self,
        account: &AccountId,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let sql = format!(
            "{MESSAGE_SELECT} WHERE m.account_id = ?1
             ORDER BY m.internal_date_ms DESC, m.remote_id LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![account.as_str(), limit], read_message_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(summary_of(account, &row?)?);
        }
        Ok(out)
    }

    fn string_column(&self, sql: &str, row_id: i64) -> Result<Vec<String>, StorageError> {
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params![row_id], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    fn read_attachments(&self, row_id: i64) -> Result<Vec<AttachmentMeta>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT attachment_id, filename, mime, size_bytes, inline_cid
             FROM attachments WHERE message_id = ?1 ORDER BY attachment_id",
        )?;
        let rows = stmt.query_map(params![row_id], |row| {
            Ok(AttachmentMeta {
                id: row.get(0)?,
                filename: row.get(1)?,
                mime: row.get(2)?,
                size: row.get::<_, i64>(3)?.max(0) as u64,
                inline_cid: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn unread_count(&self, account: &AccountId) -> Result<u64, StorageError> {
        count_row(
            &self.conn,
            "SELECT COUNT(*) FROM messages WHERE account_id = ?1 AND unread = 1",
            account.as_str(),
        )
        .map_err(StorageError::from)
    }

    pub fn count_messages(&self, account: &AccountId) -> Result<u64, StorageError> {
        count_row(
            &self.conn,
            "SELECT COUNT(*) FROM messages WHERE account_id = ?1",
            account.as_str(),
        )
        .map_err(StorageError::from)
    }

    pub fn count_threads(&self, account: &AccountId) -> Result<u64, StorageError> {
        count_row(
            &self.conn,
            "SELECT COUNT(*) FROM threads WHERE account_id = ?1",
            account.as_str(),
        )
        .map_err(StorageError::from)
    }

    pub fn delete_message(&mut self, key: &MessageKey) -> Result<bool, StorageError> {
        let account = key.account.as_str().to_string();
        let remote_id = key.remote_id.clone();
        let removed = self.conn.transaction(|tx| {
            let Some(row_id) = message_id(tx, &account, &remote_id)? else {
                return Ok(false);
            };
            let thread = thread_remote_of(tx, row_id)?;
            tx.execute("DELETE FROM messages_fts WHERE rowid = ?1", params![row_id])?;
            // Bodies, labels and attachments follow the message row by cascade.
            tx.execute("DELETE FROM messages WHERE id = ?1", params![row_id])?;
            let left: i64 = tx.query_row(
                "SELECT COUNT(*) FROM messages WHERE thread_id =
                    (SELECT id FROM threads WHERE account_id = ?1 AND remote_id = ?2)",
                params![account, thread],
                |row| row.get(0),
            )?;
            if left == 0 {
                tx.execute(
                    "DELETE FROM threads WHERE account_id = ?1 AND remote_id = ?2",
                    params![account, thread],
                )?;
            }
            Ok(true)
        })?;
        Ok(removed)
    }

    /// One change from a provider batch. The bool says whether it touched a row.
    pub fn apply_change(&mut self, change: &SyncChange) -> Result<bool, StorageError> {
        match change {
            SyncChange::Upsert(message) => self.put_message(message).map(|_| true),
            SyncChange::Deleted { key } => self.delete_message(key),
            SyncChange::Labels { key, changes } => self.apply_label_changes(key, changes),
        }
    }

    pub fn apply_changes(&mut self, changes: &[SyncChange]) -> Result<AppliedCounts, StorageError> {
        let mut counts = AppliedCounts::default();
        for change in changes {
            match change {
                SyncChange::Upsert(_) => {
                    self.apply_change(change)?;
                    counts.upserted += 1;
                }
                SyncChange::Deleted { .. } => {
                    if self.apply_change(change)? {
                        counts.deleted += 1;
                    }
                }
                SyncChange::Labels { .. } => {
                    if self.apply_change(change)? {
                        counts.label_changes += 1;
                    } else {
                        counts.label_changes_skipped += 1;
                    }
                }
            }
        }
        Ok(counts)
    }

    /// Flags and label membership from history. A change for a message that is
    /// not cached yet is skipped rather than guessed at, and reported as such.
    ///
    /// Trashing moves the folder to trash; leaving trash returns the message to
    /// the inbox, the only folder a provider can promise here. Any other move
    /// arrives as a full upsert.
    pub fn apply_label_changes(
        &mut self,
        key: &MessageKey,
        changes: &MessageChanges,
    ) -> Result<bool, StorageError> {
        let account = key.account.as_str().to_string();
        let remote_id = key.remote_id.clone();
        let add = changes.add_labels.clone();
        let remove = changes.remove_labels.clone();
        let unread = changes.unread;
        let starred = changes.starred;
        let trash = changes.trash;
        let touched = self.conn.transaction(|tx| {
            let Some(row_id) = message_id(tx, &account, &remote_id)? else {
                return Ok(false);
            };
            if let Some(unread) = unread {
                tx.execute(
                    "UPDATE messages SET unread = ?2 WHERE id = ?1",
                    params![row_id, unread],
                )?;
            }
            if let Some(starred) = starred {
                tx.execute(
                    "UPDATE messages SET starred = ?2 WHERE id = ?1",
                    params![row_id, starred],
                )?;
            }
            if let Some(trash) = trash {
                let current: String = tx.query_row(
                    "SELECT folder FROM messages WHERE id = ?1",
                    params![row_id],
                    |row| row.get(0),
                )?;
                let next = if trash {
                    Some("trash")
                } else if current == "trash" {
                    Some("inbox")
                } else {
                    None
                };
                if let Some(next) = next {
                    tx.execute(
                        "UPDATE messages SET folder = ?2 WHERE id = ?1",
                        params![row_id, next],
                    )?;
                }
            }
            for label_id in &remove {
                if label_id.is_empty() {
                    continue;
                }
                tx.execute(
                    "DELETE FROM message_labels WHERE message_id = ?1 AND label_id = ?2",
                    params![row_id, label_id],
                )?;
            }
            for label_id in &add {
                if label_id.is_empty() {
                    continue;
                }
                tx.execute(
                    "INSERT INTO message_labels (message_id, label_id) VALUES (?1, ?2)
                     ON CONFLICT(message_id, label_id) DO NOTHING",
                    params![row_id, label_id],
                )?;
                tx.execute(
                    "INSERT INTO labels (account_id, label_id, name) VALUES (?1, ?2, ?3)
                     ON CONFLICT(account_id, label_id) DO NOTHING",
                    params![account, label_id, label_id],
                )?;
            }
            Ok(true)
        })?;
        Ok(touched)
    }

    pub fn save_draft(
        &mut self,
        draft: &Draft,
        at: DateTime<Utc>,
    ) -> Result<(), StorageError> {
        let account = draft.account.as_str().to_string();
        let thread_remote_id = draft.thread.as_ref().map(|thread| thread.remote_id.clone());
        let seen_ms = millis(at);
        // A draft carries the addresses the user typed, which is the only recipient
        // data the frozen domain offers. See CONTRACT-GAP.md.
        let recipients: Vec<String> = draft
            .to
            .iter()
            .chain(draft.cc.iter())
            .chain(draft.bcc.iter())
            .cloned()
            .collect();
        self.conn.transaction(|tx| {
            tx.execute(
                "INSERT INTO drafts
                    (account_id, local_id, remote_id, to_emails, cc_emails, bcc_emails, subject, plain,
                     in_reply_to, message_refs, thread_remote_id, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(account_id, local_id) DO UPDATE SET
                    remote_id = excluded.remote_id,
                    to_emails = excluded.to_emails,
                    cc_emails = excluded.cc_emails,
                    bcc_emails = excluded.bcc_emails,
                    subject = excluded.subject,
                    plain = excluded.plain,
                    in_reply_to = excluded.in_reply_to,
                    message_refs = excluded.message_refs,
                    thread_remote_id = excluded.thread_remote_id,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    account,
                    draft.local_id,
                    draft.remote_id,
                    join_lines(&draft.to),
                    join_lines(&draft.cc),
                    join_lines(&draft.bcc),
                    draft.subject,
                    draft.plain,
                    draft.in_reply_to,
                    join_lines(&draft.references),
                    thread_remote_id,
                    seen_ms
                ],
            )?;
            for address in &recipients {
                observe_contact(tx, &account, address, "", seen_ms)?;
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn drafts(&self, account: &AccountId) -> Result<Vec<Draft>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT local_id, remote_id, to_emails, cc_emails, bcc_emails, subject, plain,
                    in_reply_to, message_refs, thread_remote_id
             FROM drafts WHERE account_id = ?1 ORDER BY local_id",
        )?;
        let rows = stmt.query_map(params![account.as_str()], |row| {
            Ok(Draft {
                account: account.clone(),
                local_id: row.get(0)?,
                remote_id: row.get(1)?,
                to: split_lines(&row.get::<_, String>(2)?),
                cc: split_lines(&row.get::<_, String>(3)?),
                bcc: split_lines(&row.get::<_, String>(4)?),
                subject: row.get(5)?,
                plain: row.get(6)?,
                in_reply_to: row.get(7)?,
                references: split_lines(&row.get::<_, String>(8)?),
                thread: row.get::<_, Option<String>>(9)?.map(|remote_id| ThreadKey {
                    account: account.clone(),
                    remote_id,
                }),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn draft(&self, account: &AccountId, local_id: &str) -> Result<Option<Draft>, StorageError> {
        Ok(self
            .drafts(account)?
            .into_iter()
            .find(|draft| draft.local_id == local_id))
    }

    pub fn delete_draft(
        &mut self,
        account: &AccountId,
        local_id: &str,
    ) -> Result<bool, StorageError> {
        let removed = self.conn.execute(
            "DELETE FROM drafts WHERE account_id = ?1 AND local_id = ?2",
            params![account.as_str(), local_id],
        )?;
        Ok(removed > 0)
    }

    pub fn put_outbox(
        &mut self,
        entry: &NewOutboxEntry<'_>,
        at: DateTime<Utc>,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO outbox
                (account_id, local_id, rfc_message_id, send_state, attempts, last_error, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, 0, NULL, ?5)
             ON CONFLICT(account_id, local_id) DO UPDATE SET
                rfc_message_id = excluded.rfc_message_id,
                send_state = excluded.send_state,
                updated_at_ms = excluded.updated_at_ms",
            params![
                entry.account.as_str(),
                entry.local_id,
                entry.rfc_message_id,
                send_state_code(entry.state),
                millis(at)
            ],
        )?;
        Ok(())
    }

    pub fn outbox(&self, account: &AccountId) -> Result<Vec<OutboxEntry>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT local_id, rfc_message_id, send_state, attempts, last_error, updated_at_ms
             FROM outbox WHERE account_id = ?1 ORDER BY local_id",
        )?;
        let rows = stmt.query_map(params![account.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (local_id, rfc_message_id, state, attempts, last_error, updated_at_ms) = row?;
            out.push(OutboxEntry {
                account: account.clone(),
                local_id,
                rfc_message_id,
                state: send_state_from_code(&state)?,
                attempts: u32::try_from(attempts.max(0)).unwrap_or(u32::MAX),
                last_error,
                updated_at: timestamp(updated_at_ms)?,
            });
        }
        Ok(out)
    }

    pub fn set_outbox_state(
        &mut self,
        account: &AccountId,
        local_id: &str,
        state: SendState,
        error: Option<&str>,
        at: DateTime<Utc>,
    ) -> Result<bool, StorageError> {
        let changed = self.conn.execute(
            "UPDATE outbox SET send_state = ?3, last_error = ?4, updated_at_ms = ?5,
                attempts = attempts + 1
             WHERE account_id = ?1 AND local_id = ?2",
            params![
                account.as_str(),
                local_id,
                send_state_code(state),
                error,
                millis(at)
            ],
        )?;
        Ok(changed > 0)
    }

    pub fn sync_state(&self, account: &AccountId) -> Result<Option<SyncState>, StorageError> {
        let found = self
            .conn
            .query_row(
                "SELECT cursor, initial_complete, last_sync_at_ms, last_error
                 FROM sync_state WHERE account_id = ?1",
                params![account.as_str()],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((cursor, initial_complete, last_sync_at_ms, last_error)) = found else {
            return Ok(None);
        };
        Ok(Some(SyncState {
            cursor: cursor.map(|history_id| SyncCursor { history_id }),
            initial_complete,
            last_sync_at: timestamp(last_sync_at_ms)?,
            last_error,
        }))
    }

    pub fn cursor(&self, account: &AccountId) -> Result<Option<SyncCursor>, StorageError> {
        Ok(self.sync_state(account)?.and_then(|state| state.cursor))
    }

    /// `None` keeps the stored cursor rather than erasing it: a page that carried
    /// no new checkpoint must not rewind the account.
    pub fn commit_cursor(
        &mut self,
        account: &AccountId,
        cursor: Option<&SyncCursor>,
        initial_complete: bool,
        at: DateTime<Utc>,
    ) -> Result<(), StorageError> {
        let history_id = cursor.map(|cursor| cursor.history_id.clone());
        self.conn.execute(
            "INSERT INTO sync_state
                (account_id, cursor, initial_complete, last_sync_at_ms, last_error)
             VALUES (?1, ?2, ?3, ?4, NULL)
             ON CONFLICT(account_id) DO UPDATE SET
                cursor = COALESCE(excluded.cursor, sync_state.cursor),
                initial_complete = excluded.initial_complete,
                last_sync_at_ms = excluded.last_sync_at_ms,
                last_error = NULL",
            params![
                account.as_str(),
                history_id,
                initial_complete,
                millis(at)
            ],
        )?;
        Ok(())
    }

    pub fn record_outcome(
        &mut self,
        account: &AccountId,
        error: Option<&str>,
        at: DateTime<Utc>,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "UPDATE sync_state SET last_error = ?2, last_sync_at_ms = ?3 WHERE account_id = ?1",
            params![account.as_str(), error, millis(at)],
        )?;
        Ok(())
    }

    /// A checkpoint the provider no longer accepts is worthless, so it is
    /// dropped. No other row is touched: this crate has no wipe.
    pub fn invalidate_checkpoint(
        &mut self,
        account: &AccountId,
        reason: &str,
        at: DateTime<Utc>,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "UPDATE sync_state SET cursor = NULL, initial_complete = 0, last_sync_at_ms = ?2,
                last_error = ?3 WHERE account_id = ?1",
            params![account.as_str(), millis(at), reason],
        )?;
        Ok(())
    }

    pub fn preserved_counts(&self, account: &AccountId) -> Result<PreservedCounts, StorageError> {
        let account = account.as_str();
        let counts = self.conn.query_row(
            "SELECT
                (SELECT COUNT(*) FROM messages WHERE account_id = ?1),
                (SELECT COUNT(*) FROM drafts WHERE account_id = ?1),
                (SELECT COUNT(*) FROM outbox WHERE account_id = ?1),
                (SELECT COUNT(*) FROM pending_operations WHERE account_id = ?1)",
            params![account],
            |row| {
                Ok(PreservedCounts {
                    messages: row.get::<_, i64>(0)?.max(0) as u64,
                    drafts: row.get::<_, i64>(1)?.max(0) as u64,
                    outbox: row.get::<_, i64>(2)?.max(0) as u64,
                    pending_operations: row.get::<_, i64>(3)?.max(0) as u64,
                })
            },
        )?;
        Ok(counts)
    }

    /// The only wipe in the crate, and it is scoped by account id. Sync never
    /// calls it, which is what keeps a reconcile from deleting mail.
    pub fn delete_account(&mut self, account: &AccountId) -> Result<bool, StorageError> {
        let account = account.as_str().to_string();
        let removed = self.conn.transaction(|tx| {
            let ids = {
                let mut stmt = tx.prepare("SELECT id FROM messages WHERE account_id = ?1")?;
                let rows = stmt.query_map(params![account], |row| row.get::<_, i64>(0))?;
                let mut ids = Vec::new();
                for row in rows {
                    ids.push(row?);
                }
                ids
            };
            for id in ids {
                tx.execute("DELETE FROM messages_fts WHERE rowid = ?1", params![id])?;
            }
            let removed = tx.execute("DELETE FROM accounts WHERE account_id = ?1", params![account])?;
            Ok(removed)
        })?;
        Ok(removed > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{fts_columns, fts_escape};
    use crate::testkit::{account, at, attachment, draft, key, message, profile};

    struct Cache {
        acc: AccountId,
        db: Db,
    }

    fn cache() -> Cache {
        let acc = account("acc-1");
        let mut db = Db::open_in_memory().expect("in-memory database");
        db.put_profile(&profile(&acc, "owner@lucina.test", None), at(0))
            .expect("profile");
        Cache { acc, db }
    }

    fn fts_rows(db: &Db) -> i64 {
        db.connection()
            .query_row("SELECT COUNT(*) FROM messages_fts", params![], |row| row.get(0))
            .expect("count the search documents")
    }

    /// Rows in a table that carries `account_id` itself.
    fn own_rows(db: &Db, table: &str, who: &AccountId) -> i64 {
        db.connection()
            .query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE account_id = ?1"),
                params![who.as_str()],
                |row| row.get(0),
            )
            .unwrap_or_else(|error| panic!("{table} should key on account_id: {error}"))
    }

    /// Rows in a table that hangs off a message.
    fn child_rows(db: &Db, table: &str, who: &AccountId) -> i64 {
        db.connection()
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM {table} c JOIN messages m ON m.id = c.message_id \
                     WHERE m.account_id = ?1"
                ),
                params![who.as_str()],
                |row| row.get(0),
            )
            .expect("count the child rows")
    }

    fn total_rows(db: &Db, table: &str) -> i64 {
        db.connection()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), params![], |row| row.get(0))
            .expect("count the table")
    }

    fn ids(summaries: &[MessageSummary]) -> Vec<String> {
        let mut found: Vec<String> = summaries
            .iter()
            .map(|summary| summary.key.remote_id.clone())
            .collect();
        found.sort();
        found
    }

    #[test]
    fn a_message_its_body_its_labels_and_its_attachments_read_back_together() {
        let Cache { acc, mut db } = cache();
        let mut stored = message(
            &acc,
            "m1",
            "t1",
            "billing@acme.test",
            "Invoice for December",
            "Pay the total",
            &["INBOX", "IMPORTANT", "INBOX"],
        );
        stored.body.sanitized_html = Some("<p>Pay the total</p>".into());
        stored.body.attachments = vec![
            attachment("att-1", "invoice.pdf", 12_345),
            attachment("att-1", "ignored.pdf", 1),
        ];
        stored.summary.has_attachment = true;

        db.put_message(&stored).expect("write the message");
        let read = db.message(&key(&acc, "m1")).expect("read").expect("stored");

        assert_eq!(read.summary.subject, "Invoice for December");
        assert_eq!(read.summary.thread.remote_id, "t1");
        assert_eq!(read.body.plain, "Pay the total");
        assert_eq!(
            read.body.sanitized_html.as_deref(),
            Some("<p>Pay the total</p>")
        );
        assert_eq!(read.rfc_message_id.as_deref(), Some("<m1@lucina.test>"));
        // The duplicate label collapses, and so does the duplicate attachment id.
        assert_eq!(read.label_ids, vec!["IMPORTANT".to_string(), "INBOX".to_string()]);
        assert_eq!(read.body.attachments.len(), 1);
        assert_eq!(read.body.attachments[0].filename, "invoice.pdf");
        assert_eq!(read.body.attachments[0].size, 12_345);
        assert_eq!(read.summary.internal_date, at(1_700_000_000));
        // The label list survives a reload, so the sidebar can be rebuilt.
        assert_eq!(
            db.labels(&acc).expect("labels"),
            vec![
                ("IMPORTANT".into(), "IMPORTANT".into()),
                ("INBOX".into(), "INBOX".into())
            ]
        );
    }

    #[test]
    fn writing_the_same_message_twice_leaves_one_row_in_every_table() {
        let Cache { acc, mut db } = cache();
        let mut stored = message(
            &acc,
            "m1",
            "t1",
            "billing@acme.test",
            "Invoice",
            "Pay the total",
            &["INBOX"],
        );
        stored.body.attachments = vec![attachment("att-1", "invoice.pdf", 10)];
        db.put_message(&stored).expect("first write");
        db.put_message(&stored).expect("replayed write");
        db.put_message(&stored).expect("second replay");

        assert_eq!(db.count_messages(&acc).expect("messages"), 1);
        assert_eq!(db.count_threads(&acc).expect("threads"), 1);
        assert_eq!(child_rows(&db, "message_bodies", &acc), 1);
        assert_eq!(child_rows(&db, "message_labels", &acc), 1);
        assert_eq!(child_rows(&db, "attachments", &acc), 1);
        assert_eq!(fts_rows(&db), 1, "a replay must not stack search documents");
        assert_eq!(own_rows(&db, "contacts", &acc), 1);
    }

    #[test]
    fn a_write_that_fails_partway_leaves_no_trace() {
        let Cache { acc, mut db } = cache();
        let mut broken = message(&acc, "m1", "t1", "sender@example.com", "Half a message", "text", &["INBOX"]);
        // The thread row is written first, so a rejection later in the same
        // transaction has to take it back with it.
        broken.summary.key.remote_id = String::new();
        let error = db.put_message(&broken).expect_err("an empty remote id cannot be stored");
        assert!(error.to_string().contains("CHECK"), "{error}");

        assert_eq!(db.count_threads(&acc).expect("threads"), 0);
        assert_eq!(db.count_messages(&acc).expect("messages"), 0);
        assert_eq!(fts_rows(&db), 0);
        assert_eq!(child_rows(&db, "message_bodies", &acc), 0);
    }

    #[test]
    fn a_message_for_an_unregistered_account_is_refused_by_name() {
        let Cache { acc, mut db } = cache();
        let stranger = account("never-seen");
        let error = db
            .put_message(&message(
                &stranger,
                "m1",
                "t1",
                "sender@example.com",
                "Subject",
                "text",
                &["INBOX"],
            ))
            .expect_err("an unknown account must not gain rows");
        assert!(
            matches!(error, StorageError::UnknownAccount),
            "the caller should hear which rule failed: {error}"
        );
        assert_eq!(db.count_messages(&acc).expect("messages"), 0);
    }

    #[test]
    fn search_hits_subject_sender_and_plain_text() {
        let Cache { acc, mut db } = cache();
        for (remote_id, from_email, subject, plain) in [
            ("m1", "billing@acme.test", "Invoice for December", "Pay the total"),
            ("m2", "noreply@github.com", "Weekly digest", "New stars this week"),
            ("m3", "friend@example.com", "Hello", "the invoice is ready"),
        ] {
            db.put_message(&message(
                &acc,
                remote_id,
                &format!("t-{remote_id}"),
                from_email,
                subject,
                plain,
                &["INBOX"],
            ))
            .expect("seed");
        }

        assert_eq!(
            ids(&db.search(&acc, &fts_escape("invoice"), &MessageFilter::default(), 10).expect("search")),
            vec!["m1".to_string(), "m3".to_string()],
            "subject and plain text are both indexed"
        );
        assert_eq!(
            ids(&db.search(&acc, &fts_escape("digest"), &MessageFilter::default(), 10).expect("search")),
            vec!["m2".to_string()]
        );
        assert_eq!(
            ids(&db.search(&acc, &fts_escape("github.com"), &MessageFilter::default(), 10).expect("search")),
            vec!["m2".to_string()],
            "the sender column is indexed"
        );
        assert_eq!(
            ids(&db.search(&acc, &fts_escape("stars"), &MessageFilter::default(), 10).expect("search")),
            vec!["m2".to_string()],
            "plain text is indexed"
        );
    }

    #[test]
    fn search_never_hits_html_and_no_other_column_is_indexed() {
        let Cache { acc, mut db } = cache();
        let mut stored = message(
            &acc,
            "m1",
            "t1",
            "sender@example.com",
            "Visible subject",
            "visible body",
            &["INBOX"],
        );
        stored.body.sanitized_html = Some("<p>secretmarkup only in the html</p>".into());
        db.put_message(&stored).expect("write");

        assert!(db
            .search(&acc, &fts_escape("secretmarkup"), &MessageFilter::default(), 10)
            .expect("search")
            .is_empty());
        assert_eq!(
            ids(&db.search(&acc, &fts_escape("visible"), &MessageFilter::default(), 10).expect("search")),
            vec!["m1".to_string()]
        );
        // The body column exists; asking an index over it is a programming error.
        assert!(fts_columns(&["sanitized_html"], "secretmarkup").is_err());
        assert_eq!(fts_columns(&["subject", "plain"], "text").expect("indexed columns"),
            "subject:\"text\" OR plain:\"text\"");
    }

    #[test]
    fn the_product_search_from_github_com_is_unread_filters_on_sender_and_unread() {
        let Cache { acc, mut db } = cache();
        let mut unread_from_github = message(
            &acc,
            "g1",
            "t-g",
            "noreply@github.com",
            "ci failed",
            "build red",
            &["INBOX"],
        );
        unread_from_github.summary.unread = true;
        let mut read_from_github = message(
            &acc,
            "g2",
            "t-g",
            "noreply@github.com",
            "ci passed",
            "build green",
            &["INBOX"],
        );
        read_from_github.summary.unread = false;
        let mut unread_elsewhere = message(
            &acc,
            "f1",
            "t-f",
            "friend@example.com",
            "ci notes",
            "unread but not github",
            &["INBOX"],
        );
        unread_elsewhere.summary.unread = true;
        for stored in [&unread_from_github, &read_from_github, &unread_elsewhere] {
            db.put_message(stored).expect("seed");
        }

        let hits = db
            .search(
                &acc,
                &fts_columns(&["sender"], "github.com").expect("sender is indexed"),
                &MessageFilter {
                    unread: Some(true),
                    ..Default::default()
                },
                10,
            )
            .expect("search");
        assert_eq!(ids(&hits), vec!["g1".to_string()]);
    }

    #[test]
    fn an_attachment_row_holds_metadata_only() {
        let Cache { acc, mut db } = cache();
        let mut stored = message(&acc, "m1", "t1", "sender@example.com", "Files", "see attached", &["INBOX"]);
        stored.summary.has_attachment = true;
        stored.body.attachments = vec![AttachmentMeta {
            id: "att-1".into(),
            filename: "report.pdf".into(),
            mime: "application/pdf".into(),
            size: 9,
            inline_cid: Some("cid-1".into()),
        }];
        db.put_message(&stored).expect("write");

        let schema: String = db
            .connection()
            .query_row(
                "SELECT COALESCE(group_concat(sql, ''), '') FROM sqlite_master WHERE type = 'table'",
                params![],
                |row| row.get(0),
            )
            .expect("read the schema");
        assert!(
            !schema.to_uppercase().contains("blob"),
            "no column may hold bytes: {schema}"
        );

        let read = db.message(&key(&acc, "m1")).expect("read").expect("stored");
        assert_eq!(read.body.attachments.len(), 1);
        assert_eq!(read.body.attachments[0].id, "att-1");
        assert_eq!(read.body.attachments[0].filename, "report.pdf");
        assert_eq!(read.body.attachments[0].mime, "application/pdf");
        assert_eq!(read.body.attachments[0].size, 9);
        assert_eq!(read.body.attachments[0].inline_cid.as_deref(), Some("cid-1"));
        assert!(read.summary.has_attachment);
    }

    #[test]
    fn deleting_a_message_removes_its_document_and_the_thread_it_left_alone() {
        let Cache { acc, mut db } = cache();
        db.put_message(&message(&acc, "m1", "t1", "sender@example.com", "Gone", "text", &["INBOX"]))
            .expect("write");
        db.put_message(&message(&acc, "m2", "t1", "sender@example.com", "Stays", "text", &["INBOX"]))
            .expect("write");

        assert!(db.delete_message(&key(&acc, "m1")).expect("delete"));
        assert_eq!(fts_rows(&db), 1);
        assert_eq!(db.count_threads(&acc).expect("threads"), 1, "t1 still has m2");
        assert!(db.summary(&key(&acc, "m2")).expect("read").is_some());
        assert_eq!(child_rows(&db, "message_labels", &acc), 1);
        assert!(!db.delete_message(&key(&acc, "m1")).expect("delete again"));

        assert!(db.delete_message(&key(&acc, "m2")).expect("delete"));
        assert_eq!(db.count_threads(&acc).expect("threads"), 0, "an empty thread goes");
        assert_eq!(fts_rows(&db), 0);
    }

    #[test]
    fn deleting_an_account_deletes_only_that_account() {
        let mut db = Db::open_in_memory().expect("in-memory database");
        let one = account("acc-1");
        let two = account("acc-2");
        for who in [&one, &two] {
            db.put_profile(&profile(who, &format!("{}@lucina.test", who.as_str()), None), at(0))
                .expect("profile");
            db.put_folder(&crate::testkit::folder(who, "INBOX", FolderKind::Inbox))
                .expect("folder");
            for index in 0..2 {
                let mut stored = message(
                    who,
                    &format!("remote-{index}"),
                    &format!("thread-{index}"),
                    &format!("sender-{index}@example.com"),
                    &format!("Subject {index}"),
                    &format!("Body {index}"),
                    &["INBOX"],
                );
                stored.body.attachments = vec![attachment("att-1", "file.pdf", 4)];
                db.put_message(&stored).expect("message");
            }
            db.save_draft(&draft(who, "local-1", &["friend@example.com"]), at(0))
                .expect("draft");
            db.put_outbox(
                &NewOutboxEntry {
                    account: who,
                    local_id: "out-1",
                    rfc_message_id: "<out-1@lucina.test>",
                    state: SendState::Queued,
                },
                at(0),
            )
            .expect("outbox");
        }
        assert_eq!(fts_rows(&db), 4);

        assert!(db.delete_account(&one).expect("delete one"));
        assert!(!db.delete_account(&one).expect("delete one again"), "idempotent");

        for table in [
            "folders",
            "labels",
            "threads",
            "messages",
            "contacts",
            "drafts",
            "outbox",
            "sync_state",
        ] {
            assert_eq!(own_rows(&db, table, &one), 0, "{table} must be gone with the account");
        }
        for table in ["message_bodies", "message_labels", "attachments"] {
            assert_eq!(child_rows(&db, table, &one), 0, "{table} must be gone with the message");
            assert_eq!(total_rows(&db, table), 2, "{table} keeps no orphan rows");
        }
        // The other account keeps everything, byte for byte.
        for table in [
            "folders",
            "labels",
            "threads",
            "messages",
            "contacts",
            "drafts",
            "outbox",
            "sync_state",
        ] {
            assert!(own_rows(&db, table, &two) > 0, "{table} must survive for the other account");
        }
        assert_eq!(fts_rows(&db), 2, "only the removed account left the index");
        assert_eq!(db.count_messages(&two).expect("count"), 2);
        assert!(db.message(&key(&two, "remote-0")).expect("read").is_some());
        assert_eq!(db.sync_state(&one).expect("state"), None);
        assert!(db.sync_state(&two).expect("state").is_some());
    }

    #[test]
    fn sync_state_holds_exactly_one_row_per_account() {
        let mut db = Db::open_in_memory().expect("in-memory database");
        let one = account("acc-1");
        let two = account("acc-2");
        for who in [&one, &two] {
            db.put_profile(&profile(who, "someone@lucina.test", None), at(0))
                .expect("first profile");
            db.put_profile(&profile(who, "someone@lucina.test", Some("h1")), at(1))
                .expect("re-listed profile");
        }
        db.commit_cursor(
            &one,
            Some(&SyncCursor {
                history_id: "c-one".into(),
            }),
            true,
            at(2),
        )
        .expect("checkpoint one");

        assert_eq!(own_rows(&db, "sync_state", &one), 1);
        assert_eq!(own_rows(&db, "sync_state", &two), 1);
        assert_eq!(
            db.cursor(&one).expect("cursor"),
            Some(SyncCursor {
                history_id: "c-one".into()
            })
        );
        assert_eq!(
            db.cursor(&two).expect("cursor"),
            None,
            "a checkpoint for one account is never another's"
        );
    }

    #[test]
    fn a_label_change_applied_twice_leaves_one_label_row() {
        let Cache { acc, mut db } = cache();
        db.put_message(&message(
            &acc,
            "m1",
            "t1",
            "sender@example.com",
            "Subject",
            "text",
            &["INBOX"],
        ))
        .expect("write");
        let changes = MessageChanges {
            unread: Some(false),
            starred: Some(true),
            add_labels: vec!["STARRED".into(), "STARRED".into()],
            remove_labels: Vec::new(),
            trash: None,
        };

        assert!(db.apply_label_changes(&key(&acc, "m1"), &changes).expect("apply"));
        assert!(db
            .apply_label_changes(&key(&acc, "m1"), &changes)
            .expect("replay"));
        let read = db.message(&key(&acc, "m1")).expect("read").expect("stored");
        assert_eq!(
            read.label_ids.iter().filter(|label| *label == "STARRED").count(),
            1
        );
        assert!(read.summary.starred);
        assert!(!read.summary.unread);
        assert_eq!(db.unread_count(&acc).expect("unread"), 0);
        assert_eq!(child_rows(&db, "message_labels", &acc), 2, "INBOX and STARRED");
    }

    #[test]
    fn a_change_for_an_unknown_message_is_counted_as_skipped() {
        let Cache { acc, mut db } = cache();
        let counts = db
            .apply_changes(&[
                crate::testkit::removed(&acc, "ghost"),
                crate::testkit::relabeled(
                    &acc,
                    "ghost",
                    MessageChanges {
                        starred: Some(true),
                        ..Default::default()
                    },
                ),
            ])
            .expect("apply");
        assert_eq!(
            counts,
            AppliedCounts {
                upserted: 0,
                deleted: 0,
                label_changes: 0,
                label_changes_skipped: 1,
            }
        );
    }

    #[test]
    fn moving_to_trash_and_back_leaves_the_folder_consistent() {
        let Cache { acc, mut db } = cache();
        db.put_message(&message(
            &acc,
            "m1",
            "t1",
            "sender@example.com",
            "Subject",
            "text",
            &["INBOX"],
        ))
        .expect("write");

        db.apply_label_changes(
            &key(&acc, "m1"),
            &MessageChanges {
                trash: Some(true),
                ..Default::default()
            },
        )
        .expect("trash");
        assert_eq!(
            db.summary(&key(&acc, "m1")).expect("read").expect("m1").folder,
            FolderKind::Trash
        );
        assert_eq!(db.folder_summaries(&acc, FolderKind::Inbox, 10).expect("inbox").len(), 0);

        db.apply_label_changes(
            &key(&acc, "m1"),
            &MessageChanges {
                trash: Some(false),
                ..Default::default()
            },
        )
        .expect("restore");
        assert_eq!(
            db.summary(&key(&acc, "m1")).expect("read").expect("m1").folder,
            FolderKind::Inbox
        );
        assert_eq!(db.folder_summaries(&acc, FolderKind::Inbox, 10).expect("inbox").len(), 1);
    }

    #[test]
    fn drafts_round_trip_and_an_update_replaces_the_previous_copy() {
        let Cache { acc, mut db } = cache();
        let mut first = draft(&acc, "local-1", &["a@example.com", "b@example.com"]);
        first.cc = vec!["c@example.com".into()];
        first.references = vec!["<r1@lucina.test>".into(), "<r2@lucina.test>".into()];
        db.save_draft(&first, at(1)).expect("draft");
        db.save_draft(&first, at(2)).expect("replayed save");

        let saved = db.draft(&acc, "local-1").expect("read").expect("draft");
        assert_eq!(saved.to, first.to);
        assert_eq!(saved.cc, vec!["c@example.com".to_string()]);
        assert_eq!(saved.bcc, Vec::<String>::new());
        assert_eq!(saved.references, first.references);
        assert_eq!(saved.remote_id.as_deref(), Some("DRAFT-local-1"));
        assert_eq!(saved.plain, "unfinished text");
        assert_eq!(db.drafts(&acc).expect("list").len(), 1);
        assert_eq!(
            db.search_contacts(&acc, "a@example", 5)
                .expect("contacts")
                .contacts
                .iter()
                .map(|contact| contact.email.clone())
                .collect::<Vec<String>>(),
            vec!["a@example.com".to_string()],
            "typed recipients become completion candidates"
        );

        let mut edited = saved.clone();
        edited.subject = "Second subject".into();
        db.save_draft(&edited, at(3)).expect("edit");
        let drafts = db.drafts(&acc).expect("list");
        assert_eq!(drafts.len(), 1, "the same local id is the same draft");
        assert_eq!(drafts[0].subject, "Second subject");
        assert!(db.delete_draft(&acc, "local-1").expect("delete"));
        assert!(!db.delete_draft(&acc, "local-1").expect("delete again"));
    }

    #[test]
    fn an_outbox_row_carries_its_state_and_its_attempt_count() {
        let Cache { acc, mut db } = cache();
        let entry = NewOutboxEntry {
            account: &acc,
            local_id: "out-1",
            rfc_message_id: "<out-1@lucina.test>",
            state: SendState::Queued,
        };
        db.put_outbox(&entry, at(1)).expect("queue");
        db.put_outbox(&entry, at(2)).expect("replayed queue");

        assert!(db.set_outbox_state(&acc, "out-1", SendState::DeliveryUnknown, Some("timeout"), at(3)).expect("state"));
        let rows = db.outbox(&acc).expect("list");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].account, acc, "a read row knows its account");
        assert_eq!(rows[0].state, SendState::DeliveryUnknown);
        assert_eq!(rows[0].attempts, 1);
        assert_eq!(rows[0].last_error.as_deref(), Some("timeout"));
        assert_eq!(rows[0].updated_at, at(3));
        assert!(
            !db.set_outbox_state(&acc, "missing", SendState::Sent, None, at(4))
                .expect("unknown row"),
            "no row is invented for a lost id"
        );
    }

    #[test]
    fn contacts_are_observed_from_mail_and_an_empty_name_keeps_the_known_one() {
        let Cache { acc, mut db } = cache();
        let mut known = message(
            &acc,
            "m1",
            "t1",
            "GitHub@Acme.TEST",
            "Subject",
            "text",
            &["INBOX"],
        );
        known.summary.from_name = "GitHub".into();
        db.put_message(&known).expect("write");

        let hits = db.search_contacts(&acc, "github", 5).expect("contacts");
        assert_eq!(hits.contacts.len(), 1);
        assert_eq!(hits.contacts[0].email, "github@acme.test", "the address is keyed lower-cased");
        assert_eq!(hits.contacts[0].name.as_deref(), Some("GitHub"));

        let mut anonymous = message(&acc, "m2", "t2", "github@acme.test", "Later", "text", &["INBOX"]);
        anonymous.summary.from_name = String::new();
        db.put_message(&anonymous).expect("write without a name");

        let hits = db.search_contacts(&acc, "github", 5).expect("contacts");
        assert_eq!(
            hits.contacts[0].name.as_deref(),
            Some("GitHub"),
            "an empty name must not erase a known one"
        );
        assert_eq!(db.search_contacts(&acc, "zz", 5).expect("contacts").contacts.len(), 0);
    }

    #[test]
    fn typed_wildcards_in_a_contact_query_stay_characters() {
        let Cache { acc, mut db } = cache();
        for email in ["alice@example.com", "bob@example.com"] {
            db.put_message(&message(&acc, email, "t1", email, "Subject", "text", &["INBOX"]))
                .expect("write");
        }
        assert_eq!(db.search_contacts(&acc, "100%", 5).expect("percent").contacts.len(), 0);
        assert_eq!(db.search_contacts(&acc, "_", 5).expect("underscore").contacts.len(), 0);
        let all = db.search_contacts(&acc, "@", 1).expect("limit");
        assert_eq!(all.contacts.len(), 1);
        assert!(all.has_more, "a truncated list says so");
    }

    #[test]
    fn summaries_come_back_newest_first_and_unread_is_counted() {
        let Cache { acc, mut db } = cache();
        for (remote_id, seconds, unread) in [("m1", 100i64, true), ("m2", 300, false), ("m3", 200, true)] {
            let mut stored = message(
                &acc,
                remote_id,
                &format!("t-{remote_id}"),
                "sender@example.com",
                &format!("Subject {remote_id}"),
                "text",
                &["INBOX"],
            );
            stored.summary.internal_date = at(seconds);
            stored.summary.unread = unread;
            db.put_message(&stored).expect("write");
        }

        let listed = db.summaries(&acc, 10).expect("list");
        assert_eq!(ids(&listed), vec!["m1".to_string(), "m2".to_string(), "m3".to_string()]);
        assert_eq!(
            listed.iter().map(|s| s.internal_date.timestamp()).collect::<Vec<i64>>(),
            vec![300, 200, 100]
        );
        assert_eq!(db.unread_count(&acc).expect("unread"), 2);
        assert_eq!(db.summaries(&acc, 2).expect("limited").len(), 2);
    }
}

