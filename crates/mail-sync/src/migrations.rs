//! The schema, as an ordered list of forward-only migrations.
//!
//! Every table that holds provider content is keyed by `account_id`, so a query
//! cannot accidentally cross an account boundary, and `ON DELETE CASCADE` from
//! `accounts` is the only account wipe in the crate.

/// Highest applied version. Bump only by appending to [`MIGRATIONS`].
pub const CURRENT: u32 = 5;

pub struct Migration {
    pub version: u32,
    pub sql: &'static str,
}

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: r#"
CREATE TABLE accounts (
    account_id TEXT PRIMARY KEY CHECK (length(account_id) > 0),
    email TEXT NOT NULL CHECK (length(email) > 0),
    display_name TEXT NOT NULL DEFAULT '',
    profile_history_id TEXT,
    added_at_ms INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE account_settings (
    account_id TEXT NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY (account_id, key)
);
CREATE TABLE folders (
    account_id TEXT NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    remote_id TEXT NOT NULL CHECK (length(remote_id) > 0),
    name TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL,
    unread INTEGER NOT NULL DEFAULT 0 CHECK (unread >= 0),
    PRIMARY KEY (account_id, remote_id)
);
CREATE TABLE labels (
    account_id TEXT NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    label_id TEXT NOT NULL CHECK (length(label_id) > 0),
    name TEXT NOT NULL,
    PRIMARY KEY (account_id, label_id)
);
"#,
    },
    Migration {
        version: 2,
        sql: r#"
CREATE TABLE threads (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    remote_id TEXT NOT NULL CHECK (length(remote_id) > 0),
    latest_at_ms INTEGER NOT NULL DEFAULT 0,
    UNIQUE (account_id, remote_id)
);
CREATE TABLE messages (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    remote_id TEXT NOT NULL CHECK (length(remote_id) > 0),
    thread_id INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    from_name TEXT NOT NULL DEFAULT '',
    from_email TEXT NOT NULL DEFAULT '',
    subject TEXT NOT NULL DEFAULT '',
    preview TEXT NOT NULL DEFAULT '',
    recipients TEXT NOT NULL DEFAULT '',
    internal_date_ms INTEGER NOT NULL,
    unread INTEGER NOT NULL DEFAULT 1 CHECK (unread IN (0, 1)),
    starred INTEGER NOT NULL DEFAULT 0 CHECK (starred IN (0, 1)),
    has_attachment INTEGER NOT NULL DEFAULT 0 CHECK (has_attachment IN (0, 1)),
    folder TEXT NOT NULL,
    rfc_message_id TEXT,
    UNIQUE (account_id, remote_id)
);
CREATE INDEX messages_account_date ON messages (account_id, internal_date_ms DESC);
CREATE INDEX messages_account_unread ON messages (account_id, unread);
CREATE TABLE message_bodies (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    plain TEXT NOT NULL DEFAULT '',
    sanitized_html TEXT
);
CREATE TABLE message_labels (
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    label_id TEXT NOT NULL,
    PRIMARY KEY (message_id, label_id)
);
CREATE INDEX message_labels_label ON message_labels (label_id);
CREATE TABLE attachments (
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    attachment_id TEXT NOT NULL,
    filename TEXT NOT NULL DEFAULT '',
    mime TEXT NOT NULL DEFAULT '',
    size_bytes INTEGER NOT NULL DEFAULT 0 CHECK (size_bytes >= 0),
    inline_cid TEXT,
    PRIMARY KEY (message_id, attachment_id)
);
"#,
    },
    Migration {
        version: 3,
        sql: r#"
CREATE VIRTUAL TABLE messages_fts USING fts5 (
    subject,
    sender,
    recipients,
    plain
);
"#,
    },
    Migration {
        version: 4,
        sql: r#"
CREATE TABLE contacts (
    account_id TEXT NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    email TEXT NOT NULL CHECK (length(email) > 0),
    name TEXT NOT NULL DEFAULT '',
    last_seen_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, email)
);
CREATE TABLE drafts (
    account_id TEXT NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    local_id TEXT NOT NULL CHECK (length(local_id) > 0),
    remote_id TEXT,
    to_emails TEXT NOT NULL DEFAULT '',
    cc_emails TEXT NOT NULL DEFAULT '',
    bcc_emails TEXT NOT NULL DEFAULT '',
    subject TEXT NOT NULL DEFAULT '',
    plain TEXT NOT NULL DEFAULT '',
    in_reply_to TEXT,
    message_refs TEXT NOT NULL DEFAULT '',
    thread_remote_id TEXT,
    updated_at_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, local_id)
);
CREATE TABLE outbox (
    account_id TEXT NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    local_id TEXT NOT NULL,
    rfc_message_id TEXT NOT NULL,
    send_state TEXT NOT NULL CHECK (send_state IN
        ('draft', 'queued', 'sending', 'sent', 'failed', 'delivery_unknown')),
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    updated_at_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, local_id)
);
CREATE TABLE pending_operations (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    target TEXT NOT NULL DEFAULT '',
    payload TEXT NOT NULL DEFAULT '',
    next_at_ms INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX pending_operation_due ON pending_operations (account_id, next_at_ms);
CREATE TABLE sync_state (
    account_id TEXT PRIMARY KEY REFERENCES accounts(account_id) ON DELETE CASCADE,
    cursor TEXT,
    initial_complete INTEGER NOT NULL DEFAULT 0 CHECK (initial_complete IN (0, 1)),
    last_sync_at_ms INTEGER NOT NULL DEFAULT 0,
    last_error TEXT
);
"#,
    },
    Migration {
        version: 5,
        sql: r#"
CREATE TABLE ai_summaries (
    account_id TEXT NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    message_id TEXT NOT NULL,
    body_hash TEXT NOT NULL,
    model_id TEXT NOT NULL,
    summary TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, message_id, body_hash, model_id)
);
CREATE TABLE user_preferences (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#,
    },
];
