//! The local SQLite cache and the sync scheduler for LucinaMail — contracts C02
//! and C06.
//!
//! Two halves belong together here: the cache is only correct if the writer knows
//! that a body, its labels and its message commit as one unit, and the scheduler is
//! only correct if it advances a checkpoint after the cache has taken every page.
//!
//! # What the schema guarantees
//!
//! * `rusqlite` with the `bundled` feature, so FTS5 is compiled in. On open the
//!   connection asks for WAL, `foreign_keys = ON` and a 5 second busy timeout, and
//!   each setting is read back — a pragma that SQLite refused is an error, not a
//!   silent downgrade.
//! * Migrations are forward-only and recorded in `schema_migrations`. A file from a
//!   newer schema is refused rather than rewritten to an older shape.
//! * Every stored row is keyed by account, so an account's rows can be removed
//!   without touching another account's.
//! * Upserts are idempotent: a replayed page produces the same rows.
//! * FTS5 indexes subject, sender, recipients and plain text. HTML is never
//!   indexed, so markup cannot create a hit.
//! * `attachments` holds metadata only. Body bytes have no home in this schema; the
//!   transport that moves them is outside this crate.
//!
//! # What the scheduler guarantees
//!
//! * The interval is a pure function of mode, connectivity and the last outcome:
//!   manual has no timer, active is 45 seconds, background 5 minutes, battery 15
//!   minutes, offline issues no request. See [`next_request`]. LucinaMail polls;
//!   there is no push channel in this contract.
//! * A first pass stops at 50 messages so the list can render, and a full pass is
//!   capped at 200. Both are configurable through [`SyncLimits`].
//! * The stored checkpoint advances only after every page of a pass has been
//!   applied. A failure mid-pass leaves the previous checkpoint in place.
//! * An expired checkpoint reports [`SyncOutcome::Reconcile`] and clears the
//!   checkpoint only. It cannot delete a draft, an outbox row or a cached message,
//!   because the code path offers no such operation.
//!
//! # Storage is not encrypted
//!
//! The database file is plaintext. Caching remote mail without a secret on the same
//! disk is deliberate; at-rest encryption (SQLCipher or an OS keystore) is a later
//! contract, not a flag on this one.
//!
//! # Workspace
//!
//! The lead attaches this crate to the root workspace. A lane may not edit the root
//! manifest, so this crate builds standalone and its `Cargo.toml` carries no
//! `[workspace]` table.

#![forbid(unsafe_code)]

pub mod db;
pub mod error;
pub mod migrations;
pub mod schedule;
pub mod search;
pub mod store;
pub mod sync;

#[cfg(test)]
mod testkit;

pub use db::Db;
pub use error::{StorageError, SyncError};
pub use migrations::{Migration, CURRENT as SCHEMA_VERSION, MIGRATIONS};
pub use schedule::{
    next_request, ACTIVE_SECONDS, BACKGROUND_SECONDS, BATTERY_SECONDS, Connectivity, LastRun,
    NextRequest, RATE_LIMIT_CEILING_SECONDS, SyncMode,
};
pub use search::{FTS_COLUMNS, fts_columns, fts_escape};
pub use store::{
    AppliedCounts, Contact, ContactHits, MessageFilter, NewOutboxEntry, OutboxEntry,
    PreservedCounts, SyncState,
};
pub use sync::{
    ReconcileReason, ReconcileReport, SyncLimits, SyncOutcome, SyncStats, initial_sync,
    run_once, sync_history,
};
