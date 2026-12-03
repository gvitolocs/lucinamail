# C04 contract gaps

Lane `zf-r000`, crate `crates/mail-gmail`. Two places in C04/C00 cannot be implemented exactly as
written. Nothing here weakens a behavior; each is a choice the lead should confirm.

## 1. A history 404 cannot be both `Permanent` and display `history checkpoint expired`

C04 asks for:

> HTTP 404 on history is `MailError::Permanent` with a distinct display string
> `history checkpoint expired` so C06 can reconcile.

`crates/mail-core` (C01, frozen — this lane may not edit it) declares:

```rust
#[error("permanent: {0}")]
Permanent(String),
```

so a `Permanent("history checkpoint expired")` displays as `permanent: history checkpoint
expired`, not as the string C06 matches. `mail-core` also already declares the exact variant for
this case:

```rust
#[error("history checkpoint expired")]
HistoryExpired,
```

The literal text of C04 and the frozen contract of C01 are mutually unsatisfiable: no value of
`Permanent`'s payload renders without the `permanent: ` prefix.

**Resolution taken.** A history 404 returns `MailError::HistoryExpired`, whose `Display` is
exactly `history checkpoint expired`. The test
`an_expired_history_checkpoint_is_not_reported_as_a_missing_message` asserts the display string,
which is the observable C04 actually names. The crate also exports:

```rust
pub fn is_history_expired(error: &MailError) -> bool
```

which is true for `HistoryExpired` **and** for `Permanent("history checkpoint expired")`, so C06
reconciles correctly whichever spelling the lead prefers. A 404 anywhere other than `/history` is
still `MailError::NotFound`.

**What the lead may want to do.** Either accept `HistoryExpired` (recommended; it is why the
variant exists) or amend C04's sentence to say `MailError::HistoryExpired`.

## 2. Gmail's `SNOOZED` system label is not one of the seven C04 maps

C04 lists exactly: INBOX, STARRED, UNREAD, SENT, TRASH, DRAFT, SPAM. The Gmail API also returns a
real system label with the id `SNOOZED`, and `mail_core::FolderKind` has a `Snoozed` variant to
represent that place in the mailbox.

Following C04 literally, `folder_kind_for_label("SNOOZED")` is `None`, so `SNOOZED` stays a label
and does not appear as a row from `list_folders()`. A "Snoozed" view still works: it is reached
through the query path, `ListRequest::for_folder(FolderKind::Snoozed, "")`, which restricts `q` to
`label:Snoozed` — Gmail's own spelling, which is what the label's `q` search needs anyway.

**Consequence for C08.** The sidebar cannot build the Snoozed row from `list_folders()`; it has to
render it as one of the fixed views, like Archive (which likewise has no Gmail label id). Asserted
by `the_seven_system_labels_become_folders_and_the_rest_stay_labels`.

**What the lead may want to do.** Either note this in C08 so the desktop lane does not wait on a
folder row that will not arrive, or add `SNOOZED → FolderKind::Snoozed` to C04's list — a
three-line change in `map.rs` (`folder_kind_for_label`, `label_id_for_kind`) and `query.rs`
(`folder_label_ids`), plus the two affected test expectations.

## Also noted, not a gap

- `UNREAD` is in C04's seven and maps to `FolderKind::Inbox` for placing a message, but it is not
  emitted as a folder row: `list_folders()` would otherwise return a second inbox. The per-message
  truth stays on `MessageSummary::unread`.
- 401 on a non-GET refreshes the token once but does **not** replay the request, because a
  replayed send can deliver twice. The refresh still happens, so the next operation succeeds.
- `MessageBody::sanitized_html` is left `None`; the decoded HTML is handed back on
  `RawMessage::raw_html` for C05. Sanitizing here would duplicate C05's ownership of it.
- Tests build their own transport, broker and clock, so no test opens a socket, reads a keyring,
  or waits on a real timer.

## Verification status

The crate is not yet a workspace member, and both the lane rules and C02/C04 forbid editing the
root `Cargo.toml`. `blaze check crates/mail-gmail` therefore stops before compiling:

```
error: the program: the package's manifest: crates/mail-gmail/Cargo.toml:
the package is under the workspace root Cargo.toml and not one of its members
```

What was verified: every module parses cleanly (`rustc -Zparse-crate-root-only`, no artifacts, no
`target/`, no `cargo`). Type checking and the test run are blocked until the lead adds
`crates/mail-gmail` to `members` and refreshes `Cargo.lock`.
