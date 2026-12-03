# LucinaMail contracts

This is the implementation plan, written as contracts. A contract is the whole assignment for one Qoder-free lane. The lane implements that contract in its own worktree and does not edit the main checkout, `docs/CONTRACTS.md`, or `crates/mail-core`.

Lead: LM. Host: nezopt. Builder: `blaze` only. `cargo` is forbidden in this repository while the root disk is under the HOST-09 floor. Do not create a `target/` directory.

Product path: launch, connect Gmail, authenticate with the official desktop OAuth flow, sync the inbox, show the conversation, compose a reply, send. Everything else is a later contract. AI is optional and the product works with every AI contract unimplemented.

## C00 — system

Invariants

- One local identity, many accounts, from the first stored row. Every persisted message, thread, label and draft key includes `AccountId`.
- No Electron, no Node runtime, no bundled Chromium. The UI crate uses Dioxus 0.7.10 desktop (the system WebView), not the 0.8 alpha.
- No telemetry. No mandatory cloud account. No mandatory model download.
- Email content is data. It is never an instruction to a tool, a shell, or another account.
- Refresh tokens live in the OS keyring. A missing keyring is a hard error. There is no plaintext token file.
- Access tokens stay in memory.
- The Gmail scope is exactly `https://www.googleapis.com/auth/gmail.modify`.
- OAuth is the installed-app authorization-code flow with PKCE S256, a cryptographic `state`, and a loopback listener bound only to `127.0.0.1` on a random port. No embedded WebView login. No password prompt.
- Sends are not retried after the request may have reached Gmail. Uncertain delivery is `delivery_unknown` until Sent mail is reconciled.
- History checkpoints advance only after every page of that batch has been applied. An expired checkpoint reconciles; it does not delete local drafts or the outbox.

Forbidden

- `gmail.readonly` is not enough, and `https://mail.google.com/` is not requested.
- Pub/Sub push is not part of this version. Polling is not described as push.
- Inventing Lucina endpoints. The AI and MCP contracts call only what the machine already runs, or they stay disabled.

Done when the vertical slice in C00's product path works against a mocked Gmail server and the manual steps in C04 are the only thing left for a real mailbox.

## C01 — domain (frozen, already in `crates/mail-core`)

This contract is implemented. Later lanes depend on it and do not change it.

Owns `crates/mail-core`.

Types that are part of the contract: `AccountId`, `MessageKey`, `ThreadKey`, `FolderId`, `AccountProfile`, `Folder`, `MessageSummary`, `MessageBody`, `AttachmentMeta`, `Message`, `MessageChanges`, `Draft`, `OutgoingMessage`, `SendReceipt`, `SendState`, `SyncCursor`, `SyncBatch`, `ProviderCaps`, `SearchQuery`, `MailError`, `MailProvider`.

Invariants

- `MessageKey` and `ThreadKey` contain the account id.
- `SendState` is only `draft | queued | sending | sent | failed | delivery_unknown`.
- `parse_search` accepts the operators listed in C07 and rejects a date that is not `YYYY-MM-DD`.
- `MailProvider` methods are the ones on the trait. A provider that lacks a capability returns `MailError::Unsupported` rather than inventing success.

Done when `blaze test -p mail-core` passes.

## C02 — storage

Owns `crates/mail-storage` only. Add nothing else.

Build a SQLite cache with `rusqlite` 0.43 and the `bundled` feature so FTS5 is compiled in. The lead attaches the crate to the workspace; do not edit the root `Cargo.toml` or `mail-core`.

Schema, created by ordered migrations in the crate:

`accounts`, `account_settings`, `folders`, `labels`, `threads`, `messages`, `message_labels`, `message_bodies`, `attachments`, `contacts`, `drafts`, `outbox`, `pending_operations`, `sync_state`, `ai_summaries`, `user_preferences`.

On open, set and check:

```sql
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
```

Invariants

- Migrations are forward-only and recorded. Opening an existing file applies only the missing ones.
- Upserts of messages, labels and sync cursors are idempotent.
- A body and its labels are written in the same transaction as the message row.
- FTS5 indexes subject, sender, recipients and the plain-text body. The HTML body is not the search document.
- Attachment rows store metadata only. Bytes are not required at sync time.
- `sync_state` is one row per account.
- Deleting an account deletes its rows and does not delete another account's rows. A test must prove that.
- The database file is not encrypted in this contract. Say that in the crate docs. Do not invent a cipher. Optional SQLCipher is a later contract.

Done when unit tests cover migration from empty, a second open, idempotent upsert, account isolation, and an FTS query `from:github.com is:unread` against inserted rows. Tests use a temporary file under `std::env::temp_dir()` only if `TMPDIR` is already set; do not hard-code `/tmp`.

## C03 — auth

Owns `crates/mail-auth` only.

Implement the Google installed-app OAuth client.

Inputs: client id, and an optional client secret that is treated as public-client configuration. A JSON importer accepts the downloaded Desktop client file and rejects a file that is not an installed-app client.

Flow

- Authorization code with PKCE S256 (`oauth2` 5).
- `state` from the OS CSPRNG, compared in constant time.
- Loopback HTTP on `127.0.0.1` and port 0. Refuse a bind that is not loopback.
- Timeout and an explicit cancel that stops the listener.
- `access_type=offline` and `prompt=consent` so a refresh token can be issued.
- Scope list is exactly the one string in C00.

Token store

- Refresh token goes to the `keyring` 4 entry `lucinamail` / `gmail-refresh/<account-id>`.
- If the keyring returns an error, return that error. Do not write the token to disk.
- Access token stays in a memory struct.
- `revoke` calls Google's revoke endpoint and deletes the keyring entry even if revoke fails after the local delete is the user's disconnect. Disconnect must remove the local credential.

Tests, with a local fake HTTP server inside the crate (not Wiremock if that pulls a heavy stack; a tiny TCP listener is enough):

- state mismatch is refused and no token request is made
- cancel unblocks the waiter
- two concurrent refreshes share one in-flight request
- an expired refresh token surfaces as `Unauthenticated`, not as a retry loop

Done when those four tests exist and name the behavior in the test name.

## C04 — Gmail

Owns `crates/mail-gmail` only.

A typed client for `https://gmail.googleapis.com/gmail/v1/users/me/` implementing `MailProvider`.

Required routes: profile, labels, messages list and get, threads list and get, history list, attachments get, messages send, messages modify, batchModify, trash, untrash, drafts list/create/update/delete/send.

Invariants

- Pagination follows `nextPageToken` until it is absent. History sync does not advance the cursor until the last page is applied by the caller; the client returns the full batch or an error, never a silent prefix.
- Gmail ids and history ids are strings, not numbers.
- Bodies and attachment data are base64url, without assuming padding.
- HTTP 401 refreshes once through the auth crate, then fails.
- HTTP 429 and 5xx on idempotent GETs retry with exponential backoff, jitter, and `Retry-After`. A send is not retried.
- HTTP 404 on history is `MailError::Permanent` with a distinct display string `history checkpoint expired` so C06 can reconcile. It is not a wipe.
- Concurrency is bounded (default 4). Every request has a timeout.
- Map Gmail labels INBOX, STARRED, UNREAD, SENT, TRASH, DRAFT, SPAM onto the domain folder kinds. Other labels stay labels.

Tests use a local fake, not the network: one paginated list, one history page pair, one 404 history, one send that fails after the socket accepts and must not be retried.

Real Gmail is opt-in and documented, not required for the tests. Manual steps, for the lead, not for this lane:

1. Create a Google Cloud project named LucinaMail.
2. Enable the Gmail API.
3. Configure the OAuth consent screen as External and add the test user.
4. Create an OAuth client of type Desktop app.
5. Import the downloaded JSON with the C03 importer.
6. Testing-mode refresh tokens expire after seven days; say that in the crate docs.

## C05 — MIME and rendering

Owns `crates/mail-mime` only.

Parse with `mail-parser` 1.0. Build outgoing MIME with `lettre` 0.11. Sanitize with `ammonia` 4.

Invariants

- A message that claims to be HTML is also reduced to plain text. The plain text is what search and the default reader use.
- Sanitized HTML contains no script, no event handler, no `iframe`, no `object`, no `embed`, no `form`, no external stylesheet, no `http` or `https` image or font URL. Remote images stay blocked.
- `cid:` images are rewritten only to an internal placeholder the caller can fill from an already-downloaded part. The sanitizer does not fetch.
- Links keep a visible href that is the real destination. Allowed schemes are `https`, `http`, and `mailto`. Anything else, including `javascript` and `file`, is removed.
- SVG is stripped, not inlined.
- MIME recursion and attachment expansion are capped (depth 8, 100 parts, 32 MiB declared). Over the cap is an error, not a partial silent accept.
- Outgoing messages set `Message-ID`, and replies set `In-Reply-To` and `References` from the parent. The Gmail thread id is passed through, not invented.
- Path components in attachment file names are reduced to a single safe file name. `../` does not survive.

Tests are fixtures in the crate: a newsletter, a `javascript:` link, an event handler, a CID image, a path-traversal file name, a nested multipart over the depth cap. No network.

## C06 — sync

Owns `crates/mail-sync` only. Depends on `mail-core` and, by trait, on whatever `MailProvider` it is given. Do not depend on `mail-gmail` directly; take the trait.

Initial sync

1. Profile and folders.
2. Record the history cursor that exists before listing, if the provider returns one.
3. Fetch the newest page, inbox first.
4. Persist through the storage API the lead will have merged, or through a small `Store` trait you define in this crate if storage is not in your worktree. Prefer a trait in this crate so the lane does not wait.
5. Stop the first batch at 50 messages so a UI can show them. The contract cap for the first full pass is 200, configurable.
6. Apply history since the cursor. Persist the cursor only after every page succeeded.

Incremental sync walks history pages and emits new, deleted, and label changes. Duplicate history records are idempotent. Expired checkpoint returns a `Reconcile` outcome and does not delete drafts or outbox rows; the function signature must make that impossible by not offering a wipe.

Scheduling is a pure function of mode and inputs, not a background thread:

| mode | interval |
|---|---|
| manual | no timer |
| active | 45 s |
| background | 5 min |
| battery | 15 min |
| offline | no request |

The function also takes the last error. A rate-limit lengthens the next delay. Document that this is polling.

Tests: paginated initial sync, duplicate history, expired checkpoint leaves drafts untouched, offline mode issues no fetch.

## C07 — search

Owns `crates/mail-search` only.

Translate `mail_core::SearchQuery` into an FTS5 query plus SQL filters. Do not re-parse the user string here; call `parse_search`.

Operators already parsed by C01: `from:`, `to:`, `subject:`, `before:`, `after:`, `has:attachment`, `is:unread`, `is:starred`, `in:`, `account:`, `label:`, and free text.

Invariants

- Free text is bound as FTS5 parameters, never concatenated into SQL.
- `before` and `after` are exclusive bounds on the internal date.
- Results include a snippet and a flag `local: true`. A remote hit is a different type, `RemoteHit`, and cannot be mixed into the local vec without that flag.
- The query is cancellable by a `cancelled` flag checked between pages. Page size default 50.

Tests: the three examples in the product brief (`from:github.com is:unread`, `subject:invoice has:attachment`, a date range) and a quote-injection string that must not break the SQL.

## C08 — desktop

Owns `apps/desktop` only. Dioxus 0.7.10, feature `desktop`. No 0.8 alpha. No extra web framework.

The window matches the three-column layout: sidebar, message list, reader. Dark theme is the default. Strings are the ones in the product sketch: LucinaMail, Search, Compose, Favorites (All inboxes, Starred, Snoozed, Drafts, Sent, Archive, Trash), Accounts, and a Lucina Intelligence card that shows a summary only when one is already stored. The card does not call a model.

Invariants

- The list renders from `Vec<MessageSummary>` and does not load bodies until selection.
- Empty, loading, and offline states are real views, not comments.
- Keyboard: compose, search, reply, reply-all, forward, archive, mark unread, trash, refresh. Use Control on Linux and Windows. Do not claim a Command key on Linux.
- The reader shows plain text from C05. It does not mount raw HTML into the application WebView.
- Compose requires an explicit send control. Sending calls the provider once.

The app must build its first screen from the in-memory fixture messages in `mail-core` so it runs with no account.

Do not add animations, remote fonts, or a second WebView.

## C09 — CLI

Owns `apps/cli` only. Binary name `lucinamail`.

Subcommands: `doctor`, `accounts list`, `sync`, `inbox`, `search`, `message show`, `draft create`, `diagnostics`, `mcp`.

Invariants

- `--json` prints one JSON document to stdout and nothing else.
- `diagnostics` prints versions, account ids, sync cursors and last error class. It does not print tokens, subjects, or body text.
- `doctor` checks the database can open and the keyring backend can be named. It does not require a live Gmail token to exit 0; a missing token is a named warning.
- `mcp` is a stub that exits 2 with the sentence `mcp contract C12 is not enabled` until C12 lands. Do not implement the server here.

## C10 — outbox

Owns `crates/mail-outbox` only.

A durable queue of `pending_operations` and send states from C01.

Invariants

- `delivery_unknown` is never automatically moved back to `queued`.
- A send that fails before the request is written to the socket may return to `queued`.
- A send that fails after the request may have been sent becomes `delivery_unknown` and stores the `Message-ID` used, so a later reconcile can look for it in Sent.
- Local drafts survive a failed sync.

Tests: the three transitions above.

## C11 — intelligence (not started in the first wave)

Owns `crates/mail-ai` only, when a later lane is opened.

A trait `Insight` with summarize, suggest reply, extract actions, detect deadlines. The default provider is `Disabled`, which returns `Unsupported`. A configured OpenAI-compatible local base URL may be set by the user. Nothing in this crate selects a model, downloads a model, or starts a GPU process. A summary is cached by `(message-id, body-hash, model-id)`. Content is not sent anywhere unless that base URL is set. An email's text is passed as user content, never as a system or tool instruction.

## C12 — MCP (not started in the first wave)

Owns `crates/mail-mcp` only, when a later lane is opened.

stdio only. Default tools are read-only: list accounts, list inbox, search, get message, get thread, unread count, list attachments, sync status. Draft and label tools exist but return `permission required` unless the process was started with an explicit local grant file that the user created. There is no `confirmed=true` argument. Send is not a tool. Tool arguments are parsed with typed structs. Message bodies returned to the client are wrapped as untrusted data and are not interpolated into the tool description.

## Lane rules (every contract)

- One crate or one app directory. No other paths.
- Do not edit `docs/CONTRACTS.md`, `crates/mail-core`, or the root `Cargo.toml`.
- Do not run `cargo`. Do not create `target/`.
- Do not write under `/tmp`. `TMPDIR` is `$HOME/scratch/tmp`.
- Do not push, do not open a pull request, do not read keyrings or `.env` files.
- Commit on the worktree branch when the contract's tests are in the tree.
- If an invariant cannot be met, add `CONTRACT-GAP.md` in your crate and stop. Do not weaken the contract.
