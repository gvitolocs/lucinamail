//! The sync engine: a first pass that stops at a UI-sized batch, and an
//! incremental pass that walks history. Both are ordinary `async fn` calls.
//!
//! Nothing here schedules anything and nothing here deletes an account. The
//! engine only writes what the provider reported, so a reconcile cannot take a
//! draft or an outbox row with it: the code path does not offer a wipe.

use crate::db::Db;
use crate::error::{StorageError, SyncError};
use crate::schedule::{Connectivity, LastRun, SyncMode, next_request};
use crate::store::{PreservedCounts, SyncState};
use chrono::{DateTime, Utc};
use mail_core::{AccountId, Folder, MailError, MailProvider, SyncBatch, SyncCursor};
use std::fmt;

/// Caps for one call. The first batch is small so a list can render; a full pass
/// is bounded so one tick cannot pin the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncLimits {
    pub first_batch: usize,
    pub full_pass: usize,
}

impl Default for SyncLimits {
    fn default() -> Self {
        SyncLimits {
            first_batch: 50,
            full_pass: 200,
        }
    }
}

impl SyncLimits {
    pub fn new(first_batch: usize, full_pass: usize) -> SyncLimits {
        SyncLimits {
            first_batch: first_batch.max(1),
            full_pass: full_pass.max(first_batch.max(1)),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncStats {
    pub pages: usize,
    pub upserted: u64,
    pub deleted: u64,
    pub label_changes: u64,
    pub label_changes_skipped: u64,
    /// The provider had more to give when this call stopped.
    pub more: bool,
    /// The checkpoint now on record. `None` while a pass is unfinished.
    pub cursor: Option<SyncCursor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconcileReason {
    /// The provider no longer accepts the stored checkpoint.
    CheckpointExpired,
    /// Nothing was ever committed, so a full pass is required.
    NoCheckpoint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileReport {
    pub reason: ReconcileReason,
    /// The checkpoint that is no longer usable.
    pub lost_cursor: Option<SyncCursor>,
    /// What the reconcile left in place, counted.
    pub preserved: PreservedCounts,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOutcome {
    Applied(SyncStats),
    Reconcile(ReconcileReport),
    Offline,
}

impl fmt::Display for SyncOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncOutcome::Applied(stats) => write!(
                f,
                "applied {} pages, {} upserts, {} deletes, {} label changes, more: {}",
                stats.pages, stats.upserted, stats.deleted, stats.label_changes, stats.more
            ),
            SyncOutcome::Reconcile(report) => {
                write!(f, "reconcile needed: {:?}", report.reason)
            }
            SyncOutcome::Offline => write!(f, "offline: no request issued"),
        }
    }
}

/// Fetch once, if the mode and the connection allow it, and record the result on
/// the account's `sync_state` row.
pub async fn run_once(
    account: &AccountId,
    provider: &dyn MailProvider,
    db: &mut Db,
    mode: SyncMode,
    connectivity: Connectivity,
    at: DateTime<Utc>,
    limits: SyncLimits,
) -> Result<SyncOutcome, SyncError> {
    let state = db.sync_state(account)?;
    let last = LastRun::from_class(state.as_ref().and_then(|state| state.last_error.as_deref()));
    if !next_request(mode, connectivity, last).request {
        return Ok(SyncOutcome::Offline);
    }
    let resumable = state
        .as_ref()
        .is_some_and(|state: &SyncState| state.initial_complete && state.cursor.is_some());
    let result = if resumable {
        sync_history(account, provider, db, at).await
    } else {
        initial_sync(account, provider, db, at, limits).await
    };
    match &result {
        Ok(SyncOutcome::Applied(_)) => db.record_outcome(account, None, at)?,
        Ok(SyncOutcome::Reconcile(_) | SyncOutcome::Offline) => {}
        Err(error) => db.record_outcome(account, Some(error.class()), at)?,
    }
    result
}

/// Profile, folders, then the newest pages, capped so a UI can show mail before
/// the whole mailbox has landed.
///
/// The checkpoint that existed before the listing — the one the profile carried —
/// is what gets committed, and only once every page of the pass has been applied.
/// Re-listing after a stopped pass replays records; the store's upserts make that
/// harmless, and a replay is cheaper than a hole.
pub async fn initial_sync(
    account: &AccountId,
    provider: &dyn MailProvider,
    db: &mut Db,
    at: DateTime<Utc>,
    limits: SyncLimits,
) -> Result<SyncOutcome, SyncError> {
    let profile = provider.profile().await?;
    db.put_profile(&profile, at)?;
    let folders: Vec<Folder> = provider.list_folders().await?;
    for folder in &folders {
        db.put_folder(folder)?;
    }
    let baseline = profile
        .history_id
        .map(|history_id| SyncCursor { history_id });

    let cap = if db.count_messages(account)? == 0 {
        limits.first_batch
    } else {
        limits.full_pass
    }
    .max(1);

    let mut stats = SyncStats::default();
    let mut cursor: Option<SyncCursor> = None;
    loop {
        let batch: SyncBatch = provider.sync(cursor.clone()).await?;
        apply_page(db, &batch, &mut stats)?;
        if let Some(next) = batch.next_cursor {
            cursor = Some(next);
        }
        if !batch.more {
            break;
        }
        if stats.upserted as usize >= cap {
            stats.more = true;
            // No checkpoint yet: the pass is unfinished.
            return Ok(SyncOutcome::Applied(stats));
        }
    }
    let committed = baseline.or_else(|| cursor.clone());
    db.commit_cursor(account, committed.as_ref(), true, at)?;
    stats.cursor = committed;
    Ok(SyncOutcome::Applied(stats))
}

/// Walk history from the stored checkpoint: new mail, deletions, label changes.
pub async fn sync_history(
    account: &AccountId,
    provider: &dyn MailProvider,
    db: &mut Db,
    at: DateTime<Utc>,
) -> Result<SyncOutcome, SyncError> {
    let state = db.sync_state(account)?;
    let start = state
        .as_ref()
        .and_then(|state| state.cursor.clone())
        .map(|cursor| (cursor, state.as_ref().is_some_and(|state| state.initial_complete)));
    let Some((start, initial_complete)) = start else {
        return Ok(SyncOutcome::Reconcile(reconcile(
            db,
            account,
            ReconcileReason::NoCheckpoint,
            None,
        )?));
    };

    let mut cursor = start.clone();
    let mut stats = SyncStats::default();
    loop {
        let batch = match provider.sync(Some(cursor.clone())).await {
            Ok(batch) => batch,
            Err(MailError::HistoryExpired) => {
                // The checkpoint is dead; the cached mail is not. Only the
                // checkpoint is dropped, so the next pass is a full one.
                db.invalidate_checkpoint(account, "history_expired", at)?;
                return Ok(SyncOutcome::Reconcile(reconcile(
                    db,
                    account,
                    ReconcileReason::CheckpointExpired,
                    Some(start),
                )?));
            }
            Err(other) => return Err(other.into()),
        };
        apply_page(db, &batch, &mut stats)?;
        if let Some(next) = batch.next_cursor {
            cursor = next;
        }
        if !batch.more {
            break;
        }
    }
    db.commit_cursor(account, Some(&cursor), initial_complete, at)?;
    stats.cursor = Some(cursor);
    Ok(SyncOutcome::Applied(stats))
}

/// One page lands through the store; only the caller advances the checkpoint,
/// and only after the last page has been applied.
fn apply_page(db: &mut Db, batch: &SyncBatch, stats: &mut SyncStats) -> Result<(), StorageError> {
    let counts = db.apply_changes(&batch.changes)?;
    stats.pages += 1;
    stats.upserted += counts.upserted;
    stats.deleted += counts.deleted;
    stats.label_changes += counts.label_changes;
    stats.label_changes_skipped += counts.label_changes_skipped;
    Ok(())
}

fn reconcile(
    db: &Db,
    account: &AccountId,
    reason: ReconcileReason,
    lost_cursor: Option<SyncCursor>,
) -> Result<ReconcileReport, StorageError> {
    Ok(ReconcileReport {
        reason,
        lost_cursor,
        preserved: db.preserved_counts(account)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::ACTIVE_SECONDS;
    use crate::testkit::{
        account, at, batch, draft, folder, inserted, key, message, profile, relabeled, removed,
        upsert_page, FakeProvider, Fault, block_on,
    };
    use mail_core::{FolderKind, MessageChanges, SendState};
    use std::time::Duration;

    fn acc() -> AccountId {
        account("acc-1")
    }

    fn provider_with(
        acc: &AccountId,
        history: Option<&str>,
        pages: Vec<Result<SyncBatch, Fault>>,
    ) -> FakeProvider {
        FakeProvider::new(
            profile(acc, "someone@lucina.test", history),
            vec![folder(acc, "INBOX", FolderKind::Inbox)],
            pages,
        )
    }

    fn outcome(result: Result<SyncOutcome, SyncError>) -> SyncOutcome {
        result.expect("sync must not fail")
    }

    fn stored(stats: &SyncStats) -> Option<String> {
        stats.cursor.as_ref().map(|cursor| cursor.history_id.clone())
    }

    #[test]
    fn the_default_caps_are_a_fifty_message_batch_and_a_two_hundred_pass() {
        let limits = SyncLimits::default();
        assert_eq!(limits.first_batch, 50);
        assert_eq!(limits.full_pass, 200);
    }

    #[test]
    fn the_first_batch_stops_at_fifty_messages_and_records_no_checkpoint() {
        let acc = acc();
        let mut db = Db::open_in_memory().expect("in-memory database");
        let pages = (1..=4)
            .map(|page| {
                Ok(batch(
                    upsert_page(&acc, (page - 1) * 20, 20),
                    Some(&format!("page-{page}")),
                    true,
                ))
            })
            .collect();
        let provider = provider_with(&acc, Some("pre-list"), pages);

        let SyncOutcome::Applied(stats) =
            outcome(block_on(initial_sync(&acc, &provider, &mut db, at(0), SyncLimits::default())))
        else {
            panic!("a first pass applies what it fetched");
        };

        assert_eq!(stats.pages, 3, "three pages of 20 pass 50");
        assert_eq!(stats.upserted, 60);
        assert!(stats.more, "the provider had more to give");
        assert_eq!(stored(&stats), None);
        assert_eq!(db.cursor(&acc).expect("cursor"), None, "an unfinished pass has no checkpoint");
        assert_eq!(db.count_messages(&acc).expect("count"), 60);
        assert_eq!(provider.calls(), 5, "profile, folders and three pages");
    }

    #[test]
    fn a_resumed_pass_uses_the_full_pass_cap_and_finishes() {
        let acc = acc();
        let mut db = Db::open_in_memory().expect("in-memory database");
        let first = vec![
            Ok(batch(upsert_page(&acc, 0, 20), Some("page-1"), true)),
            Ok(batch(upsert_page(&acc, 20, 20), Some("page-2"), true)),
            Ok(batch(upsert_page(&acc, 40, 20), Some("page-3"), true)),
        ];
        let provider = provider_with(&acc, Some("pre-list"), first);
        let stopped = block_on(initial_sync(
            &acc,
            &provider,
            &mut db,
            at(0),
            SyncLimits::default(),
        ))
        .expect("first pass");
        assert!(matches!(&stopped, SyncOutcome::Applied(stats) if stats.more));

        let provider = provider_with(
            &acc,
            Some("pre-list"),
            vec![Ok(batch(upsert_page(&acc, 60, 30), Some("page-4"), false))],
        );
        let SyncOutcome::Applied(stats) =
            outcome(block_on(initial_sync(&acc, &provider, &mut db, at(1), SyncLimits::default())))
        else {
            panic!("the resumed pass applies its pages");
        };
        assert_eq!(stats.upserted, 30);
        assert!(!stats.more);
        assert_eq!(db.count_messages(&acc).expect("count"), 90);
        let state = db.sync_state(&acc).expect("state").expect("one row per account");
        assert!(state.initial_complete);
        assert_eq!(state.cursor.map(|cursor| cursor.history_id), Some("pre-list".into()));
    }

    #[test]
    fn the_first_batch_cap_is_configurable() {
        let acc = acc();
        let mut db = Db::open_in_memory().expect("in-memory database");
        let pages = vec![
            Ok(batch(upsert_page(&acc, 0, 4), Some("page-1"), true)),
            Ok(batch(upsert_page(&acc, 4, 4), Some("page-2"), true)),
        ];
        let provider = provider_with(&acc, Some("pre-list"), pages);
        let SyncOutcome::Applied(stats) = outcome(block_on(initial_sync(
            &acc,
            &provider,
            &mut db,
            at(0),
            SyncLimits::new(5, 200),
        ))) else {
            panic!("the pass applies its pages");
        };
        assert_eq!(stats.pages, 2, "the second page is the one that crosses 5");
        assert!(stats.more);
        assert_eq!(db.cursor(&acc).expect("cursor"), None);
    }

    #[test]
    fn a_finished_pass_commits_the_checkpoint_that_existed_before_listing() {
        let acc = acc();
        let mut db = Db::open_in_memory().expect("in-memory database");
        let provider = provider_with(
            &acc,
            Some("before-listing"),
            vec![Ok(batch(upsert_page(&acc, 0, 3), Some("last-page"), false))],
        );
        let SyncOutcome::Applied(stats) =
            outcome(block_on(initial_sync(&acc, &provider, &mut db, at(7), SyncLimits::default())))
        else {
            panic!("a small mailbox fits one page");
        };
        // Listing moved the provider's own marker forward; resuming from a
        // checkpoint taken before the listing cannot miss what the pass stored.
        assert_eq!(stored(&stats).as_deref(), Some("before-listing"));
        let state = db.sync_state(&acc).expect("state").expect("one row per account");
        assert_eq!(
            state.cursor.map(|cursor| cursor.history_id),
            Some("before-listing".into())
        );
        assert_eq!(state.last_sync_at, at(7));
        assert_eq!(state.last_error, None);
        assert!(state.initial_complete);
    }

    #[test]
    fn a_profile_without_a_checkpoint_falls_back_to_the_last_page() {
        let acc = acc();
        let mut db = Db::open_in_memory().expect("in-memory database");
        let provider = provider_with(
            &acc,
            None,
            vec![
                Ok(batch(upsert_page(&acc, 0, 2), Some("page-1"), true)),
                Ok(batch(upsert_page(&acc, 2, 2), Some("page-2"), false)),
            ],
        );
        let SyncOutcome::Applied(stats) =
            outcome(block_on(initial_sync(&acc, &provider, &mut db, at(0), SyncLimits::default())))
        else {
            panic!("a small mailbox fits two pages");
        };
        assert_eq!(stored(&stats).as_deref(), Some("page-2"));
    }

    #[test]
    fn the_cursor_advances_only_after_every_page_succeeded() {
        let acc = acc();
        let mut db = Db::open_in_memory().expect("in-memory database");
        db.put_profile(&profile(&acc, "someone@lucina.test", None), at(0))
            .expect("profile");
        db.commit_cursor(
            &acc,
            Some(&SyncCursor {
                history_id: "old".into(),
            }),
            true,
            at(0),
        )
        .expect("checkpoint");

        let provider = provider_with(
            &acc,
            None,
            vec![
                Ok(batch(upsert_page(&acc, 0, 3), Some("page-1"), true)),
                Err(Fault::Transient("socket reset")),
            ],
        );
        let error = block_on(initial_sync(&acc, &provider, &mut db, at(0), SyncLimits::default()))
            .expect_err("a failed page fails the pass");
        assert_eq!(error.class(), "transient");

        assert_eq!(
            db.cursor(&acc).expect("cursor"),
            Some(SyncCursor {
                history_id: "old".into()
            }),
            "the old checkpoint survives a partial pass"
        );
        assert_eq!(db.count_messages(&acc).expect("count"), 3, "pages already applied stay");
    }

    #[test]
    fn an_incremental_pass_applies_new_deleted_and_label_changes() {
        let acc = acc();
        let mut db = Db::open_in_memory().expect("in-memory database");
        db.put_profile(&profile(&acc, "someone@lucina.test", None), at(0))
            .expect("profile");
        db.commit_cursor(
            &acc,
            Some(&SyncCursor {
                history_id: "c0".into(),
            }),
            true,
            at(0),
        )
        .expect("checkpoint");
        for remote_id in ["m1", "m2"] {
            db.put_message(&message(
                &acc,
                remote_id,
                &format!("thread-{remote_id}"),
                "sender@example.com",
                &format!("Subject {remote_id}"),
                "plain text",
                &["INBOX"],
            ))
            .expect("seed message");
        }

        let fresh = message(
            &acc,
            "m3",
            "thread-m3",
            "arrivals@example.com",
            "A new subject",
            "newly arrived",
            &["INBOX"],
        );
        let changes = MessageChanges {
            unread: Some(false),
            starred: Some(true),
            add_labels: vec!["STARRED".into()],
            remove_labels: Vec::new(),
            trash: None,
        };
        let page = batch(
            vec![
                inserted(fresh.clone()),
                removed(&acc, "m1"),
                relabeled(&acc, "m2", changes),
            ],
            Some("c1"),
            false,
        );
        let provider = provider_with(&acc, None, vec![Ok(page)]);
        let SyncOutcome::Applied(stats) =
            outcome(block_on(sync_history(&acc, &provider, &mut db, at(9))))
        else {
            panic!("history applies what it fetched");
        };

        assert_eq!(
            provider.cursors(),
            vec![Some(SyncCursor {
                history_id: "c0".into()
            })],
            "the pass starts from the stored checkpoint"
        );
        assert_eq!(
            stats,
            SyncStats {
                pages: 1,
                upserted: 1,
                deleted: 1,
                label_changes: 1,
                label_changes_skipped: 0,
                more: false,
                cursor: Some(SyncCursor {
                    history_id: "c1".into()
                }),
            }
        );
        assert_eq!(db.summary(&key(&acc, "m1")).expect("read"), None);
        let updated = db.message(&key(&acc, "m2")).expect("read").expect("m2");
        assert!(!updated.summary.unread);
        assert!(updated.summary.starred);
        assert!(
            updated.label_ids.iter().any(|label| label == "STARRED"),
            "labels: {:?}",
            updated.label_ids
        );
        assert!(db.summary(&key(&acc, "m3")).expect("read").is_some());
    }

    #[test]
    fn a_replayed_history_record_changes_nothing() {
        let acc = acc();
        let mut db = Db::open_in_memory().expect("in-memory database");
        db.put_profile(&profile(&acc, "someone@lucina.test", None), at(0))
            .expect("profile");
        db.commit_cursor(
            &acc,
            Some(&SyncCursor {
                history_id: "c0".into(),
            }),
            true,
            at(0),
        )
        .expect("checkpoint");

        let replay = |db: &mut Db| {
            let page = batch(upsert_page(&acc, 0, 3), Some("c1"), false);
            let provider = provider_with(&acc, None, vec![Ok(page)]);
            match outcome(block_on(sync_history(&acc, &provider, db, at(1)))) {
                SyncOutcome::Applied(stats) => stats.upserted,
                other => panic!("expected applied, got {other:?}"),
            }
        };

        assert_eq!(replay(&mut db), 3);
        assert_eq!(replay(&mut db), 3);
        assert_eq!(db.count_messages(&acc).expect("count"), 3, "a replay adds no rows");
        assert_eq!(db.count_threads(&acc).expect("count"), 3);
        assert_eq!(
            db.cursor(&acc).expect("cursor"),
            Some(SyncCursor {
                history_id: "c1".into()
            })
        );
    }

    #[test]
    fn an_expired_checkpoint_reconciles_without_touching_drafts_or_the_outbox() {
        let acc = acc();
        let mut db = Db::open_in_memory().expect("in-memory database");
        db.put_profile(&profile(&acc, "someone@lucina.test", None), at(0))
            .expect("profile");
        db.commit_cursor(
            &acc,
            Some(&SyncCursor {
                history_id: "c0".into(),
            }),
            true,
            at(0),
        )
        .expect("checkpoint");
        for remote_id in ["m1", "m2"] {
            db.put_message(&message(
                &acc,
                remote_id,
                &format!("thread-{remote_id}"),
                "sender@example.com",
                &format!("Subject {remote_id}"),
                "plain text",
                &["INBOX"],
            ))
            .expect("seed message");
        }
        db.save_draft(&draft(&acc, "local-1", &["friend@example.com"]), at(0))
            .expect("draft");
        db.put_outbox(
            &crate::store::NewOutboxEntry {
                account: &acc,
                local_id: "out-1",
                rfc_message_id: "<out-1@lucina.test>",
                state: SendState::Queued,
            },
            at(0),
        )
        .expect("outbox row");

        let provider = provider_with(&acc, None, vec![Err(Fault::HistoryExpired)]);
        let SyncOutcome::Reconcile(report) =
            outcome(block_on(sync_history(&acc, &provider, &mut db, at(3))))
        else {
            panic!("an expired checkpoint reconciles");
        };

        assert_eq!(report.reason, ReconcileReason::CheckpointExpired);
        assert_eq!(
            report.lost_cursor,
            Some(SyncCursor {
                history_id: "c0".into()
            })
        );
        assert_eq!(
            report.preserved,
            PreservedCounts {
                messages: 2,
                drafts: 1,
                outbox: 1,
                pending_operations: 0,
            }
        );
        assert_eq!(db.cursor(&acc).expect("cursor"), None, "only the checkpoint is dropped");
        let state = db.sync_state(&acc).expect("state").expect("one row per account");
        assert!(!state.initial_complete);
        assert_eq!(db.count_messages(&acc).expect("count"), 2);
        assert_eq!(db.drafts(&acc).expect("drafts").len(), 1);
        assert_eq!(db.outbox(&acc).expect("outbox").len(), 1);
    }

    #[test]
    fn a_pass_with_no_checkpoint_reports_reconcile_instead_of_guessing() {
        let acc = acc();
        let mut db = Db::open_in_memory().expect("in-memory database");
        db.put_profile(&profile(&acc, "someone@lucina.test", None), at(0))
            .expect("profile");
        let provider = provider_with(&acc, None, Vec::new());
        let SyncOutcome::Reconcile(report) =
            outcome(block_on(sync_history(&acc, &provider, &mut db, at(0))))
        else {
            panic!("an unknown starting point reconciles");
        };
        assert_eq!(report.reason, ReconcileReason::NoCheckpoint);
        assert_eq!(report.lost_cursor, None);
        assert_eq!(provider.calls(), 0, "there was nothing to resume from");
    }

    #[test]
    fn offline_run_once_issues_no_request() {
        let acc = acc();
        let mut db = Db::open_in_memory().expect("in-memory database");
        db.put_profile(&profile(&acc, "someone@lucina.test", None), at(0))
            .expect("profile");
        let provider = provider_with(&acc, None, vec![Ok(batch(Vec::new(), None, false))]);
        let result = block_on(run_once(
            &acc,
            &provider,
            &mut db,
            SyncMode::Active,
            Connectivity::Offline,
            at(0),
            SyncLimits::default(),
        ));
        assert_eq!(result.expect("offline is an outcome, not a failure"), SyncOutcome::Offline);
        assert_eq!(provider.calls(), 0);
    }

    #[test]
    fn a_run_once_dispatches_on_the_stored_pass_state() {
        let acc = acc();
        let mut db = Db::open_in_memory().expect("in-memory database");
        let provider = provider_with(
            &acc,
            Some("pre-list"),
            vec![Ok(batch(upsert_page(&acc, 0, 2), Some("page-1"), false))],
        );
        let stats = match outcome(block_on(run_once(
            &acc,
            &provider,
            &mut db,
            SyncMode::Active,
            Connectivity::Online,
            at(1),
            SyncLimits::default(),
        ))) {
            SyncOutcome::Applied(stats) => stats,
            other => panic!("expected applied, got {other:?}"),
        };
        assert_eq!(stats.upserted, 2);
        assert_eq!(
            db.cursor(&acc).expect("cursor"),
            Some(SyncCursor {
                history_id: "pre-list".into()
            }),
            "the whole first pass fitted one page, so it is complete"
        );
        provider.push(Ok(batch(Vec::new(), Some("page-2"), false)));
        let second = match outcome(block_on(run_once(
            &acc,
            &provider,
            &mut db,
            SyncMode::Background,
            Connectivity::Online,
            at(2),
            SyncLimits::default(),
        ))) {
            SyncOutcome::Applied(stats) => stats,
            other => panic!("expected applied, got {other:?}"),
        };
        assert_eq!(
            second.cursor.map(|cursor| cursor.history_id).as_deref(),
            Some("page-2")
        );
        assert_eq!(
            provider.cursors().last().and_then(|cursor| cursor.as_ref()),
            Some(&SyncCursor {
                history_id: "pre-list".into()
            }),
            "the second run resumed from the committed checkpoint"
        );
        assert_eq!(provider.calls(), 4, "the second run asked for history only");
        let state = db.sync_state(&acc).expect("state").expect("one row per account");
        assert!(state.initial_complete);
        assert_eq!(state.last_sync_at, at(2));
    }

    #[test]
    fn a_failed_run_is_recorded_so_the_next_delay_can_widen() {
        let acc = acc();
        let mut db = Db::open_in_memory().expect("in-memory database");
        let provider = provider_with(&acc, None, vec![Err(Fault::RateLimited(120))]);
        let error = block_on(run_once(
            &acc,
            &provider,
            &mut db,
            SyncMode::Active,
            Connectivity::Online,
            at(1),
            SyncLimits::default(),
        ))
        .expect_err("a refused request fails the run");
        assert_eq!(error.class(), "rate_limited");

        let state = db.sync_state(&acc).expect("state").expect("one row per account");
        assert_eq!(state.last_error.as_deref(), Some("rate_limited"));
        assert_eq!(state.last_sync_at, at(1));
        // The stored class is enough to widen the wait, and the live hint is
        // honoured on top of it.
        let from_record = next_request(
            SyncMode::Active,
            Connectivity::Online,
            LastRun::from_class(state.last_error.as_deref()),
        );
        assert_eq!(from_record.delay, Some(Duration::from_secs(ACTIVE_SECONDS * 2)));
        let from_hint = next_request(
            SyncMode::Active,
            Connectivity::Online,
            LastRun::from_error(Some(&error)),
        );
        assert_eq!(from_hint.delay, Some(Duration::from_secs(120)));
        assert_eq!(db.cursor(&acc).expect("cursor"), None);
    }
}

