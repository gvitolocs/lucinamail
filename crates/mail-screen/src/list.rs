//! The message list: pages of summaries, selection, bulk selection, search text and the
//! optimistic layer that makes an action show up before the provider answers.
//!
//! The list is a `Vec` of [`mail_core::MessageSummary`] and nothing else. A row never carries a
//! body, and reading a body is a separate command triggered by selection. Provider order is
//! preserved: the screen does not re-sort mail it was handed.

use std::collections::{BTreeMap, BTreeSet};

use mail_core::{
    parse_search, AccountId, FolderKind, MessageKey, MessageSummary, SearchParseError, SearchQuery,
};

use crate::actions::{move_hides_row, ActionKind, PendingAction, PendingActions, RowFlags};

/// The state the list is in. Empty, loading and failed are states the app draws, not comments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListStatus {
    /// Nothing asked for yet, so there is no list to show.
    Idle,
    /// The first page is on its way.
    Loading,
    /// Asked, answered, nothing to show.
    Empty(EmptyReason),
    Ready,
    /// The list could not be read. The reason is the provider's, shown to the user.
    Failed(String),
}

/// Why an empty list is empty, because the remedy differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyReason {
    /// This folder holds no mail.
    NoMail,
    /// The search matched nothing.
    NoMatches,
    /// Rows are only hidden behind an action that has not settled yet: undo brings them back.
    PendingAction,
}

/// Label chips an unsettled action put on or took off a row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelOverlay {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// What happened when the keyboard asked for the next or previous row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Moved(usize),
    /// Nothing was open, so the walk opened the first or last row instead.
    Opened(usize),
    AtStart,
    AtEnd,
    Empty,
}

#[derive(Debug, Clone, Default)]
struct Page {
    items: Vec<MessageSummary>,
    next: Option<String>,
}

/// One folder of one account.
#[derive(Debug, Clone)]
pub struct Inbox {
    account: AccountId,
    folder: FolderKind,
    pages: Vec<Page>,
    hidden: BTreeSet<String>,
    labels: BTreeMap<String, LabelOverlay>,
    pending: PendingActions,
    selection: Option<usize>,
    bulk: Vec<String>,
    bulk_all: bool,
    started: bool,
    fetching: bool,
    appending: bool,
    error: Option<String>,
    search_text: String,
    search: Option<SearchQuery>,
    search_invalid: bool,
    auto_read: bool,
}

impl Inbox {
    pub fn new(account: AccountId, folder: FolderKind) -> Self {
        Self {
            account,
            folder,
            pages: Vec::new(),
            hidden: BTreeSet::new(),
            labels: BTreeMap::new(),
            pending: PendingActions::new(),
            selection: None,
            bulk: Vec::new(),
            bulk_all: false,
            started: false,
            fetching: false,
            appending: false,
            error: None,
            search_text: String::new(),
            search: None,
            search_invalid: false,
            auto_read: true,
        }
    }

    pub fn account(&self) -> &AccountId {
        &self.account
    }

    pub fn folder(&self) -> FolderKind {
        self.folder
    }

    /// Opening a folder starts from nothing: no rows, no selection, no bulk set. A search that
    /// is still being typed carries over, because the user did not change it.
    pub fn set_folder(&mut self, folder: FolderKind) {
        if folder == self.folder {
            return;
        }
        self.folder = folder;
        self.reset();
    }

    fn reset(&mut self) {
        self.pages.clear();
        self.hidden.clear();
        self.labels.clear();
        self.pending = PendingActions::new();
        self.selection = None;
        self.bulk.clear();
        self.bulk_all = false;
        self.started = false;
        self.fetching = false;
        self.appending = false;
        self.error = None;
    }

    pub fn status(&self) -> ListStatus {
        if self.fetching {
            return ListStatus::Loading;
        }
        if !self.started {
            return match &self.error {
                Some(message) => ListStatus::Failed(message.clone()),
                None => ListStatus::Idle,
            };
        }
        if self.visible_count() == 0 {
            if let Some(message) = &self.error {
                return ListStatus::Failed(message.clone());
            }
            return ListStatus::Empty(self.empty_reason());
        }
        ListStatus::Ready
    }

    fn empty_reason(&self) -> EmptyReason {
        if self.search.is_some() {
            EmptyReason::NoMatches
        } else if !self.hidden.is_empty() {
            EmptyReason::PendingAction
        } else {
            EmptyReason::NoMail
        }
    }

    /// The rows to draw, in the order to draw them.
    pub fn visible(&self) -> Vec<&MessageSummary> {
        self.pages
            .iter()
            .flat_map(|page| page.items.iter())
            .filter(|row| !self.hidden.contains(&row.key.remote_id))
            .collect()
    }

    pub fn visible_count(&self) -> usize {
        self.visible().len()
    }

    pub fn is_empty(&self) -> bool {
        self.visible_count() == 0
    }

    pub fn unread_count(&self) -> usize {
        self.visible().iter().filter(|row| row.unread).count()
    }

    /// Marks that a page was asked for, which is what turns an idle list into a loading one.
    pub fn begin_fetch(&mut self) {
        self.started = true;
        self.fetching = true;
        self.error = None;
    }

    pub fn begin_append(&mut self) {
        self.appending = true;
    }

    pub fn loading_more(&self) -> bool {
        self.appending
    }

    pub fn failed(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
        self.fetching = false;
        self.appending = false;
    }

    /// A fresh first page replaces everything: an old page is not mixed into new mail.
    pub fn first_page_loaded(&mut self, items: Vec<MessageSummary>, next: Option<String>) {
        self.pages = vec![Page { items, next }];
        self.started = true;
        self.fetching = false;
        self.appending = false;
        self.error = None;
        let present: BTreeSet<String> = self
            .pages
            .iter()
            .flat_map(|page| page.items.iter())
            .map(|row| row.key.remote_id.clone())
            .collect();
        self.hidden.retain(|id| present.contains(id));
        self.labels.retain(|id, _| present.contains(id));
        if !self.bulk_all {
            self.bulk.retain(|id| present.contains(id));
        }
        if self.selection.map(|index| index >= self.visible_count()).unwrap_or(false) {
            self.selection = None;
        }
    }

    pub fn page_appended(&mut self, items: Vec<MessageSummary>, next: Option<String>) {
        if !self.started {
            self.first_page_loaded(items, next);
            return;
        }
        self.pages.push(Page { items, next });
        self.appending = false;
    }

    /// The token for the page after the last one held, or `None` at the end of the folder.
    pub fn next_cursor(&self) -> Option<&str> {
        self.pages.last().and_then(|page| page.next.as_deref())
    }

    /// False once the last loaded page reported no further token.
    pub fn has_more(&self) -> bool {
        match self.pages.last() {
            Some(page) => page.next.is_some(),
            None => true,
        }
    }

    /// Drops pages the reader can no longer see, so a refresh is not one round trip per page.
    /// The first page is never dropped.
    pub fn trim_pages(&mut self, keep: usize) {
        if keep == 0 || self.appending || self.fetching {
            return;
        }
        if self.pages.len() > keep {
            self.pages.truncate(keep);
            if self.selection.map(|index| index >= self.visible_count()).unwrap_or(false) {
                self.selection = None;
            }
        }
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn select(&mut self, index: usize) -> Option<&MessageSummary> {
        let rows = self.visible();
        if index >= rows.len() {
            return None;
        }
        self.selection = Some(index);
        Some(rows[index])
    }

    pub fn select_key(&mut self, key: &MessageKey) -> Option<usize> {
        let index = self.visible().iter().position(|row| row.key == *key);
        match index {
            Some(index) => self.selection = Some(index),
            None => self.selection = None,
        }
        index
    }

    pub fn selection(&self) -> Option<usize> {
        self.selection
    }

    pub fn selected(&self) -> Option<&MessageSummary> {
        let index = self.selection?;
        self.visible().get(index).copied()
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// Walks the selection without wrapping: the ends are refused rather than closed.
    pub fn step(&mut self, delta: isize) -> Step {
        let count = self.visible_count();
        if count == 0 {
            self.selection = None;
            return Step::Empty;
        }
        let current = match self.selection {
            Some(index) => index as isize,
            None => {
                let opened = if delta < 0 { count - 1 } else { 0 };
                self.selection = Some(opened);
                return Step::Opened(opened);
            }
        };
        let target = current + delta;
        if target < 0 {
            return Step::AtStart;
        }
        if target as usize >= count {
            return Step::AtEnd;
        }
        self.selection = Some(target as usize);
        Step::Moved(target as usize)
    }

    pub fn toggle_bulk(&mut self, key: &MessageKey) -> bool {
        if key.account != self.account {
            return false;
        }
        match self.bulk.iter().position(|id| *id == key.remote_id) {
            Some(index) => {
                self.bulk.remove(index);
                false
            }
            None => {
                if self.visible().iter().any(|row| row.key == *key) {
                    self.bulk.push(key.remote_id.clone());
                    return true;
                }
                false
            }
        }
    }

    /// Selects what is on screen. Reaching past the loaded pages is a separate command.
    pub fn select_all_loaded(&mut self) {
        self.bulk = self.visible().iter().map(|row| row.key.remote_id.clone()).collect();
        self.bulk_all = false;
    }

    pub fn select_everything_matching(&mut self, keys: &[MessageKey]) {
        self.bulk = keys
            .iter()
            .filter(|key| key.account == self.account)
            .map(|key| key.remote_id.clone())
            .collect();
        self.bulk_all = true;
    }

    pub fn selecting_everything(&self) -> bool {
        self.bulk_all
    }

    pub fn clear_bulk(&mut self) {
        self.bulk.clear();
        self.bulk_all = false;
    }

    /// The mail a bulk action covers. When the whole query was selected this includes ids that
    /// are not loaded yet, so acting on the selection reaches everything it promised.
    pub fn bulk_keys(&self) -> Vec<MessageKey> {
        self.bulk
            .iter()
            .map(|id| MessageKey { account: self.account.clone(), remote_id: id.clone() })
            .collect()
    }

    pub fn is_bulk_selected(&self, key: &MessageKey) -> bool {
        self.bulk.iter().any(|id| *id == key.remote_id)
    }

    /// Applies an action locally and remembers what to put back. Rows outside this account are
    /// ignored: one inbox never touches another account's mail.
    pub fn apply(&mut self, kind: ActionKind, keys: &[MessageKey]) -> PendingAction {
        let mut previous = Vec::new();
        let mut hid = Vec::new();
        let mut labels = Vec::new();

        for key in keys {
            if key.account != self.account {
                continue;
            }
            let flags = match self.flags_of(key) {
                Some(flags) => flags,
                None => continue,
            };
            previous.push((key.clone(), flags));
            let row = self.row_mut(key);
            match &kind {
                ActionKind::Move { to } => {
                    if let Some(row) = row {
                        row.folder = *to;
                    }
                    if move_hides_row(self.folder, *to) {
                        self.hidden.insert(key.remote_id.clone());
                        hid.push(key.clone());
                    } else {
                        self.hidden.remove(&key.remote_id);
                    }
                }
                ActionKind::Read { unread } => {
                    if let Some(row) = row {
                        row.unread = *unread;
                    }
                }
                ActionKind::Star { starred } => {
                    if let Some(row) = row {
                        row.starred = *starred;
                    }
                }
                ActionKind::Labels { add, remove } => {
                    drop(row);
                    let entry = self.labels.entry(key.remote_id.clone()).or_default();
                    for label in add {
                        if !entry.added.iter().any(|held| held == label) {
                            entry.added.push(label.clone());
                        }
                        entry.removed.retain(|held| held != label);
                    }
                    for label in remove {
                        if !entry.removed.iter().any(|held| held == label) {
                            entry.removed.push(label.clone());
                        }
                        entry.added.retain(|held| held != label);
                    }
                    labels.push((key.clone(), add.clone(), remove.clone()));
                }
            }
        }

        let action = PendingAction { id: self.pending.next_id(), kind, previous, hid, labels };
        self.pending.record(action.clone());
        action
    }

    /// The provider answered: the local change stands and stops being undoable.
    pub fn settle(&mut self, id: u64) -> Option<PendingAction> {
        self.pending.settle(id)
    }

    /// Puts every row back the way it was, including whether it was hidden.
    pub fn undo(&mut self, id: u64) -> Option<PendingAction> {
        let action = self.pending.take(id)?;
        for (key, flags) in &action.previous {
            if let Some(row) = self.row_mut(key) {
                row.unread = flags.unread;
                row.starred = flags.starred;
                row.folder = flags.folder;
            }
        }
        for key in &action.hid {
            self.hidden.remove(&key.remote_id);
        }
        for (key, added, removed) in &action.labels {
            if let Some(entry) = self.labels.get_mut(&key.remote_id) {
                entry.added.retain(|label| !added.contains(label));
                entry.removed.retain(|label| !removed.contains(label));
            }
        }
        Some(action)
    }

    pub fn pending(&self) -> &PendingActions {
        &self.pending
    }

    pub fn open_actions_for(&self, keys: &[MessageKey]) -> Vec<u64> {
        self.pending.open_for(keys)
    }

    /// A row that no longer exists: dropped from the pages, the hides and the selection.
    pub fn remove(&mut self, key: &MessageKey) -> bool {
        let mut removed = false;
        for page in self.pages.iter_mut() {
            let before = page.items.len();
            page.items.retain(|row| row.key != *key);
            removed |= before != page.items.len();
        }
        self.hidden.remove(&key.remote_id);
        self.labels.remove(&key.remote_id);
        self.bulk.retain(|id| *id != key.remote_id);
        if self.selected().map(|row| &row.key == key).unwrap_or(false) {
            self.selection = None;
        } else if self.selection.map(|index| index >= self.visible_count()).unwrap_or(false) {
            self.selection = None;
        }
        removed
    }

    pub fn set_unread_in_place(&mut self, key: &MessageKey, unread: bool) {
        if let Some(row) = self.row_mut(key) {
            row.unread = unread;
        }
    }

    pub fn labels_on(&self, key: &MessageKey) -> Option<&LabelOverlay> {
        self.labels.get(&key.remote_id)
    }

    pub fn set_search_text(&mut self, text: &str) {
        self.search_text = text.to_string();
    }

    pub fn search_text(&self) -> &str {
        &self.search_text
    }

    pub fn search_invalid(&self) -> bool {
        self.search_invalid
    }

    pub fn query(&self) -> Option<&SearchQuery> {
        self.search.as_ref()
    }

    /// Turns the typed text into the operator query the search crate runs. Bad operators are
    /// refused and the last good query stays in force, so a typo does not wipe the list.
    pub fn commit_search(&mut self) -> Result<Option<SearchQuery>, SearchParseError> {
        let text = self.search_text.trim().to_string();
        if text.is_empty() {
            self.search = None;
            self.search_invalid = false;
            return Ok(None);
        }
        match parse_search(&text) {
            Ok(query) => {
                self.search_invalid = false;
                self.search = Some(query.clone());
                Ok(Some(query))
            }
            Err(error) => {
                self.search_invalid = true;
                Err(error)
            }
        }
    }

    pub fn clear_search(&mut self) {
        self.search_text.clear();
        self.search = None;
        self.search_invalid = false;
    }

    pub fn has_search(&self) -> bool {
        self.search.is_some()
    }

    pub fn set_auto_read(&mut self, enabled: bool) {
        self.auto_read = enabled;
    }

    pub fn auto_read(&self) -> bool {
        self.auto_read
    }

    fn row_mut(&mut self, key: &MessageKey) -> Option<&mut MessageSummary> {
        self.pages
            .iter_mut()
            .flat_map(|page| page.items.iter_mut())
            .find(|row| row.key == *key)
    }

    /// The flags a row carries before an action touches them, which is what undo puts back.
    fn flags_of(&self, key: &MessageKey) -> Option<RowFlags> {
        self.visible()
            .iter()
            .find(|row| row.key == *key)
            .map(|row| RowFlags { unread: row.unread, starred: row.starred, folder: row.folder })
            .or_else(|| {
                self.pages
                    .iter()
                    .flat_map(|page| page.items.iter())
                    .find(|row| row.key == *key)
                    .map(|row| {
                        RowFlags { unread: row.unread, starred: row.starred, folder: row.folder }
                    })
            })
    }
}

/// Merges several accounts into one newest-first list, which is what the all-inboxes view
/// shows. A row is identified by its account and id, so two accounts holding the same id are
/// two rows.
pub fn merge_inboxes(inboxes: &[&Inbox]) -> Vec<MessageSummary> {
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut merged: Vec<MessageSummary> = Vec::new();
    for inbox in inboxes {
        for row in inbox.visible() {
            let slot = (row.key.account.as_str().to_string(), row.key.remote_id.clone());
            if seen.insert(slot) {
                merged.push(row.clone());
            }
        }
    }
    merged.sort_by(|a, b| {
        b.internal_date
            .cmp(&a.internal_date)
            .then_with(|| a.key.remote_id.cmp(&b.key.remote_id))
    });
    merged
}

/// A row's title. Mail with no subject is common and must not render as an empty line.
pub fn display_subject(subject: &str) -> &str {
    if subject.trim().is_empty() {
        "(no subject)"
    } else {
        subject
    }
}

/// Who a row is from: the name it came with, else the address, else nothing.
pub fn display_sender(row: &MessageSummary) -> &str {
    if !row.from_name.trim().is_empty() {
        row.from_name.as_str()
    } else if !row.from_email.trim().is_empty() {
        row.from_email.as_str()
    } else {
        "Unknown sender"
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

    fn row(id: &str, seconds: u64, unread: bool) -> MessageSummary {
        MessageSummary {
            key: MessageKey { account: account(), remote_id: id.to_string() },
            thread: mail_core::ThreadKey { account: account(), remote_id: format!("t{}", id) },
            from_name: format!("Sender {}", id),
            from_email: format!("{}@example.com", id),
            subject: format!("Subject {}", id),
            preview: "preview".to_string(),
            internal_date: at(seconds).into(),
            unread,
            starred: false,
            has_attachment: false,
            folder: FolderKind::Inbox,
        }
    }

    fn inbox_with(ids: &[(&str, u64)]) -> Inbox {
        let mut inbox = Inbox::new(account(), FolderKind::Inbox);
        inbox.begin_fetch();
        inbox.first_page_loaded(
            ids.iter().map(|(id, secs)| row(id, *secs, true)).collect(),
            None,
        );
        inbox
    }

    #[test]
    fn a_list_that_was_never_asked_for_is_idle_not_empty() {
        let inbox = Inbox::new(account(), FolderKind::Inbox);
        assert_eq!(inbox.status(), ListStatus::Idle);
    }

    #[test]
    fn asking_for_a_page_makes_the_list_loading() {
        let mut inbox = Inbox::new(account(), FolderKind::Inbox);
        inbox.begin_fetch();
        assert_eq!(inbox.status(), ListStatus::Loading);
    }

    #[test]
    fn an_answered_folder_with_nothing_in_it_is_empty_not_loading() {
        let mut inbox = Inbox::new(account(), FolderKind::Inbox);
        inbox.begin_fetch();
        inbox.first_page_loaded(Vec::new(), None);
        assert_eq!(inbox.status(), ListStatus::Empty(EmptyReason::NoMail));
    }

    #[test]
    fn a_failed_first_page_is_a_failure_the_app_can_show() {
        let mut inbox = Inbox::new(account(), FolderKind::Inbox);
        inbox.begin_fetch();
        inbox.failed("rate limited");
        assert_eq!(inbox.status(), ListStatus::Failed("rate limited".to_string()));
    }

    #[test]
    fn a_failed_refresh_keeps_the_rows_that_are_already_on_screen() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        inbox.begin_fetch();
        inbox.failed("offline");
        assert_eq!(inbox.status(), ListStatus::Ready);
        assert_eq!(inbox.visible_count(), 1);
    }

    #[test]
    fn rows_draw_in_the_order_the_provider_gave_them() {
        let inbox = inbox_with(&[("new", 300), ("old", 100), ("mid", 200)]);
        let ids: Vec<&str> = inbox.visible().iter().map(|r| r.key.remote_id.as_str()).collect();
        assert_eq!(ids, vec!["new", "old", "mid"]);
    }

    #[test]
    fn a_new_first_page_replaces_the_previous_one() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        inbox.page_appended(vec![row("m2", 20, true)], None);
        assert_eq!(inbox.visible_count(), 2);
        inbox.first_page_loaded(vec![row("m3", 30, true)], None);
        assert_eq!(inbox.visible().iter().map(|r| r.key.remote_id.as_str()).collect::<Vec<&str>>(), vec!["m3"]);
    }

    #[test]
    fn the_end_of_a_folder_is_known_from_its_last_page_token() {
        let mut inbox = Inbox::new(account(), FolderKind::Inbox);
        inbox.begin_fetch();
        inbox.first_page_loaded(vec![row("m1", 10)], Some("page2".to_string()));
        assert!(inbox.has_more());
        assert_eq!(inbox.next_cursor(), Some("page2"));
        inbox.page_appended(vec![row("m2", 20)], None);
        assert!(!inbox.has_more());
        assert_eq!(inbox.next_cursor(), None);
    }

    #[test]
    fn trimming_pages_drops_only_what_cannot_be_seen_and_never_the_first_page() {
        let mut inbox = Inbox::new(account(), FolderKind::Inbox);
        inbox.begin_fetch();
        inbox.first_page_loaded(vec![row("m1", 10)], Some("p2".into()));
        inbox.page_appended(vec![row("m2", 20)], Some("p3".into()));
        inbox.page_appended(vec![row("m3", 30)], None);
        inbox.trim_pages(0);
        assert_eq!(inbox.page_count(), 3);
        inbox.trim_pages(1);
        assert_eq!(inbox.page_count(), 1);
        assert_eq!(inbox.next_cursor(), Some("p2"));
    }

    #[test]
    fn selecting_a_row_points_at_it_without_touching_any_other_row() {
        let mut inbox = inbox_with(&[("m1", 10), ("m2", 20)]);
        assert_eq!(inbox.select(1).map(|r| r.key.remote_id.as_str()), Some("m2"));
        assert_eq!(inbox.selected().map(|r| r.key.remote_id.as_str()), Some("m2"));
        assert_eq!(inbox.select(9), None);
    }

    #[test]
    fn selecting_a_row_that_is_not_here_finds_nothing() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        let foreign = MessageKey { account: AccountId::new("other"), remote_id: "m1".into() };
        assert_eq!(inbox.select_key(&foreign), None);
        assert_eq!(inbox.selection(), None);
    }

    #[test]
    fn next_and_previous_stop_at_the_ends_instead_of_wrapping_or_closing() {
        let mut inbox = inbox_with(&[("m1", 10), ("m2", 20)]);
        assert_eq!(inbox.step(-1), Step::Opened(1));
        assert_eq!(inbox.selection(), Some(1));
        assert_eq!(inbox.step(1), Step::AtEnd);
        assert_eq!(inbox.step(-1), Step::Moved(0));
        assert_eq!(inbox.step(-1), Step::AtStart);
    }

    #[test]
    fn walking_an_empty_list_reports_that_there_is_nothing_to_walk() {
        let mut inbox = Inbox::new(account(), FolderKind::Inbox);
        inbox.begin_fetch();
        inbox.first_page_loaded(Vec::new(), None);
        assert_eq!(inbox.step(1), Step::Empty);
    }

    #[test]
    fn select_all_covers_only_the_rows_that_are_on_screen() {
        let mut inbox = Inbox::new(account(), FolderKind::Inbox);
        inbox.begin_fetch();
        inbox.first_page_loaded(vec![row("m1", 10), row("m2", 20)], Some("p2".into()));
        inbox.page_appended(vec![row("m3", 30)], None);
        inbox.select_all_loaded();
        assert_eq!(inbox.bulk_keys().len(), 3);
        assert!(!inbox.selecting_everything());
    }

    #[test]
    fn selecting_the_whole_query_needs_the_full_id_list_from_the_provider() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        inbox.select_all_loaded();
        inbox.clear_bulk();
        inbox.select_everything_matching(&[
            MessageKey { account: account(), remote_id: "m1".into() },
            MessageKey { account: account(), remote_id: "m9".into() },
        ]);
        assert!(inbox.selecting_everything());
        assert_eq!(inbox.bulk_keys().len(), 2);
        assert!(inbox.is_bulk_selected(&MessageKey {
            account: account(),
            remote_id: "m9".into()
        }));
    }

    #[test]
    fn a_bulk_toggle_ignores_a_row_that_is_not_visible_and_another_accounts_row() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        let hidden_key = MessageKey { account: account(), remote_id: "missing".into() };
        assert!(!inbox.toggle_bulk(&hidden_key));
        let foreign = MessageKey { account: AccountId::new("other"), remote_id: "m1".into() };
        assert!(!inbox.toggle_bulk(&foreign));
        assert!(inbox.toggle_bulk(&MessageKey { account: account(), remote_id: "m1".into() }));
        assert!(!inbox.toggle_bulk(&MessageKey { account: account(), remote_id: "m1".into() }));
    }

    #[test]
    fn archiving_a_row_removes_it_from_the_inbox_immediately() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        let action = inbox.apply(
            ActionKind::Move { to: FolderKind::Archive },
            &[MessageKey { account: account(), remote_id: "m1".into() }],
        );
        assert!(inbox.is_empty());
        assert_eq!(inbox.status(), ListStatus::Empty(EmptyReason::PendingAction));
        assert_eq!(inbox.undo(action.id).map(|a| a.id), Some(action.id));
        assert_eq!(inbox.visible_count(), 1);
    }

    #[test]
    fn moving_a_row_into_the_folder_being_viewed_keeps_it_on_screen() {
        let mut inbox = Inbox::new(account(), FolderKind::Archive);
        inbox.begin_fetch();
        inbox.first_page_loaded(vec![row("m1", 10)], None);
        inbox.apply(
            ActionKind::Move { to: FolderKind::Inbox },
            &[MessageKey { account: account(), remote_id: "m1".into() }],
        );
        assert_eq!(inbox.visible_count(), 1);
        assert_eq!(inbox.visible()[0].folder, FolderKind::Inbox);
    }

    #[test]
    fn settling_an_action_keeps_the_change_and_takes_the_undo_away() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        let action = inbox.apply(
            ActionKind::Star { starred: true },
            &[MessageKey { account: account(), remote_id: "m1".into() }],
        );
        assert!(inbox.visible()[0].starred);
        assert!(inbox.settle(action.id).is_some());
        assert!(inbox.undo(action.id).is_none());
        assert!(inbox.visible()[0].starred);
    }

    #[test]
    fn a_failed_action_restores_the_star_and_the_read_flag_together() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        let key = MessageKey { account: account(), remote_id: "m1".into() };
        let read = inbox.apply(ActionKind::Read { unread: false }, &[key.clone()]);
        let starred = inbox.apply(ActionKind::Star { starred: true }, &[key.clone()]);
        assert!(!inbox.visible()[0].unread && inbox.visible()[0].starred);
        inbox.undo(starred.id);
        assert!(!inbox.visible()[0].starred);
        assert!(!inbox.visible()[0].unread);
        inbox.undo(read.id);
        assert!(inbox.visible()[0].unread);
    }

    #[test]
    fn a_label_action_adds_and_removes_chips_without_losing_either() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        let key = MessageKey { account: account(), remote_id: "m1".into() };
        let action = inbox.apply(
            ActionKind::Labels { add: vec!["work".into()], remove: vec!["later".into()] },
            &[key.clone()],
        );
        let overlay = inbox.labels_on(&key).cloned().unwrap();
        assert_eq!(overlay.added, vec!["work".to_string()]);
        assert_eq!(overlay.removed, vec!["later".to_string()]);
        inbox.undo(action.id);
        let after = inbox.labels_on(&key).cloned().unwrap();
        assert!(after.added.is_empty() && after.removed.is_empty());
    }

    #[test]
    fn a_row_the_provider_deleted_leaves_the_list_and_the_selection() {
        let mut inbox = inbox_with(&[("m1", 10), ("m2", 20)]);
        inbox.select(0);
        let removed = inbox.remove(&MessageKey { account: account(), remote_id: "m1".into() });
        assert!(removed);
        assert_eq!(inbox.selection(), None);
        assert_eq!(inbox.visible_count(), 1);
    }

    #[test]
    fn opening_a_different_folder_loses_the_rows_and_the_selection_at_once() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        inbox.select(0);
        inbox.toggle_bulk(&MessageKey { account: account(), remote_id: "m1".into() });
        inbox.set_folder(FolderKind::Trash);
        assert_eq!(inbox.folder(), FolderKind::Trash);
        assert_eq!(inbox.status(), ListStatus::Idle);
        assert_eq!(inbox.selection(), None);
        assert!(inbox.bulk_keys().is_empty());
    }

    #[test]
    fn typed_search_text_is_not_a_query_until_it_is_committed() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        inbox.set_search_text("from:github.com is:unread");
        assert!(!inbox.has_search());
        let query = inbox.commit_search().unwrap().unwrap();
        assert_eq!(query.terms.len(), 2);
        assert!(inbox.has_search());
    }

    #[test]
    fn a_bad_operator_is_refused_and_the_previous_query_still_filters() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        inbox.set_search_text("subject:invoice");
        inbox.commit_search().unwrap();
        inbox.set_search_text("after:01-02-2026");
        assert!(inbox.commit_search().is_err());
        assert!(inbox.search_invalid());
        assert_eq!(inbox.query().unwrap().terms.len(), 1);
    }

    #[test]
    fn emptying_the_search_box_removes_the_query_and_the_invalid_flag() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        inbox.set_search_text("after:nope");
        assert!(inbox.commit_search().is_err());
        inbox.set_search_text("   ");
        assert_eq!(inbox.commit_search().unwrap(), None);
        assert!(!inbox.search_invalid());
        assert!(!inbox.has_search());
    }

    #[test]
    fn a_search_that_matched_nothing_says_so_rather_than_calling_the_folder_empty() {
        let mut inbox = inbox_with(&[("m1", 10)]);
        inbox.set_search_text("zzzz");
        inbox.commit_search().unwrap();
        inbox.first_page_loaded(Vec::new(), None);
        assert_eq!(inbox.status(), ListStatus::Empty(EmptyReason::NoMatches));
    }

    #[test]
    fn the_unread_count_follows_the_flags_that_are_actually_shown() {
        let mut inbox = Inbox::new(account(), FolderKind::Inbox);
        inbox.begin_fetch();
        inbox.first_page_loaded(vec![row("m1", 10, true), row("m2", 20, false)], None);
        assert_eq!(inbox.unread_count(), 1);
        inbox.set_unread_in_place(&MessageKey { account: account(), remote_id: "m1".into() }, false);
        assert_eq!(inbox.unread_count(), 0);
    }

    #[test]
    fn an_account_isolates_its_inbox_from_another_accounts_row() {
        let mut inbox = Inbox::new(account(), FolderKind::Inbox);
        inbox.begin_fetch();
        inbox.first_page_loaded(vec![row("m1", 10)], None);
        let foreign = MessageKey { account: AccountId::new("other"), remote_id: "m1".into() };
        let action = inbox.apply(ActionKind::Star { starred: true }, &[foreign]);
        assert!(action.previous.is_empty());
        assert!(!inbox.visible()[0].starred);
    }

    #[test]
    fn the_all_inboxes_view_is_newest_first_and_keeps_two_accounts_apart() {
        let mut first = Inbox::new(AccountId::new("a"), FolderKind::Inbox);
        first.begin_fetch();
        first.first_page_loaded(vec![row("x", 100, true)], None);
        let mut second = Inbox::new(AccountId::new("b"), FolderKind::Inbox);
        second.begin_fetch();
        let mut newer = row("x", 900, true);
        newer.key.account = AccountId::new("b");
        second.first_page_loaded(vec![newer], None);

        let merged = merge_inboxes(&[&first, &second]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].key.account.as_str(), "b");
        assert_eq!(merged[1].key.account.as_str(), "a");
    }

    #[test]
    fn mail_without_a_subject_and_without_a_name_still_reads_as_a_row() {
        let mut quiet = row("m1", 10, true);
        quiet.subject = String::new();
        quiet.from_name = "  ".into();
        quiet.from_email = String::new();
        assert_eq!(display_subject(&quiet.subject), "(no subject)");
        assert_eq!(display_sender(&quiet), "Unknown sender");
        assert_eq!(display_subject("Re: hi"), "Re: hi");
    }
}
