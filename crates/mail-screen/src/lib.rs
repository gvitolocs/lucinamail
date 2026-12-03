//! The inbox, the reader and compose as state the app can draw from.
//!
//! [`MailScreen`] holds three plain things: a list of [`MessageSummary`], one opened message and
//! the compose tabs. It changes only when handed a [`Command`] and answers with the [`Effect`]s
//! the app has to carry out, so nothing here touches a network, a database or markup. A body is
//! read only when the user opens its row, mail leaves the device only when the user sends, and
//! one send command produces exactly one [`Effect::Send`].
//!
//! # What was ported
//!
//! * The list: pages and a page token, the row selection, bulk selection including "everything
//!   this search matched", optimistic archive/spam/trash/star/read/label actions with undo, and
//!   the search box, whose text is not a filter until it is committed.
//! * The reader: one body at a time, plain text only, attachments listed with inline pictures
//!   folded into the text, remote pictures blocked until allowed for this message, the thread
//!   timeline with drafts placed under the message each one answers, and prev/next walking.
//! * Compose: reply, reply-all and forward prefills, subject prefixes that never stack, sending
//!   from the alias the message was addressed to, recipients listed once across the three
//!   headers, autosave, tabs, templates, and the send with its failure and uncertainty reports.
//!
//! # Where this deliberately differs from the screens it was ported from
//!
//! * Sending is one command producing one call. The original saved the draft and then sent it,
//!   which is two calls for one message.
//! * A mutation lands on the row the moment it is asked for, not when a notice about it closes.
//! * Prev/next refuses at either end instead of running one past the last row and closing.
//! * Quoted mail is plain text, because nothing here handles markup.
//! * Autosave needs a recipient and either a word or a file: a subject alone is not work worth
//!   storing, so a blank draft is never written.
//!
//! # What the contract does not carry
//!
//! [`MessageSummary`] and [`Message`] hold no recipients and no Reply-To, and [`Draft`] holds no
//! attachments. The app therefore hands this screen the [`Parties`] behind a message (an
//! [`Origin`]) and the attachments of the body it already read, and registers a thread's drafts
//! with [`MailScreen::set_drafts`] so a reply can resume one. Nothing here invents those values
//! and nothing here asks for them: they arrive with the command.

pub mod actions;
pub mod address;
pub mod command;
pub mod compose;
pub mod list;
pub mod reader;
pub mod reply;

pub use mail_core::{
    AccountId, AttachmentMeta, Draft, FolderKind, Message, MessageBody, MessageChanges, MessageKey,
    MessageSummary, OutgoingMessage, SendState, SearchParseError, SearchQuery, SearchTerm,
    ThreadKey,
};

pub use crate::actions::{
    available_moves, is_move_available, move_hides_row, ActionKind, PendingAction, PendingActions,
    RowFlags,
};
pub use crate::address::{
    normalize, parse_address_list, partition_addresses, split_address_input, Address, NameDirectory,
};
pub use crate::command::{Command, ConnectionState, Effect, Rejection};
pub use crate::compose::{
    Composer, Origin, RecipientKind, SendOutcome, SendReport, Tab, TabId, Template,
};
pub use crate::list::{
    display_sender, display_subject, merge_inboxes, EmptyReason, Inbox, LabelOverlay, ListStatus,
    Step,
};
pub use crate::reader::{Reader, ReaderStatus, Selection, NO_SUBJECT};
pub use crate::reply::{
    anchor_drafts, bare_message_id, can_reply_all, is_likely_no_reply, is_reply_mode,
    mode_for_draft, pick_from_alias, pick_resumable_draft, quoted_forward, quoted_reply,
    split_quoted, strip_subject_prefixes, subject_for, Parties, ReplyMode, ReplyTargets,
    ThreadEntry,
};

/// The screen as a whole: one account's list, the message open in it, and the drafts being
/// written.
#[derive(Debug, Clone)]
pub struct MailScreen {
    account: AccountId,
    connection: ConnectionState,
    inbox: Inbox,
    reader: Reader,
    composer: Composer,
    drafts: Vec<Draft>,
}

impl MailScreen {
    /// `aliases` are the addresses the user may send as, the account's own first.
    pub fn new(account: AccountId, folder: FolderKind, aliases: Vec<String>) -> Self {
        let mut composer = Composer::new(account.clone());
        composer.set_identity(&aliases);
        Self {
            inbox: Inbox::new(account.clone(), folder),
            account,
            connection: ConnectionState::Online,
            reader: Reader::new(),
            composer,
            drafts: Vec::new(),
        }
    }

    pub fn account(&self) -> &AccountId {
        &self.account
    }

    pub fn inbox(&self) -> &Inbox {
        &self.inbox
    }

    pub fn reader(&self) -> &Reader {
        &self.reader
    }

    pub fn composer(&self) -> &Composer {
        &self.composer
    }

    pub fn connection(&self) -> ConnectionState {
        self.connection
    }

    /// The drafts waiting in the thread on screen, named by the ids the reader uses for it.
    pub fn set_drafts(&mut self, drafts: Vec<Draft>) {
        self.drafts = drafts;
    }

    pub fn drafts(&self) -> &[Draft] {
        &self.drafts
    }

    /// The one way anything reaches the provider or the store.
    pub fn dispatch(&mut self, command: Command) -> Result<Vec<Effect>, Rejection> {
        match command {
            Command::SetConnection(state) => self.set_connection(state),
            Command::SetAutoRead(enabled) => {
                self.inbox.set_auto_read(enabled);
                Ok(Vec::new())
            }
            Command::OpenFolder(folder) => {
                self.inbox.set_folder(folder);
                self.reader.close();
                Ok(Vec::new())
            }
            Command::RefreshList => {
                self.reachable()?;
                self.inbox.begin_fetch();
                Ok(vec![self.fetch_page(None)])
            }
            Command::LoadMore => {
                self.reachable()?;
                if self.inbox.page_count() == 0 {
                    return Err(Rejection::NotAskedYet);
                }
                if !self.inbox.has_more() {
                    return Err(Rejection::NoMorePages);
                }
                if self.inbox.loading_more() {
                    return Err(Rejection::ListBusy);
                }
                let cursor = self.inbox.next_cursor().map(str::to_string);
                self.inbox.begin_append();
                Ok(vec![self.fetch_page(cursor)])
            }
            Command::SelectMessage(key) => {
                if key.account != self.account {
                    return Err(Rejection::AccountMismatch);
                }
                if self.inbox.select_key(&key).is_none() {
                    return Err(Rejection::UnknownMessage);
                }
                self.open_selection()
            }
            Command::CloseReader => {
                self.reader.close();
                Ok(Vec::new())
            }
            Command::Step(delta) => match self.inbox.step(delta) {
                Step::Moved(_) | Step::Opened(_) => self.open_selection(),
                Step::AtStart | Step::AtEnd | Step::Empty => Err(Rejection::NothingSelected),
            },
            Command::Search { text, run } => self.search(&text, run),
            Command::ClearSearch => {
                self.inbox.clear_search();
                Ok(Vec::new())
            }
            Command::ToggleBulk(key) => {
                if key.account != self.account {
                    return Err(Rejection::AccountMismatch);
                }
                self.inbox.toggle_bulk(&key);
                Ok(Vec::new())
            }
            Command::SelectAllLoaded => {
                self.inbox.select_all_loaded();
                Ok(Vec::new())
            }
            Command::SelectEverythingMatching(keys) => {
                self.inbox.select_everything_matching(&keys);
                Ok(Vec::new())
            }
            Command::ClearBulk => {
                self.inbox.clear_bulk();
                Ok(Vec::new())
            }
            Command::MoveTo(to) => {
                self.writable()?;
                if !is_move_available(self.inbox.folder(), to) {
                    return Err(Rejection::MoveUnavailable);
                }
                let keys = self.targets();
                if keys.is_empty() {
                    return Err(Rejection::EmptySelection);
                }
                let from = self.inbox.folder();
                self.inbox.apply(ActionKind::Move { to }, &keys);
                Ok(vec![Effect::Move { keys, from, to }])
            }
            Command::MarkRead => self.set_read(true),
            Command::MarkUnread => self.set_read(false),
            Command::SetStarred(starred) => {
                self.writable()?;
                let keys = self.targets();
                if keys.is_empty() {
                    return Err(Rejection::EmptySelection);
                }
                self.inbox.apply(ActionKind::Star { starred }, &keys);
                let changes = MessageChanges { starred: Some(starred), ..Default::default() };
                Ok(vec![Effect::ModifyMany { keys, changes }])
            }
            Command::Label { add, remove } => {
                self.writable()?;
                let keys = self.targets();
                if keys.is_empty() {
                    return Err(Rejection::EmptySelection);
                }
                self.inbox.apply(
                    ActionKind::Labels { add: add.clone(), remove: remove.clone() },
                    &keys,
                );
                Ok(vec![Effect::SetLabels { keys, add, remove }])
            }
            Command::Delete => {
                self.writable()?;
                let keys = self.targets();
                if keys.is_empty() {
                    return Err(Rejection::EmptySelection);
                }
                for key in &keys {
                    self.inbox.remove(key);
                    if self.reader.selection() == Some(key) {
                        self.reader.close();
                    }
                }
                Ok(keys.into_iter().map(Effect::DeleteMessage).collect())
            }
            Command::Undo(id) => {
                let action = self.inbox.undo(id).ok_or(Rejection::NothingToUndo)?;
                Ok(self.reverse(&action))
            }
            Command::Settle(id) => {
                self.inbox.settle(id);
                Ok(Vec::new())
            }
            Command::ListLoaded { items, cursor } => {
                self.inbox.first_page_loaded(items, cursor);
                Ok(Vec::new())
            }
            Command::PageLoaded { items, cursor } => {
                self.inbox.page_appended(items, cursor);
                Ok(Vec::new())
            }
            Command::ListFailed(reason) => {
                self.inbox.failed(reason);
                Ok(Vec::new())
            }
            Command::BodyLoaded(message) => {
                self.reader.body_loaded(message);
                Ok(Vec::new())
            }
            Command::BodyFailed { key, reason } => {
                self.reader.body_failed(&key, reason);
                Ok(Vec::new())
            }
            Command::SetThread { thread, entries } => {
                self.reader.report_thread(thread, entries);
                Ok(Vec::new())
            }
            Command::Expand(entry_id) => {
                self.reader.expand(&entry_id);
                Ok(Vec::new())
            }
            Command::Collapse(entry_id) => {
                if self.reader.collapse(&entry_id) {
                    Ok(Vec::new())
                } else {
                    Err(Rejection::NewestStaysOpen)
                }
            }
            Command::AllowImages => {
                if self.reader.selection().is_none() {
                    return Err(Rejection::NothingSelected);
                }
                self.reader.allow_images_for_session();
                Ok(Vec::new())
            }
            Command::TrustSender => match self.reader.sender() {
                Some(sender) => {
                    let sender = sender.to_string();
                    self.reader.trust_sender(&sender);
                    Ok(Vec::new())
                }
                None => Err(Rejection::NothingSelected),
            },
            Command::Download { key, attachment_id } => {
                self.reachable()?;
                if key.account != self.account || !self.reader.is_reading(&key) {
                    return Err(Rejection::UnknownMessage);
                }
                let downloadable = self.reader.downloadable_attachments();
                if downloadable.iter().any(|meta| meta.id == attachment_id) {
                    return Ok(vec![Effect::DownloadAttachment { key, attachment_id }]);
                }
                if self.reader.attachments().iter().any(|meta| meta.id == attachment_id) {
                    return Err(Rejection::AlreadyInText);
                }
                Err(Rejection::UnknownMessage)
            }
            Command::NewMessage => {
                let (tab, kept) = self.composer.open_blank();
                Ok(self.after_compose(tab, kept))
            }
            Command::Reply { mode, origin } => self.begin_compose(mode, origin),
            Command::ResumeDraft(draft) => {
                let tab = self.composer.resume(draft)?;
                Ok(vec![Effect::Compose(tab)])
            }
            Command::AddRecipient { tab, kind, address } => {
                self.composer.add_recipient(tab, kind, &address)?;
                Ok(Vec::new())
            }
            Command::RemoveRecipient { tab, kind, email } => {
                self.composer.remove_recipient(tab, kind, &email)?;
                Ok(Vec::new())
            }
            Command::PasteRecipients { tab, kind, text } => {
                self.composer.paste_recipients(tab, kind, &text)?;
                Ok(Vec::new())
            }
            Command::ShowCc { tab, visible } => {
                self.composer.set_cc_visible(tab, visible)?;
                Ok(Vec::new())
            }
            Command::ShowBcc { tab, visible } => {
                self.composer.set_bcc_visible(tab, visible)?;
                Ok(Vec::new())
            }
            Command::SetFromAlias { tab, alias } => {
                self.composer.set_from(tab, &alias)?;
                Ok(Vec::new())
            }
            Command::UseTemplate { tab, template } => {
                self.composer.apply_template(tab, &template)?;
                Ok(Vec::new())
            }
            Command::Attach { tab, meta } => {
                self.composer.attach(tab, meta)?;
                Ok(Vec::new())
            }
            Command::Detach { tab, attachment_id } => {
                if !self.composer.detach(tab, &attachment_id)? {
                    return Err(Rejection::UnknownAttachment);
                }
                Ok(Vec::new())
            }
            Command::SetSubjectText { tab, subject } => {
                self.composer.set_subject(tab, &subject)?;
                Ok(Vec::new())
            }
            Command::SetBodyText { tab, body } => {
                self.composer.set_body(tab, &body)?;
                Ok(Vec::new())
            }
            Command::SaveDraftNow(tab) => Ok(self.composer.autosave(tab)?),
            Command::ActivateCompose(tab) => {
                self.composer.activate(tab)?;
                Ok(Vec::new())
            }
            Command::CloseCompose(tab) => {
                let (_, kept) = self.composer.remove(tab);
                Ok(kept)
            }
            Command::DiscardDraft(tab) => Ok(self.composer.discard(tab)),
            Command::Send { tab, message_id } => {
                self.sendable()?;
                Ok(self.composer.send(tab, message_id)?)
            }
            Command::RetrySend(tab) => {
                self.sendable()?;
                Ok(self.composer.retry(tab)?)
            }
            Command::SendReported { tab, report } => {
                self.composer.report_send(tab, report);
                Ok(Vec::new())
            }
            Command::DraftSaved { tab, remote_id } => {
                self.composer.draft_saved(tab, remote_id);
                Ok(Vec::new())
            }
            Command::DraftSaveFailed { tab, reason } => {
                self.composer.save_failed(tab, reason);
                Ok(Vec::new())
            }
        }
    }

    /// A command that reads: refused while the account cannot be reached at all, so the screen
    /// keeps what it had instead of showing a spinner forever.
    fn reachable(&self) -> Result<(), Rejection> {
        if self.connection.allows_reads() {
            Ok(())
        } else {
            Err(Rejection::Offline)
        }
    }

    /// A command that writes flags back.
    fn writable(&self) -> Result<(), Rejection> {
        if self.connection.is_online() {
            Ok(())
        } else {
            Err(Rejection::Offline)
        }
    }

    /// The one command that sends, gated on a link the app calls usable.
    fn sendable(&self) -> Result<(), Rejection> {
        if self.connection.allows_send() {
            Ok(())
        } else {
            Err(Rejection::Offline)
        }
    }

    fn set_connection(&mut self, state: ConnectionState) -> Result<Vec<Effect>, Rejection> {
        let could_read = self.connection.allows_reads();
        self.connection = state;
        if could_read && !state.allows_reads() {
            // A read that can no longer finish has to say so rather than wait forever.
            if let Some(key) = self.reader.selection().cloned() {
                self.reader.select(&key, false);
            }
        }
        Ok(Vec::new())
    }

    fn search(&mut self, text: &str, run: bool) -> Result<Vec<Effect>, Rejection> {
        self.inbox.set_search_text(text);
        if !run {
            return Ok(Vec::new());
        }
        if text.trim().is_empty() {
            self.inbox.clear_search();
            return Ok(Vec::new());
        }
        let query = self.inbox.commit_search().map_err(Rejection::SearchRejected)?;
        // Offline the filter still stands: what is on screen can be filtered without the provider.
        if !self.connection.allows_reads() {
            return Ok(Vec::new());
        }
        self.inbox.begin_fetch();
        Ok(vec![Effect::FetchPage {
            account: self.account.clone(),
            folder: self.inbox.folder(),
            query: query.cloned(),
            cursor: None,
        }])
    }

    /// What an action takes: everything ticked, or the one message open.
    fn targets(&self) -> Vec<MessageKey> {
        let bulk = self.inbox.bulk_keys();
        if !bulk.is_empty() {
            return bulk;
        }
        match self.inbox.selected() {
            Some(row) => vec![row.key.clone()],
            None => Vec::new(),
        }
    }

    fn set_read(&mut self, unread: bool) -> Result<Vec<Effect>, Rejection> {
        self.writable()?;
        let keys = self.targets();
        if keys.is_empty() {
            return Err(Rejection::EmptySelection);
        }
        self.inbox.apply(ActionKind::Read { unread }, &keys);
        let changes = MessageChanges { unread: Some(unread), ..Default::default() };
        Ok(vec![Effect::ModifyMany { keys, changes }])
    }

    fn fetch_page(&self, cursor: Option<String>) -> Effect {
        Effect::FetchPage {
            account: self.account.clone(),
            folder: self.inbox.folder(),
            query: self.inbox.query().cloned(),
            cursor,
        }
    }

    /// Shows the selected row: one read for a body that is not in hand yet, and the mark-read
    /// write only when the user switched that on.
    fn open_selection(&mut self) -> Result<Vec<Effect>, Rejection> {
        let (key, was_unread) = match self.inbox.selected() {
            Some(row) => (row.key.clone(), row.unread),
            None => return Err(Rejection::NothingSelected),
        };
        let mut effects = Vec::new();
        let can_read = self.connection.allows_reads();
        if let Selection::NeedsBody(key) = self.reader.select(&key, can_read) {
            effects.push(Effect::LoadMessage(key));
        }
        if self.inbox.auto_read() && was_unread {
            self.inbox.set_unread_in_place(&key, false);
            if self.connection.is_online() {
                let changes = MessageChanges { unread: Some(false), ..Default::default() };
                effects.push(Effect::Modify { key, changes });
            }
        }
        Ok(effects)
    }

    /// The writes that put an undone action back, in the shape the provider expects them.
    fn reverse(&self, action: &PendingAction) -> Vec<Effect> {
        match &action.kind {
            // Undoing a move means the folder each row came from, which the record holds.
            ActionKind::Move { .. } => action
                .previous
                .iter()
                .map(|(key, flags)| Effect::Move {
                    keys: vec![key.clone()],
                    from: self.inbox.folder(),
                    to: flags.folder,
                })
                .collect(),
            ActionKind::Read { unread } => vec![Effect::ModifyMany {
                keys: self.keys_of(action),
                changes: MessageChanges { unread: Some(!*unread), ..Default::default() },
            }],
            ActionKind::Star { starred } => vec![Effect::ModifyMany {
                keys: self.keys_of(action),
                changes: MessageChanges { starred: Some(!*starred), ..Default::default() },
            }],
            ActionKind::Labels { add, remove } => vec![Effect::SetLabels {
                keys: self.keys_of(action),
                add: remove.clone(),
                remove: add.clone(),
            }],
        }
    }

    fn keys_of(&self, action: &PendingAction) -> Vec<MessageKey> {
        let mut keys: Vec<MessageKey> =
            action.previous.iter().map(|(key, _)| key.clone()).collect();
        keys.sort_by(|a, b| a.remote_id.cmp(&b.remote_id));
        keys.dedup();
        keys
    }

    /// A reply, a reply-all or a forward. Where the thread already holds a draft answering this
    /// message, that draft is opened instead of a second one being started beside it.
    fn begin_compose(&mut self, mode: ReplyMode, origin: Origin) -> Result<Vec<Effect>, Rejection> {
        let entries: Vec<ThreadEntry> = self
            .reader
            .thread()
            .iter()
            .chain(self.reader.thread_drafts().iter())
            .cloned()
            .collect();
        let answer =
            entries.iter().find(|entry| entry.id == origin.entry_id).cloned();
        let resumable = answer.as_ref().and_then(|answer| {
            let newest = self.reader.is_answering_newest(&answer.id);
            pick_resumable_draft(&entries, answer, mode, newest).map(|entry| entry.id.clone())
        });
        if let Some(entry_id) = resumable {
            if let Some(draft) = self.draft_for(&entry_id) {
                let tab = self.composer.resume(draft)?;
                return Ok(vec![Effect::Compose(tab)]);
            }
        }
        let (tab, kept) = self.composer.begin(mode, &origin);
        Ok(self.after_compose(tab, kept))
    }

    fn draft_for(&self, entry_id: &str) -> Option<Draft> {
        self.drafts
            .iter()
            .find(|draft| {
                draft.remote_id.as_deref() == Some(entry_id) || draft.local_id == entry_id
            })
            .cloned()
    }

    /// Whatever the previous tab had not saved goes first, then the tab the user is looking at.
    fn after_compose(&self, tab: TabId, mut kept: Vec<Effect>) -> Vec<Effect> {
        kept.push(Effect::Compose(tab));
        kept
    }
}

/// What a list status is worth saying out loud, so the three states are never drawn as one.
pub fn status_words(status: &ListStatus) -> &'static str {
    match status {
        ListStatus::Idle => "waiting",
        ListStatus::Loading => "loading",
        ListStatus::Empty(EmptyReason::NoMail) => "no mail",
        ListStatus::Empty(EmptyReason::NoMatches) => "no matches",
        ListStatus::Empty(EmptyReason::PendingAction) => "moved",
        ListStatus::Ready => "ready",
        ListStatus::Failed(_) => "failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn account() -> AccountId {
        AccountId::new("acct")
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn key(id: &str) -> MessageKey {
        MessageKey { account: account(), remote_id: id.to_string() }
    }

    fn thread(id: &str) -> ThreadKey {
        ThreadKey { account: account(), remote_id: id.to_string() }
    }

    fn row(id: &str, seconds: u64, unread: bool) -> MessageSummary {
        MessageSummary {
            key: key(id),
            thread: thread(id),
            from_name: "Ann".to_string(),
            from_email: "ann@x.com".to_string(),
            subject: format!("Subject {}", id),
            preview: "preview".to_string(),
            internal_date: at(seconds).into(),
            unread,
            starred: false,
            has_attachment: false,
            folder: FolderKind::Inbox,
        }
    }

    fn message(id: &str) -> Message {
        Message {
            summary: row(id, 10, true),
            body: MessageBody {
                plain: "the plain text".to_string(),
                sanitized_html: Some("<script>no</script><p>html</p>".to_string()),
                attachments: vec![
                    AttachmentMeta {
                        id: "a1".into(),
                        filename: "invoice.pdf".into(),
                        mime: "application/pdf".into(),
                        size: 2048,
                        inline_cid: None,
                    },
                    AttachmentMeta {
                        id: "a2".into(),
                        filename: "pic.png".into(),
                        mime: "image/png".into(),
                        size: 512,
                        inline_cid: Some("p1".into()),
                    },
                ],
            },
            rfc_message_id: Some(format!("<{}@x>", id)),
            label_ids: vec!["INBOX".into()],
        }
    }

    fn file(id: &str, name: &str) -> AttachmentMeta {
        AttachmentMeta {
            id: id.to_string(),
            filename: name.to_string(),
            mime: "application/pdf".to_string(),
            size: 2048,
            inline_cid: None,
        }
    }

    fn screen(rows: usize) -> MailScreen {
        let mut screen = MailScreen::new(
            account(),
            FolderKind::Inbox,
            vec!["me@example.com".into(), "me+work@example.com".into()],
        );
        screen.dispatch(Command::RefreshList).unwrap();
        let items: Vec<MessageSummary> =
            (0..rows).map(|n| row(&format!("m{}", n), 10 + n as u64, n == 0)).collect();
        screen.dispatch(Command::ListLoaded { items, cursor: None }).unwrap();
        screen
    }

    fn opened(screen: &mut MailScreen, mode: ReplyMode) -> TabId {
        let effects =
            screen.dispatch(Command::Reply { mode, origin: origin() }).unwrap();
        match effects.last().unwrap() {
            Effect::Compose(tab) => *tab,
            other => panic!("expected a compose tab, got {:?}", other),
        }
    }

    fn entry(id: &str, in_reply_to: Option<&str>) -> ThreadEntry {
        ThreadEntry {
            id: id.into(),
            rfc_message_id: Some(format!("<{}@x>", id)),
            in_reply_to: in_reply_to.map(str::to_string),
            subject: "Invoice".into(),
            is_draft: false,
        }
    }

    fn origin() -> Origin {
        Origin {
            thread: Some(thread("m0")),
            entry_id: "m0".into(),
            rfc_message_id: Some("<m0@x>".into()),
            references: Vec::new(),
            subject: "Invoice".into(),
            sent_on: "Mon 1".into(),
            parties: Parties {
                sender: Some(Address::named("Ann", "ann@x.com")),
                to: vec![Address::email_only("me@example.com")],
                cc: vec![Address::email_only("bob@x.com")],
                bcc: Vec::new(),
                reply_to: Vec::new(),
            },
            plain: "the original text".into(),
            attachments: Vec::new(),
        }
    }

    #[test]
    fn a_screen_that_was_never_asked_shows_nothing_and_reads_nothing() {
        let screen = MailScreen::new(account(), FolderKind::Inbox, vec!["me@example.com".into()]);
        assert_eq!(screen.inbox().status(), ListStatus::Idle);
        assert_eq!(screen.reader().status(), ReaderStatus::Idle);
        assert_eq!(screen.reader().text(), None);
        assert!(screen.composer().tabs().is_empty());
        assert_eq!(status_words(&ListStatus::Idle), "waiting");
        assert_eq!(status_words(&ListStatus::Loading), "loading");
        assert_eq!(status_words(&ListStatus::Empty(EmptyReason::NoMatches)), "no matches");
        assert_eq!(status_words(&ListStatus::Failed("timeout".into())), "failed");
    }

    #[test]
    fn an_empty_folder_is_said_rather_than_left_looking_like_a_wait() {
        let mut screen = screen(0);
        assert_eq!(screen.inbox().status(), ListStatus::Empty(EmptyReason::NoMail));
        assert_eq!(status_words(&screen.inbox().status()), "no mail");
        assert_ne!(screen.inbox().status(), ListStatus::Loading);
    }

    #[test]
    fn asking_for_the_list_is_the_only_way_a_page_is_requested() {
        let mut screen = screen(0);
        let effects = screen.dispatch(Command::RefreshList).unwrap();
        assert_eq!(
            effects,
            vec![Effect::FetchPage {
                account: account(),
                folder: FolderKind::Inbox,
                query: None,
                cursor: None,
            }]
        );
        assert_eq!(screen.inbox().status(), ListStatus::Loading);
    }

    #[test]
    fn offline_is_a_state_the_screen_keeps_instead_of_asking_anyway() {
        let mut screen = screen(2);
        screen.dispatch(Command::SetConnection(ConnectionState::Offline)).unwrap();
        assert_eq!(screen.dispatch(Command::RefreshList), Err(Rejection::Offline));
        assert_eq!(screen.dispatch(Command::LoadMore), Err(Rejection::Offline));
        assert_eq!(screen.dispatch(Command::MoveTo(FolderKind::Archive)), Err(Rejection::Offline));
        assert_eq!(screen.inbox().visible_count(), 2);
        assert_eq!(screen.connection(), ConnectionState::Offline);
        assert_eq!(screen.connection().reason(), Some("offline"));
        screen.dispatch(Command::SetConnection(ConnectionState::Online)).unwrap();
        assert!(screen.dispatch(Command::RefreshList).is_ok());
    }

    #[test]
    fn a_second_page_is_asked_for_only_while_the_folder_has_one() {
        let mut screen = MailScreen::new(account(), FolderKind::Inbox, vec!["me@example.com".into()]);
        assert_eq!(screen.dispatch(Command::LoadMore), Err(Rejection::NotAskedYet));
        screen.dispatch(Command::RefreshList).unwrap();
        screen
            .dispatch(Command::ListLoaded { items: vec![row("m0", 10, false)], cursor: Some("p2".into()) })
            .unwrap();
        assert_eq!(screen.inbox().status(), ListStatus::Ready);
        let effects = screen.dispatch(Command::LoadMore).unwrap();
        assert_eq!(
            effects,
            vec![Effect::FetchPage {
                account: account(),
                folder: FolderKind::Inbox,
                query: None,
                cursor: Some("p2".into()),
            }]
        );
        // While that is on its way a further press is refused rather than queued behind it.
        assert_eq!(screen.dispatch(Command::LoadMore), Err(Rejection::ListBusy));
        screen
            .dispatch(Command::PageLoaded { items: vec![row("m1", 20, false)], cursor: None })
            .unwrap();
        assert_eq!(screen.dispatch(Command::LoadMore), Err(Rejection::NoMorePages));
    }

    #[test]
    fn opening_a_row_is_what_asks_for_its_body_and_nothing_before_that() {
        let mut screen = screen(2);
        assert_eq!(screen.reader().status(), ReaderStatus::Idle);
        let effects = screen.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        assert_eq!(effects, vec![Effect::LoadMessage(key("m0"))]);
        assert_eq!(screen.reader().status(), ReaderStatus::Loading);
        assert_eq!(screen.reader().text(), None);
        screen.dispatch(Command::BodyLoaded(message("m0"))).unwrap();
        assert_eq!(screen.reader().text(), Some("the plain text"));
        assert_eq!(screen.reader().status(), ReaderStatus::Ready);
    }

    #[test]
    fn a_body_that_was_already_read_is_shown_without_another_read() {
        let mut screen = screen(2);
        screen.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        screen.dispatch(Command::BodyLoaded(message("m0"))).unwrap();
        screen.dispatch(Command::SelectMessage(key("m1"))).unwrap();
        screen.dispatch(Command::BodyLoaded(message("m1"))).unwrap();
        assert!(screen.dispatch(Command::SelectMessage(key("m0"))).unwrap().is_empty());
        assert_eq!(screen.reader().text(), Some("the plain text"));
    }

    #[test]
    fn offline_leaves_a_body_that_was_never_kept_unreachable_instead_of_loading_forever() {
        let mut screen = screen(1);
        screen.dispatch(Command::SetConnection(ConnectionState::Offline)).unwrap();
        assert!(screen.dispatch(Command::SelectMessage(key("m0"))).unwrap().is_empty());
        assert_eq!(screen.reader().status(), ReaderStatus::Unreachable);
    }

    #[test]
    fn the_reader_holds_only_the_plain_text_of_what_it_was_given() {
        let mut screen = screen(1);
        screen.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        screen.dispatch(Command::BodyLoaded(message("m0"))).unwrap();
        let text = screen.reader().text().unwrap();
        assert_eq!(text, "the plain text");
        assert!(!text.contains("script"));
    }

    #[test]
    fn mail_is_marked_read_on_opening_only_when_that_is_switched_on() {
        let mut quiet = screen(1);
        let effects = quiet.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        assert_eq!(effects, vec![Effect::LoadMessage(key("m0"))]);
        assert_eq!(quiet.inbox().unread_count(), 1);

        let mut eager = screen(1);
        eager.dispatch(Command::SetAutoRead(true)).unwrap();
        let changes = MessageChanges { unread: Some(false), ..Default::default() };
        assert_eq!(
            eager.dispatch(Command::SelectMessage(key("m0"))).unwrap(),
            vec![Effect::LoadMessage(key("m0")), Effect::Modify { key: key("m0"), changes }]
        );
        assert_eq!(eager.inbox().unread_count(), 0);
    }

    #[test]
    fn walking_the_list_opens_the_next_row_and_refuses_at_the_ends() {
        let mut screen = screen(3);
        assert_eq!(
            screen.dispatch(Command::Step(1)).unwrap(),
            vec![Effect::LoadMessage(key("m0"))]
        );
        assert_eq!(
            screen.dispatch(Command::Step(1)).unwrap(),
            vec![Effect::LoadMessage(key("m1"))]
        );
        assert_eq!(screen.inbox().selection(), Some(1));
        assert_eq!(screen.dispatch(Command::Step(-1)).unwrap().len(), 1);
        assert_eq!(screen.dispatch(Command::Step(-1)), Err(Rejection::NothingSelected));
        assert_eq!(screen.inbox().selection(), Some(0));
    }

    #[test]
    fn archiving_hides_the_row_at_once_and_asks_the_provider_once() {
        let mut screen = screen(2);
        screen.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        assert_eq!(
            screen.dispatch(Command::MoveTo(FolderKind::Archive)).unwrap(),
            vec![Effect::Move {
                keys: vec![key("m0")],
                from: FolderKind::Inbox,
                to: FolderKind::Archive,
            }]
        );
        assert_eq!(screen.inbox().visible_count(), 1);
    }

    #[test]
    fn a_move_the_folder_does_not_offer_is_refused_and_changes_nothing() {
        let mut screen = screen(1);
        screen.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        assert_eq!(screen.dispatch(Command::MoveTo(FolderKind::Sent)), Err(Rejection::MoveUnavailable));
        assert_eq!(screen.inbox().visible_count(), 1);
    }

    #[test]
    fn nothing_is_moved_that_was_neither_ticked_nor_open() {
        let mut screen = screen(1);
        assert_eq!(screen.dispatch(Command::MoveTo(FolderKind::Archive)), Err(Rejection::EmptySelection));
        assert_eq!(screen.dispatch(Command::MarkRead), Err(Rejection::EmptySelection));
        assert_eq!(screen.dispatch(Command::SetStarred(true)), Err(Rejection::EmptySelection));
    }

    #[test]
    fn an_action_over_the_whole_search_reaches_mail_that_is_not_on_screen() {
        let mut screen = screen(1);
        screen
            .dispatch(Command::SelectEverythingMatching(vec![key("m0"), key("m9")]))
            .unwrap();
        let effects = screen.dispatch(Command::MoveTo(FolderKind::Trash)).unwrap();
        match effects.first().unwrap() {
            Effect::Move { keys, to, .. } => {
                assert_eq!(keys.len(), 2);
                assert_eq!(*to, FolderKind::Trash);
            }
            other => panic!("expected a move, got {:?}", other),
        }
    }

    #[test]
    fn starring_and_labels_are_written_once_and_reverted_as_a_pair() {
        let mut screen = screen(1);
        screen.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        let effects = screen.dispatch(Command::SetStarred(true)).unwrap();
        assert_eq!(effects.len(), 1);
        assert!(screen.inbox().selected().unwrap().starred);
        let id = screen.inbox().open_actions_for(&[key("m0")])[0];
        let back = screen.dispatch(Command::Undo(id)).unwrap();
        match back.first().unwrap() {
            Effect::ModifyMany { changes, .. } => assert_eq!(changes.starred, Some(false)),
            other => panic!("expected a write back, got {:?}", other),
        }
        // A label is one write too, and its undo takes the same chip back off.
        screen.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        let add = vec!["work".to_string()];
        let effects =
            screen.dispatch(Command::Label { add: add.clone(), remove: Vec::new() }).unwrap();
        assert_eq!(
            effects,
            vec![Effect::SetLabels { keys: vec![key("m0")], add, remove: Vec::new() }]
        );
        assert_eq!(screen.inbox().labels_on(&key("m0")).unwrap().added, vec!["work".to_string()]);
        let id = screen.inbox().open_actions_for(&[key("m0")])[0];
        match screen.dispatch(Command::Undo(id)).unwrap().first().unwrap() {
            Effect::SetLabels { add, remove, .. } => {
                assert!(add.is_empty());
                assert_eq!(remove, vec!["work".to_string()]);
            }
            other => panic!("expected a label write back, got {:?}", other),
        }
    }

    #[test]
    fn undo_puts_the_row_back_and_asks_for_the_way_it_came() {
        let mut screen = screen(2);
        screen.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        screen.dispatch(Command::MoveTo(FolderKind::Archive)).unwrap();
        assert_eq!(screen.inbox().visible_count(), 1);
        let id = screen.inbox().open_actions_for(&[key("m0")])[0];
        assert_eq!(
            screen.dispatch(Command::Undo(id)).unwrap(),
            vec![Effect::Move {
                keys: vec![key("m0")],
                from: FolderKind::Inbox,
                to: FolderKind::Inbox,
            }]
        );
        assert_eq!(screen.inbox().visible_count(), 2);
        assert_eq!(screen.dispatch(Command::Undo(id)), Err(Rejection::NothingToUndo));
    }

    #[test]
    fn settling_an_action_leaves_no_undo_behind() {
        let mut screen = screen(1);
        screen.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        screen.dispatch(Command::MoveTo(FolderKind::Archive)).unwrap();
        let id = screen.inbox().open_actions_for(&[key("m0")])[0];
        screen.dispatch(Command::Settle(id)).unwrap();
        assert_eq!(screen.dispatch(Command::Undo(id)), Err(Rejection::NothingToUndo));
    }

    #[test]
    fn a_search_is_a_filter_only_once_it_is_committed_and_a_bad_one_changes_nothing() {
        let mut screen = screen(1);
        screen.dispatch(Command::Search { text: "from:github".into(), run: false }).unwrap();
        assert!(!screen.inbox().has_search());
        let effects = screen
            .dispatch(Command::Search { text: "from:github".into(), run: true })
            .unwrap();
        assert_eq!(screen.inbox().query().map(|query| query.terms.len()), Some(1));
        match effects.first().unwrap() {
            Effect::FetchPage { query, cursor, .. } => {
                assert_eq!(query.as_ref().map(|query| query.terms.len()), Some(1));
                assert_eq!(*cursor, None);
            }
            other => panic!("expected a page, got {:?}", other),
        }
        assert!(matches!(
            screen.dispatch(Command::Search { text: "after:01-02-2026".into(), run: true }),
            Err(Rejection::SearchRejected(SearchParseError::BadDate { .. }))
        ));
        assert_eq!(screen.inbox().query().map(|query| query.terms.len()), Some(1));
        assert!(screen.inbox().search_invalid());
        screen.dispatch(Command::ClearSearch).unwrap();
        assert!(!screen.inbox().has_search());
        assert_eq!(screen.inbox().query(), None::<&SearchQuery>);
    }

    #[test]
    fn a_folder_where_the_search_matched_nothing_says_no_matches_not_no_mail() {
        let mut screen = screen(2);
        screen.dispatch(Command::Search { text: "from:ghost".into(), run: true }).unwrap();
        screen.dispatch(Command::ListLoaded { items: Vec::new(), cursor: None }).unwrap();
        assert_eq!(screen.inbox().status(), ListStatus::Empty(EmptyReason::NoMatches));
        assert_eq!(status_words(&screen.inbox().status()), "no matches");
    }

    #[test]
    fn mail_from_another_account_does_not_open_here() {
        let mut screen = screen(1);
        let foreign = MessageKey { account: AccountId::new("other"), remote_id: "m0".into() };
        assert_eq!(screen.dispatch(Command::SelectMessage(foreign.clone())), Err(Rejection::AccountMismatch));
        assert_eq!(screen.dispatch(Command::ToggleBulk(foreign)), Err(Rejection::AccountMismatch));
        assert_eq!(screen.dispatch(Command::SelectMessage(key("gone"))), Err(Rejection::UnknownMessage));
    }

    #[test]
    fn the_newest_letter_stays_open_while_an_older_one_folds_away() {
        let mut screen = screen(1);
        let entries = vec![entry("old", None), entry("new", Some("<old@x>"))];
        screen.dispatch(Command::SetThread { thread: thread("new"), entries }).unwrap();
        screen.dispatch(Command::Expand("old".into())).unwrap();
        assert!(screen.reader().is_expanded("old"));
        assert_eq!(
            screen.dispatch(Command::Collapse("new".into())),
            Err(Rejection::NewestStaysOpen)
        );
        assert_eq!(screen.dispatch(Command::Collapse("old".into())), Ok(Vec::new()));
        assert!(!screen.reader().is_expanded("old"));
        assert!(screen.reader().is_expanded("new"));
    }

    #[test]
    fn a_body_that_could_not_be_read_says_so_rather_than_showing_an_empty_letter() {
        let mut screen = screen(1);
        screen.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        screen.dispatch(Command::BodyFailed { key: key("m0"), reason: "gone".into() }).unwrap();
        assert_eq!(screen.reader().status(), ReaderStatus::Failed("gone".to_string()));
        assert_eq!(screen.reader().text(), None);
    }

    #[test]
    fn an_inline_picture_is_part_of_the_text_and_not_a_file_to_open() {
        let mut screen = screen(1);
        screen.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        screen.dispatch(Command::BodyLoaded(message("m0"))).unwrap();
        let names: Vec<&str> = screen
            .reader()
            .downloadable_attachments()
            .iter()
            .map(|meta| meta.filename.as_str())
            .collect();
        assert_eq!(names, vec!["invoice.pdf"]);
        assert_eq!(
            screen.dispatch(Command::Download { key: key("m0"), attachment_id: "a1".into() }).unwrap(),
            vec![Effect::DownloadAttachment { key: key("m0"), attachment_id: "a1".into() }]
        );
        assert_eq!(
            screen.dispatch(Command::Download { key: key("m0"), attachment_id: "a2".into() }),
            Err(Rejection::AlreadyInText)
        );
        assert_eq!(
            screen.dispatch(Command::Download { key: key("m0"), attachment_id: "nope".into() }),
            Err(Rejection::UnknownMessage)
        );
    }

    #[test]
    fn compose_opens_on_a_command_and_no_word_leaves_the_device_before_send() {
        let mut screen = screen(1);
        let effects =
            screen.dispatch(Command::Reply { mode: ReplyMode::Reply, origin: origin() }).unwrap();
        assert!(!effects.iter().any(|effect| matches!(effect, Effect::Send(_))));
        let tab = match effects.last().unwrap() {
            Effect::Compose(tab) => *tab,
            other => panic!("expected a compose tab, got {:?}", other),
        };
        screen.dispatch(Command::SetBodyText { tab, body: "on it".into() }).unwrap();
        assert!(!screen
            .dispatch(Command::SaveDraftNow(tab))
            .unwrap()
            .iter()
            .any(|effect| matches!(effect, Effect::Send(_))));
        assert_eq!(screen.composer().state_of(tab), Some(SendState::Draft));
    }

    #[test]
    fn a_new_reply_saves_the_draft_that_was_being_written_rather_than_losing_it() {
        let mut screen = screen(1);
        let first = opened(&mut screen, ReplyMode::Reply);
        screen.dispatch(Command::SetBodyText { tab: first, body: "half written".into() }).unwrap();
        let effects = screen.dispatch(Command::Reply { mode: ReplyMode::Forward, origin: origin() }).unwrap();
        assert!(matches!(effects.first().unwrap(), Effect::SaveDraft(_)));
        assert_eq!(screen.composer().tabs().len(), 2);
        assert_eq!(screen.composer().tab(first).unwrap().body, "half written");
    }

    #[test]
    fn a_reply_prefers_the_draft_that_already_answers_the_message() {
        let mut screen = screen(1);
        let entries = vec![
            ThreadEntry {
                id: "m0".into(),
                rfc_message_id: Some("<m0@x>".into()),
                in_reply_to: None,
                subject: "Invoice".into(),
                is_draft: false,
            },
            ThreadEntry {
                id: "d1".into(),
                rfc_message_id: Some("<d1@x>".into()),
                in_reply_to: Some("<m0@x>".into()),
                subject: "Re: Invoice".into(),
                is_draft: true,
            },
        ];
        screen.dispatch(Command::SetThread { thread: thread("m0"), entries }).unwrap();
        screen.set_drafts(vec![Draft {
            account: account(),
            local_id: "d1".into(),
            remote_id: Some("d1".into()),
            to: vec!["Ann <ann@x.com>".into()],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Re: Invoice".into(),
            plain: "already written".into(),
            in_reply_to: Some("<m0@x>".into()),
            references: Vec::new(),
            thread: Some(thread("m0")),
        }]);
        let tab = opened(&mut screen, ReplyMode::Reply);
        let tab = screen.composer().tab(tab).unwrap();
        assert_eq!(tab.body, "already written");
        assert_eq!(tab.remote_id.as_deref(), Some("d1"));
        assert_eq!(tab.to.len(), 1);
    }

    #[test]
    fn a_draft_written_elsewhere_is_not_quoted_a_second_time() {
        let mut screen = screen(1);
        let quoted = format!(
            "my answer\n\nOn Mon 1, Ann &lt;ann@x.com&gt; wrote:\n\n> the original text"
        );
        screen.set_drafts(vec![Draft {
            account: account(),
            local_id: "d2".into(),
            remote_id: Some("d2".into()),
            to: vec!["ann@x.com".into()],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Re: Invoice".into(),
            plain: quoted,
            in_reply_to: Some("<m0@x>".into()),
            references: Vec::new(),
            thread: Some(thread("m0")),
        }]);
        let entries = vec![
            ThreadEntry {
                id: "m0".into(),
                rfc_message_id: Some("<m0@x>".into()),
                in_reply_to: None,
                subject: "Invoice".into(),
                is_draft: false,
            },
            ThreadEntry {
                id: "d2".into(),
                rfc_message_id: None,
                in_reply_to: Some("<m0@x>".into()),
                subject: "Re: Invoice".into(),
                is_draft: true,
            },
        ];
        screen.dispatch(Command::SetThread { thread: thread("m0"), entries }).unwrap();
        let tab = opened(&mut screen, ReplyMode::Reply);
        let tab = screen.composer().tab(tab).unwrap();
        assert_eq!(tab.body, "my answer");
        let sent = tab.outgoing_text();
        assert_eq!(sent.matches("the original text").count(), 1);
    }

    #[test]
    fn sending_is_one_command_and_exactly_one_provider_call() {
        let mut screen = screen(1);
        let tab = opened(&mut screen, ReplyMode::Reply);
        screen.dispatch(Command::SetBodyText { tab, body: "on it".into() }).unwrap();
        let effects = screen.dispatch(Command::Send { tab, message_id: "<mid@lucina>".into() }).unwrap();
        assert_eq!(effects.len(), 1);
        assert!(matches!(effects.first().unwrap(), Effect::Send(_)));
        assert_eq!(
            screen.dispatch(Command::Send { tab, message_id: "<mid2@lucina>".into() }),
            Err(Rejection::SendInFlight)
        );
        screen
            .dispatch(Command::SendReported { tab, report: SendReport::Accepted { remote_id: None } })
            .unwrap();
        assert_eq!(screen.composer().state_of(tab), Some(SendState::Sent));
    }

    #[test]
    fn a_letter_that_went_out_is_not_handed_over_a_second_time() {
        let mut screen = screen(1);
        let tab = opened(&mut screen, ReplyMode::Reply);
        screen.dispatch(Command::SetBodyText { tab, body: "on it".into() }).unwrap();
        screen.dispatch(Command::Send { tab, message_id: "<mid@lucina>".into() }).unwrap();
        screen
            .dispatch(Command::SendReported { tab, report: SendReport::Accepted { remote_id: None } })
            .unwrap();
        assert_eq!(
            screen.dispatch(Command::Send { tab, message_id: "<mid2@lucina>".into() }),
            Err(Rejection::AlreadySent)
        );
        assert_eq!(screen.composer().tab(tab).unwrap().state, SendState::Sent);
    }

    #[test]
    fn a_letter_waits_for_the_link_instead_of_leaving_the_device() {
        let mut screen = screen(1);
        let tab = opened(&mut screen, ReplyMode::Reply);
        screen.dispatch(Command::SetBodyText { tab, body: "on it".into() }).unwrap();
        screen.dispatch(Command::SetConnection(ConnectionState::Reconnecting)).unwrap();
        assert_eq!(
            screen.dispatch(Command::Send { tab, message_id: "<m@l>".into() }),
            Err(Rejection::Offline)
        );
        assert_eq!(screen.composer().state_of(tab), Some(SendState::Draft));
        screen.dispatch(Command::SetConnection(ConnectionState::Online)).unwrap();
        assert!(screen.dispatch(Command::Send { tab, message_id: "<m@l>".into() }).is_ok());
    }

    #[test]
    fn a_send_that_may_have_arrived_is_reported_rather_than_repeated_on_its_own() {
        let mut screen = screen(1);
        let tab = opened(&mut screen, ReplyMode::Reply);
        screen.dispatch(Command::SetBodyText { tab, body: "on it".into() }).unwrap();
        screen.dispatch(Command::Send { tab, message_id: "<mid@lucina>".into() }).unwrap();
        screen
            .dispatch(Command::SendReported {
                tab,
                report: SendReport::Uncertain("connection lost".into()),
            })
            .unwrap();
        assert_eq!(screen.composer().state_of(tab), Some(SendState::DeliveryUnknown));
        assert!(!screen.composer().is_sending());
        // Only the user asks again, and then under the Message-ID it already had.
        let effects = screen.dispatch(Command::RetrySend(tab)).unwrap();
        match effects.first().unwrap() {
            Effect::Send(outgoing) => assert_eq!(outgoing.rfc_message_id, "<mid@lucina>"),
            other => panic!("expected a send, got {:?}", other),
        }
    }

    #[test]
    fn closing_a_tab_that_holds_unfinished_words_stores_them_first() {
        let mut screen = screen(1);
        let tab = match screen.dispatch(Command::NewMessage).unwrap().last().unwrap() {
            Effect::Compose(tab) => *tab,
            other => panic!("expected a compose tab, got {:?}", other),
        };
        screen
            .dispatch(Command::AddRecipient {
                tab,
                kind: RecipientKind::To,
                address: Address::email_only("ann@x.com"),
            })
            .unwrap();
        screen.dispatch(Command::SetBodyText { tab, body: "dear ann".into() }).unwrap();
        let effects = screen.dispatch(Command::CloseCompose(tab)).unwrap();
        assert_eq!(effects.len(), 1);
        assert!(matches!(effects.first().unwrap(), Effect::SaveDraft(_)));
        assert!(screen.composer().tab(tab).is_none());
    }

    #[test]
    fn a_draft_thrown_away_on_purpose_takes_its_stored_copy_with_it() {
        let mut screen = screen(1);
        let tab = opened(&mut screen, ReplyMode::Reply);
        screen.dispatch(Command::SetBodyText { tab, body: "dear ann".into() }).unwrap();
        screen.dispatch(Command::SaveDraftNow(tab)).unwrap();
        screen.dispatch(Command::DraftSaved { tab, remote_id: Some("d1".into()) }).unwrap();
        assert_eq!(
            screen.dispatch(Command::DiscardDraft(tab)).unwrap(),
            vec![Effect::DeleteDraft {
                account: account(),
                local_id: "screen-draft-1".into(),
                remote_id: Some("d1".into()),
            }]
        );
    }

    #[test]
    fn a_message_the_provider_deleted_leaves_the_list_and_the_reader() {
        let mut screen = screen(2);
        screen.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        screen.dispatch(Command::BodyLoaded(message("m0"))).unwrap();
        assert_eq!(
            screen.dispatch(Command::Delete).unwrap(),
            vec![Effect::DeleteMessage(key("m0"))]
        );
        assert_eq!(screen.inbox().visible_count(), 1);
        assert_eq!(screen.reader().status(), ReaderStatus::Idle);
    }

    #[test]
    fn deleting_a_selection_throws_every_tick_away_and_asks_once_for_each() {
        let mut screen = screen(3);
        screen.dispatch(Command::ToggleBulk(key("m0"))).unwrap();
        screen.dispatch(Command::ToggleBulk(key("m1"))).unwrap();
        assert_eq!(
            screen.dispatch(Command::Delete).unwrap(),
            vec![Effect::DeleteMessage(key("m0")), Effect::DeleteMessage(key("m1"))]
        );
        assert_eq!(screen.inbox().visible_count(), 1);
        assert!(screen.inbox().bulk_keys().is_empty());
    }

    #[test]
    fn switching_folder_drops_the_rows_and_leaves_the_body_behind() {
        let mut screen = screen(2);
        screen.dispatch(Command::SelectMessage(key("m0"))).unwrap();
        screen.dispatch(Command::BodyLoaded(message("m0"))).unwrap();
        screen.dispatch(Command::OpenFolder(FolderKind::Sent)).unwrap();
        assert_eq!(screen.inbox().status(), ListStatus::Idle);
        assert_eq!(screen.reader().status(), ReaderStatus::Idle);
        assert_eq!(screen.inbox().folder(), FolderKind::Sent);
    }

    #[test]
    fn a_letter_is_only_sent_from_an_address_the_account_owns() {
        let mut screen = screen(1);
        let tab = opened(&mut screen, ReplyMode::Reply);
        assert_eq!(
            screen.dispatch(Command::SetFromAlias { tab, alias: "someone@else.com".into() }),
            Err(Rejection::NotAnAlias)
        );
        screen
            .dispatch(Command::SetFromAlias { tab, alias: "me+work@example.com".into() })
            .unwrap();
        assert_eq!(screen.composer().tab(tab).unwrap().from_alias, "me+work@example.com");
    }

    #[test]
    fn a_recipient_taken_off_before_the_send_leaves_nothing_to_send_to() {
        let mut screen = screen(1);
        let tab = opened(&mut screen, ReplyMode::Reply);
        screen.dispatch(Command::SetBodyText { tab, body: "on it".into() }).unwrap();
        screen
            .dispatch(Command::RemoveRecipient {
                tab,
                kind: RecipientKind::To,
                email: "ann@x.com".into(),
            })
            .unwrap();
        assert_eq!(
            screen.dispatch(Command::Send { tab, message_id: "<m@l>".into() }),
            Err(Rejection::NoRecipients)
        );
        assert_eq!(screen.composer().state_of(tab), Some(SendState::Draft));
    }

    #[test]
    fn a_pasted_list_adds_the_addresses_it_was_given_and_nothing_else() {
        let mut screen = screen(1);
        let tab = opened(&mut screen, ReplyMode::Reply);
        screen
            .dispatch(Command::PasteRecipients {
                tab,
                kind: RecipientKind::Cc,
                text: "bob@x.com, carol@x.com, not an address".into(),
            })
            .unwrap();
        let held = screen.composer().tab(tab).unwrap();
        let cc: Vec<String> = held.cc.iter().map(|address| address.email.clone()).collect();
        assert_eq!(cc, vec!["bob@x.com".to_string(), "carol@x.com".to_string()]);
    }

    #[test]
    fn hiding_the_copy_line_takes_its_recipients_with_it() {
        let mut screen = screen(1);
        let tab = opened(&mut screen, ReplyMode::ReplyAll);
        assert!(screen.composer().tab(tab).unwrap().show_cc);
        screen.dispatch(Command::ShowCc { tab, visible: false }).unwrap();
        let held = screen.composer().tab(tab).unwrap();
        assert!(!held.show_cc);
        assert!(held.cc.is_empty());
    }

    #[test]
    fn a_form_letter_fills_an_empty_tab_and_skips_what_is_already_written() {
        let letter = Template {
            name: "Away".into(),
            subject: "Out of office".into(),
            body: "back on monday".into(),
            to: vec!["carol@x.com".into()],
        };
        let mut screen = screen(1);
        let answer = opened(&mut screen, ReplyMode::Reply);
        screen.dispatch(Command::SetBodyText { tab: answer, body: "my words".into() }).unwrap();
        screen.dispatch(Command::UseTemplate { tab: answer, template: letter.clone() }).unwrap();
        let held = screen.composer().tab(answer).unwrap();
        assert_eq!(held.body, "my words");
        assert_eq!(held.subject, "Re: Invoice");
        let blank = match screen.dispatch(Command::NewMessage).unwrap().last().unwrap() {
            Effect::Compose(tab) => *tab,
            other => panic!("expected a compose tab, got {:?}", other),
        };
        screen.dispatch(Command::UseTemplate { tab: blank, template: letter }).unwrap();
        let held = screen.composer().tab(blank).unwrap();
        assert_eq!(held.subject, "Out of office");
        assert_eq!(held.body, "back on monday");
        assert_eq!(held.to.len(), 1);
        assert_eq!(held.to[0].email, "carol@x.com");
    }

    #[test]
    fn a_file_on_the_letter_is_enough_to_send() {
        let mut screen = screen(1);
        let tab = opened(&mut screen, ReplyMode::Reply);
        screen.dispatch(Command::SetBodyText { tab, body: "  ".into() }).unwrap();
        assert_eq!(
            screen.dispatch(Command::Send { tab, message_id: "<m@l>".into() }),
            Err(Rejection::EmptyMessage)
        );
        screen.dispatch(Command::Attach { tab, meta: file("f1", "invoice.pdf") }).unwrap();
        let effects = screen.dispatch(Command::Send { tab, message_id: "<m@l>".into() }).unwrap();
        assert_eq!(effects.len(), 1);
        assert!(matches!(effects.first().unwrap(), Effect::Send(_)));
    }

    #[test]
    fn a_file_taken_off_the_letter_leaves_nothing_to_take() {
        let mut screen = screen(1);
        let tab = opened(&mut screen, ReplyMode::Reply);
        screen.dispatch(Command::Attach { tab, meta: file("f1", "invoice.pdf") }).unwrap();
        assert_eq!(screen.composer().tab(tab).unwrap().attachments.len(), 1);
        screen.dispatch(Command::Detach { tab, attachment_id: "f1".into() }).unwrap();
        assert!(screen.composer().tab(tab).unwrap().attachments.is_empty());
        assert_eq!(
            screen.dispatch(Command::Detach { tab, attachment_id: "f1".into() }),
            Err(Rejection::UnknownAttachment)
        );
    }
}
