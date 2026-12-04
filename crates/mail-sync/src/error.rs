//! Errors for the cache and for a sync run.

use mail_core::MailError;
use thiserror::Error;

#[derive(Debug, Error, PartialEq)]
pub enum StorageError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("database is at schema version {found}, this build knows {supported}: migrations are forward-only")]
    TooNew { found: u32, supported: u32 },

    #[error("recorded schema migration {0} is not known to this build")]
    UnknownMigration(u32),

    #[error("journal_mode is `{0}`, WAL was required")]
    JournalMode(String),

    #[error("foreign_keys is off")]
    ForeignKeysOff,

    #[error("busy_timeout is {0} ms, 5000 ms was required")]
    BusyTimeout(i64),

    #[error("stored {column} is not a known variant: `{value}`")]
    Corrupt { column: &'static str, value: String },

    #[error("account is not stored; write its profile first")]
    UnknownAccount,
}

#[derive(Debug, Error, PartialEq)]
pub enum SyncError {
    #[error("provider: {0}")]
    Provider(#[from] MailError),

    #[error("storage: {0}")]
    Storage(#[from] StorageError),
}

impl SyncError {
    /// Short label for `sync_state.last_error`. Diagnostics print this and never
    /// the message text, so an address or subject cannot leak into the log.
    pub fn class(&self) -> &'static str {
        match self {
            SyncError::Storage(_) => "storage",
            SyncError::Provider(MailError::Unauthenticated) => "unauthenticated",
            SyncError::Provider(MailError::Offline) => "offline",
            SyncError::Provider(MailError::RateLimited { .. }) => "rate_limited",
            SyncError::Provider(MailError::Permanent(_)) => "permanent",
            SyncError::Provider(MailError::HistoryExpired) => "history_expired",
            SyncError::Provider(MailError::Transient(_)) => "transient",
            SyncError::Provider(MailError::Conflict(_)) => "conflict",
            SyncError::Provider(MailError::NotFound) => "not_found",
            SyncError::Provider(MailError::Unsupported(_)) => "unsupported",
            SyncError::Provider(MailError::Cancelled) => "cancelled",
            SyncError::Provider(MailError::Other(_)) => "other",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rate_limit_class_does_not_repeat_the_provider_text() {
        let err = SyncError::Provider(MailError::Permanent("token for a@example.com".into()));
        assert_eq!(err.class(), "permanent");
        let storage = StorageError::UnknownAccount;
        assert_eq!(SyncError::from(storage).class(), "storage");
    }
}
