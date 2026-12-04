# Contract gap: the FTS5 `recipients` column has no source

## The rule

`docs/CONTRACTS.md` C02 requires the full-text index to cover **subject, sender,
recipients and plain text**, not HTML. The lane brief repeats it.

## The blocker

C01 is frozen and `mail-core` does not carry recipient data:

- `MessageSummary` has `from_name` and `from_email` only (`crates/mail-core/src/lib.rs:101`).
- `Message` adds `body`, `rfc_message_id` and `label_ids` (`crates/mail-core/src/lib.rs:132`).
- `Draft` has `to`, `cc` and `bcc` (`crates/mail-core/src/lib.rs:159`), so recipients exist
  for outgoing mail and nowhere else.
- `SyncChange::Upsert(Message)` is the only way a received message reaches this crate.

There is therefore no value to write into the recipients index for an incoming message, and
inventing one (by parsing the stored HTML, or by reading `To:` out of an RFC822 blob) is a
contract change in another lane, not a storage decision.

The same gap covers the ported contact behaviour: Zero's contact store records the sender
**and every `to`/`cc` address** (`third_party/zero/apps/server/src/lib/mail-contact-store.ts`).
This crate can only observe the sender, so recipient completion is incomplete for mail that
was received rather than drafted. Drafts do contribute their `to`/`cc`/`bcc`.

## What this crate does anyway

The storage side is complete, so closing the gap needs no new migration:

- Migration v2 has `messages.recipients TEXT NOT NULL DEFAULT ''`.
- Migration v3 creates `messages_fts USING fts5 (subject, sender, recipients, plain)`.
- `Db::put_message` passes the recipients document into `write_search_row`; it is currently
  the empty string, with the reason recorded at the call site (`crates/mail-sync/src/store.rs`).
- `FTS_COLUMNS` in `crates/mail-sync/src/search.rs` exposes `recipients`, so
  `fts_columns(&["recipients"], "ada")` already builds a working expression and a test covers
  the refusal of any non-indexed column.

## The fix, for the lead

Add recipient storage to C01 — `MessageSummary.to`, `.cc`, `.bcc` as `Vec<String>` (or a single
`Vec<Recipient>` with a kind tag) — and this crate fills the existing column in `put_message`
and feeds `observe_contact` from it. No schema change, no data backfill from SQLite's point of
view; the next history pass re-upserts each message and the index fills in.

Until then, search results are complete for subject, sender and plain text and empty for
recipients. No other lane invariant is unmet, so the rest of the crate is implemented.
