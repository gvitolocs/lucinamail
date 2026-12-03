//! The reader: the one message whose body is in hand, plus the thread it belongs to.
//!
//! A body is read when the user selects a message and never while the list is being drawn.
//! What the reader shows is the plain text of that body; the markup a message arrived with is
//! not reachable through this type, so the app has nothing to draw but text.

use std::collections::{BTreeMap, BTreeSet};

use mail_core::{AttachmentMeta, Message, MessageKey, ThreadKey};

use crate::address::normalize;
use crate::reply::{bare_message_id, ThreadEntry};

/// Where the reader is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderStatus {
    /// Nothing is selected.
    Idle,
    /// A body was asked for and has not arrived.
    Loading,
    /// A body is on screen.
    Ready,
    /// The body could not be read, with the reason to show.
    Failed(String),
    /// Something is selected but its body cannot be read, and none was kept from before.
    Unreachable,
}

/// What selecting a message cost the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// The text was already in hand.
    Shown,
    /// The first look at this message: its body has to be read before it can be shown.
    NeedsBody(MessageKey),
    /// A read for this message is already on its way.
    InFlight,
    /// Nothing was read: the message is not reachable right now.
    Unreadable,
}

/// Words for mail that arrived without them.
pub const NO_SUBJECT: &str = "(no subject)";

#[derive(Debug, Clone)]
pub struct Reader {
    selection: Option<MessageKey>,
    loaded: Option<Message>,
    loading: bool,
    error: Option<String>,
    out_of_reach: bool,
    bodies: BTreeMap<String, Message>,
    attachments_open: bool,
    images_for_session: bool,
    trusted_senders: BTreeSet<String>,
    thread: Vec<ThreadEntry>,
    thread_drafts: Vec<ThreadEntry>,
    thread_key: Option<ThreadKey>,
    expanded: BTreeSet<String>,
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            selection: None,
            loaded: None,
            loading: false,
            error: None,
            out_of_reach: false,
            bodies: BTreeMap::new(),
            attachments_open: false,
            images_for_session: false,
            trusted_senders: BTreeSet::new(),
            thread: Vec::new(),
            thread_drafts: Vec::new(),
            thread_key: None,
            expanded: BTreeSet::new(),
        }
    }
}

impl Reader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn status(&self) -> ReaderStatus {
        if self.loaded.is_some() {
            ReaderStatus::Ready
        } else if let Some(message) = &self.error {
            ReaderStatus::Failed(message.clone())
        } else if self.loading {
            ReaderStatus::Loading
        } else if self.out_of_reach {
            ReaderStatus::Unreachable
        } else if self.selection.is_some() {
            ReaderStatus::Loading
        } else {
            ReaderStatus::Idle
        }
    }

    pub fn selection(&self) -> Option<&MessageKey> {
        self.selection.as_ref()
    }

    /// The plain text of the message on screen, or nothing until it arrives. A letter with no
    /// words in it is blank, not an empty string the screen would have to special-case.
    pub fn text(&self) -> Option<&str> {
        let message = self.loaded.as_ref()?;
        let text = message.body.plain.as_str();
        if text.trim().is_empty() {
            None
        } else {
            Some(text)
        }
    }

    /// Who the message on screen is from, for the trust-this-sender control.
    pub fn sender(&self) -> Option<&str> {
        self.loaded.as_ref().map(|message| message.summary.from_email.as_str())
    }

    pub fn subject(&self) -> Option<&str> {
        let message = self.loaded.as_ref()?;
        let subject = message.summary.subject.as_str();
        Some(if subject.trim().is_empty() { NO_SUBJECT } else { subject })
    }

    pub fn rfc_message_id(&self) -> Option<&str> {
        self.loaded.as_ref().and_then(|message| message.rfc_message_id.as_deref())
    }

    /// Every attachment the message declares, inline ones included.
    pub fn attachments(&self) -> Vec<&AttachmentMeta> {
        match &self.loaded {
            Some(message) => message.body.attachments.iter().collect(),
            None => Vec::new(),
        }
    }

    /// Attachments worth offering as a file. An inline picture is already part of the text.
    pub fn downloadable_attachments(&self) -> Vec<&AttachmentMeta> {
        self.attachments().into_iter().filter(|meta| meta.inline_cid.is_none()).collect()
    }

    pub fn attachments_are_open(&self) -> bool {
        self.attachments_open
    }

    pub fn toggle_attachments(&mut self) -> bool {
        self.attachments_open = !self.attachments_open;
        self.attachments_open
    }

    /// Selects a message. `can_read` is false when the connection is down, in which case a body
    /// that was never kept cannot be had.
    pub fn select(&mut self, key: &MessageKey, can_read: bool) -> Selection {
        self.error = None;
        self.out_of_reach = false;
        self.attachments_open = false;
        self.images_for_session = false;

        if self.selection.as_ref() == Some(key) && self.loading {
            return Selection::InFlight;
        }
        if let Some(cached) = self.bodies.get(&key.remote_id) {
            self.loaded = Some(cached.clone());
            self.selection = Some(key.clone());
            self.loading = false;
            return Selection::Shown;
        }

        self.loaded = None;
        self.selection = Some(key.clone());
        if can_read {
            self.loading = true;
            Selection::NeedsBody(key.clone())
        } else {
            self.out_of_reach = true;
            Selection::Unreadable
        }
    }

    /// Shows nothing, keeping the bodies that were already read.
    pub fn close(&mut self) {
        self.selection = None;
        self.loaded = None;
        self.loading = false;
        self.error = None;
        self.out_of_reach = false;
    }

    /// Reports a body that came back. True when it became the message on screen. A body that
    /// arrived after the user moved on is still kept, but it does not change what is shown.
    pub fn body_loaded(&mut self, message: Message) -> bool {
        let key = message.summary.key.clone();
        self.bodies.insert(key.remote_id.clone(), message.clone());
        self.loading = false;
        if self.selection.as_ref() == Some(&key) {
            self.error = None;
            self.out_of_reach = false;
            self.loaded = Some(message);
            self.thread_key = Some(key.thread);
            return true;
        }
        false
    }

    /// Reports a body that could not be read. True when the reader showed that failure.
    pub fn body_failed(&mut self, key: &MessageKey, message: impl Into<String>) -> bool {
        if self.selection.as_ref() != Some(key) {
            return false;
        }
        self.loading = false;
        self.out_of_reach = false;
        self.error = Some(message.into());
        true
    }

    /// Remote pictures stay blocked until the user allows them, for this message only.
    pub fn allow_images_for_session(&mut self) {
        self.images_for_session = true;
    }

    pub fn block_images_again(&mut self) {
        self.images_for_session = false;
    }

    /// Trusting a sender is a standing decision that outlives the message being read.
    pub fn trust_sender(&mut self, email: &str) {
        self.trusted_senders.insert(normalize(email));
    }

    pub fn untrust_sender(&mut self, email: &str) -> bool {
        self.trusted_senders.remove(&normalize(email))
    }

    pub fn is_trusted(&self, email: &str) -> bool {
        self.trusted_senders.contains(&normalize(email))
    }

    /// Whether remote pictures may be fetched for the message on screen.
    pub fn images_allowed(&self) -> bool {
        match &self.loaded {
            Some(message) => self.images_for_session || self.is_trusted(&message.summary.from_email),
            None => false,
        }
    }

    pub fn is_reading(&self, key: &MessageKey) -> bool {
        self.selection.as_ref() == Some(key)
    }

    /// Records the thread the reader belongs to, oldest message first.
    pub fn report_thread(&mut self, thread: ThreadKey, entries: Vec<ThreadEntry>) {
        self.thread_drafts = entries.iter().filter(|entry| entry.is_draft).cloned().collect();
        self.thread = entries.into_iter().filter(|entry| !entry.is_draft).collect();
        self.thread_key = Some(thread);
    }

    pub fn thread(&self) -> &[ThreadEntry] {
        &self.thread
    }

    /// The drafts reported for this thread, kept apart from the mail that was actually sent.
    pub fn thread_drafts(&self) -> &[ThreadEntry] {
        &self.thread_drafts
    }

    pub fn thread_key(&self) -> Option<&ThreadKey> {
        self.thread_key.as_ref()
    }

    /// Whether the newest message of the thread is the one being answered, which is the only
    /// case in which a draft that never recorded its answer may be resumed.
    pub fn is_answering_newest(&self, entry_id: &str) -> bool {
        self.thread.last().map(|entry| entry.id == entry_id).unwrap_or(false)
    }

    /// Drafts waiting in this thread, placed under the message each one answers.
    pub fn draft_cards(&self) -> BTreeMap<String, Vec<String>> {
        crate::reply::anchor_drafts(&self.thread, &self.thread_drafts)
    }

    /// The newest message is open; older ones stay folded until the user opens them.
    pub fn is_expanded(&self, entry_id: &str) -> bool {
        let newest = self.thread.last().map(|entry| entry.id == entry_id).unwrap_or(false);
        newest || self.expanded.contains(entry_id)
    }

    pub fn expand(&mut self, entry_id: &str) {
        self.expanded.insert(entry_id.to_string());
    }

    /// Folds a message away. The newest message and the one a draft is answering stay open.
    pub fn collapse(&mut self, entry_id: &str) -> bool {
        let newest = self.thread.last().map(|entry| entry.id == entry_id).unwrap_or(false);
        let answered = self
            .thread_drafts
            .iter()
            .any(|draft| !entry_id.is_empty() && bare_message_id(draft.in_reply_to.as_deref()) == entry_id);
        if newest || answered {
            return false;
        }
        self.expanded.remove(entry_id);
        true
    }

    /// Drops everything the reader held. The app calls this when an account is disconnected.
    pub fn forget(&mut self) {
        self.bodies.clear();
        self.expanded.clear();
        self.trusted_senders.clear();
        self.thread.clear();
        self.thread_drafts.clear();
        self.thread_key = None;
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_core::{FolderKind, MessageBody, MessageSummary, SendState, ThreadKey};
    use std::time::{Duration, SystemTime};

    fn key(id: &str) -> MessageKey {
        MessageKey {
            account: mail_core::AccountId::new("acct"),
            remote_id: id.to_string(),
        }
    }

    fn thread_key() -> ThreadKey {
        ThreadKey { account: mail_core::AccountId::new("acct"), remote_id: "t1".into() }
    }

    fn message(id: &str, plain: &str, html: Option<&str>) -> Message {
        Message {
            summary: MessageSummary {
                key: key(id),
                thread: thread_key(),
                from_name: "Ann".into(),
                from_email: "ann@example.com".into(),
                subject: String::new(),
                preview: plain.chars().take(20).collect(),
                internal_date: (SystemTime::UNIX_EPOCH + Duration::from_secs(100)).into(),
                unread: true,
                starred: false,
                has_attachment: false,
                folder: FolderKind::Inbox,
            },
            body: MessageBody {
                plain: plain.to_string(),
                sanitized_html: html.map(str::to_string),
                attachments: Vec::new(),
            },
            rfc_message_id: Some(format!("<{}@x>", id)),
            label_ids: Vec::new(),
        }
    }

    fn entry(id: &str) -> ThreadEntry {
        ThreadEntry {
            id: id.to_string(),
            rfc_message_id: Some(format!("<{}@x>", id)),
            in_reply_to: None,
            subject: String::new(),
            is_draft: false,
        }
    }

    #[test]
    fn a_reader_with_nothing_selected_holds_no_text() {
        let reader = Reader::new();
        assert_eq!(reader.status(), ReaderStatus::Idle);
        assert_eq!(reader.text(), None);
        assert!(reader.attachments().is_empty());
    }

    #[test]
    fn selecting_a_message_asks_for_its_body_before_showing_anything() {
        let mut reader = Reader::new();
        assert_eq!(reader.select(&key("m1"), true), Selection::NeedsBody(key("m1")));
        assert_eq!(reader.status(), ReaderStatus::Loading);
        assert_eq!(reader.text(), None);
    }

    #[test]
    fn the_reader_shows_the_plain_body_and_not_the_markup_it_arrived_with() {
        let mut reader = Reader::new();
        reader.select(&key("m1"), true);
        reader.body_loaded(message("m1", "hello in plain", Some("<p>hello <b>in html</b></p>")));
        assert_eq!(reader.status(), ReaderStatus::Ready);
        assert_eq!(reader.text(), Some("hello in plain"));
    }

    #[test]
    fn selecting_the_same_message_again_reads_nothing_more() {
        let mut reader = Reader::new();
        reader.select(&key("m1"), true);
        assert_eq!(reader.select(&key("m1"), true), Selection::InFlight);
        reader.body_loaded(message("m1", "body", None));
        assert_eq!(reader.select(&key("m1"), true), Selection::Shown);
    }

    #[test]
    fn a_message_that_was_read_before_is_shown_without_another_read() {
        let mut reader = Reader::new();
        reader.select(&key("m1"), true);
        reader.body_loaded(message("m1", "first", None));
        reader.select(&key("m2"), true);
        reader.body_loaded(message("m2", "second", None));
        assert_eq!(reader.select(&key("m1"), true), Selection::Shown);
        assert_eq!(reader.text(), Some("first"));
    }

    #[test]
    fn a_body_that_arrives_after_the_user_moved_on_does_not_jump_the_reader_back() {
        let mut reader = Reader::new();
        reader.select(&key("m1"), true);
        reader.select(&key("m2"), true);
        reader.body_loaded(message("m2", "two", None));
        assert!(!reader.body_loaded(message("m1", "one", None)));
        assert_eq!(reader.text(), Some("two"));
        assert!(reader.bodies.contains_key("m1"));
    }

    #[test]
    fn a_body_that_cannot_be_read_leaves_the_reader_showing_the_reason() {
        let mut reader = Reader::new();
        reader.select(&key("m1"), true);
        assert!(reader.body_failed(&key("m1"), "not found"));
        assert_eq!(reader.status(), ReaderStatus::Failed("not found".to_string()));
        assert_eq!(reader.text(), None);
    }

    #[test]
    fn a_failure_for_a_message_that_is_no_longer_open_is_dropped() {
        let mut reader = Reader::new();
        reader.select(&key("m1"), true);
        reader.select(&key("m2"), true);
        assert!(!reader.body_failed(&key("m1"), "gone"));
        assert_eq!(reader.status(), ReaderStatus::Loading);
    }

    #[test]
    fn selecting_without_a_connection_shows_an_unreachable_reader_and_asks_for_nothing() {
        let mut reader = Reader::new();
        assert_eq!(reader.select(&key("m1"), false), Selection::Unreadable);
        assert_eq!(reader.status(), ReaderStatus::Unreachable);
        assert_eq!(reader.text(), None);
    }

    #[test]
    fn a_message_kept_from_before_is_still_readable_while_offline() {
        let mut reader = Reader::new();
        reader.select(&key("m1"), true);
        reader.body_loaded(message("m1", "kept", None));
        reader.close();
        assert_eq!(reader.select(&key("m1"), false), Selection::Shown);
        assert_eq!(reader.text(), Some("kept"));
    }

    #[test]
    fn attachments_are_only_known_once_the_body_is_in_hand() {
        let mut reader = Reader::new();
        let mut mail = message("m1", "see attached", None);
        mail.body.attachments = vec![AttachmentMeta {
            id: "a1".into(),
            filename: "invoice.pdf".into(),
            mime: "application/pdf".into(),
            size: 1024,
            inline_cid: None,
        }];
        assert!(reader.attachments().is_empty());
        reader.select(&key("m1"), true);
        reader.body_loaded(mail);
        assert_eq!(reader.attachments().len(), 1);
        assert_eq!(reader.downloadable_attachments().len(), 1);
    }

    #[test]
    fn an_inline_picture_is_part_of_the_text_not_a_file_to_save() {
        let mut reader = Reader::new();
        let mut mail = message("m1", "look", None);
        mail.body.attachments = vec![AttachmentMeta {
            id: "i1".into(),
            filename: "logo.png".into(),
            mime: "image/png".into(),
            size: 10,
            inline_cid: Some("<i1>".into()),
        }];
        reader.select(&key("m1"), true);
        reader.body_loaded(mail);
        assert_eq!(reader.attachments().len(), 1);
        assert!(reader.downloadable_attachments().is_empty());
    }

    #[test]
    fn the_attachment_list_opens_and_closes_and_starts_closed() {
        let mut reader = Reader::new();
        assert!(!reader.attachments_are_open());
        assert!(reader.toggle_attachments());
        assert!(!reader.toggle_attachments());
    }

    #[test]
    fn switching_the_message_blocks_a_previous_one_time_image_permission() {
        let mut reader = Reader::new();
        reader.select(&key("m1"), true);
        reader.body_loaded(message("m1", "one", None));
        reader.allow_images_for_session();
        assert!(reader.images_allowed());
        reader.select(&key("m2"), true);
        reader.body_loaded(message("m2", "two", None));
        assert!(!reader.images_allowed());
    }

    #[test]
    fn trusting_a_sender_carries_over_to_the_next_message_from_them() {
        let mut reader = Reader::new();
        reader.select(&key("m1"), true);
        reader.body_loaded(message("m1", "one", None));
        reader.trust_sender("Ann@Example.com");
        assert!(reader.images_allowed());
        reader.select(&key("m2"), true);
        reader.body_loaded(message("m2", "two", None));
        assert!(reader.images_allowed());
        assert!(reader.untrust_sender("ann@example.com"));
        assert!(!reader.images_allowed());
    }

    #[test]
    fn the_newest_message_of_a_thread_is_open_and_the_older_ones_are_folded() {
        let mut reader = Reader::new();
        reader.report_thread(thread_key(), vec![entry("a"), entry("b")]);
        assert!(reader.is_expanded("b"));
        assert!(!reader.is_expanded("a"));
        reader.expand("a");
        assert!(reader.is_expanded("a"));
        assert!(reader.collapse("a"));
        assert!(!reader.is_expanded("a"));
    }

    #[test]
    fn the_message_being_answered_cannot_be_folded_away() {
        let mut reader = Reader::new();
        let draft = ThreadEntry {
            id: "d1".into(),
            rfc_message_id: None,
            in_reply_to: Some("<a@x>".into()),
            subject: "Re: hi".into(),
            is_draft: true,
        };
        reader.report_thread(thread_key(), vec![entry("a"), entry("b"), draft]);
        reader.expand("a");
        assert!(!reader.collapse("a"));
        assert!(!reader.collapse("b"));
        assert_eq!(reader.draft_cards().get("a"), Some(&vec!["d1".to_string()]));
    }

    #[test]
    fn only_an_answer_to_the_newest_message_may_resume_a_bare_draft() {
        let mut reader = Reader::new();
        reader.report_thread(thread_key(), vec![entry("a"), entry("b")]);
        assert!(reader.is_answering_newest("b"));
        assert!(!reader.is_answering_newest("a"));
    }

    #[test]
    fn a_message_that_arrived_without_a_subject_still_has_a_title() {
        let mut reader = Reader::new();
        reader.select(&key("m1"), true);
        reader.body_loaded(message("m1", "body", None));
        assert_eq!(reader.subject(), Some(NO_SUBJECT));
    }

    #[test]
    fn closing_the_reader_keeps_read_bodies_but_forgetting_drops_them_with_the_trust() {
        let mut reader = Reader::new();
        reader.select(&key("m1"), true);
        reader.body_loaded(message("m1", "one", None));
        reader.trust_sender("ann@example.com");
        reader.close();
        assert_eq!(reader.status(), ReaderStatus::Idle);
        assert_eq!(reader.select(&key("m1"), true), Selection::Shown);
        reader.forget();
        assert_eq!(reader.select(&key("m1"), true), Selection::NeedsBody(key("m1")));
        assert!(!reader.is_trusted("ann@example.com"));
    }
}
