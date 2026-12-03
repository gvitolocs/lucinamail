//! Optimistic thread actions.
//!
//! A row changes the moment the user asks for it, one effect per message leaves the screen,
//! and the app reports back whether the provider accepted it. A report of failure puts the row
//! back exactly as it was; `Undo` puts it back on purpose and emits the inverse effect.
//!
//! Zero waited for the action toast to auto-close before calling the provider, so a mutation
//! was hostage to a five second timer. This port sends the effect immediately instead: the
//! screen cannot know when a toast closes, and an unreported mutation is a lost mutation.

use std::collections::{BTreeMap, BTreeSet};

use mail_core::{FolderKind, MessageKey};

/// The state a row carried before an action touched it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowFlags {
    pub unread: bool,
    pub starred: bool,
    pub folder: FolderKind,
}

/// What the user asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionKind {
    Move { to: FolderKind },
    Read { unread: bool },
    Star { starred: bool },
    Labels { add: Vec<String>, remove: Vec<String> },
}

/// One in-flight action over one or more messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAction {
    pub id: u64,
    pub kind: ActionKind,
    /// Prior per-row state, so a failure or an undo can restore it without guessing.
    pub previous: Vec<(MessageKey, RowFlags)>,
    /// Rows the action hid from the folder being viewed.
    pub hid: Vec<MessageKey>,
    /// Label chips the action added or removed on top of the server's labels.
    pub labels: Vec<(MessageKey, Vec<String>, Vec<String>)>,
}

/// Bookkeeping for actions that have been applied locally and not yet settled.
#[derive(Debug, Clone, Default)]
pub struct PendingActions {
    next_id: u64,
    records: BTreeMap<u64, PendingAction>,
}

impl PendingActions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, action: PendingAction) {
        if action.id >= self.next_id {
            self.next_id = action.id + 1;
        }
        self.records.insert(action.id, action);
    }

    pub fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn get(&self, id: u64) -> Option<&PendingAction> {
        self.records.get(&id)
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn ids(&self) -> Vec<u64> {
        self.records.keys().copied().collect()
    }

    /// Drops the record once the provider accepted it: the local change stands and the row is
    /// no longer waiting on anything.
    pub fn settle(&mut self, id: u64) -> Option<PendingAction> {
        self.records.remove(&id)
    }

    pub fn take(&mut self, id: u64) -> Option<PendingAction> {
        self.records.remove(&id)
    }

    /// Every open action touching one of these messages, newest first by id.
    pub fn open_for(&self, keys: &[MessageKey]) -> Vec<u64> {
        let wanted: BTreeSet<String> = keys.iter().map(key_of).collect();
        self.records
            .iter()
            .filter(|(_, action)| {
                action.previous.iter().any(|(key, _)| wanted.contains(&key_of(key)))
            })
            .map(|(id, _)| *id)
            .collect()
    }
}

fn key_of(key: &MessageKey) -> String {
    format!("{}:{}", key.account.as_str(), key.remote_id)
}

/// Whether the folder view offers this move. Ported from Zero's table: from the inbox you can
/// report spam, archive or trash; from archive you can return to the inbox or trash; from spam
/// you can return to the inbox or trash. Nothing else is offered.
pub fn is_move_available(from: FolderKind, to: FolderKind) -> bool {
    use FolderKind as F;
    match (from, to) {
        (F::Inbox, F::Spam) | (F::Inbox, F::Archive) | (F::Inbox, F::Trash) => true,
        (F::Archive, F::Inbox) | (F::Archive, F::Trash) => true,
        (F::Spam, F::Inbox) | (F::Spam, F::Trash) => true,
        (F::Trash, F::Inbox) | (F::Trash, F::Spam) => true,
        _ => false,
    }
}

/// Where a message can be sent from here. Snooze is offered from any folder that has a row to
/// hide, so it is added by the caller rather than the table.
pub fn available_moves(from: FolderKind) -> Vec<FolderKind> {
    [
        FolderKind::Inbox,
        FolderKind::Archive,
        FolderKind::Spam,
        FolderKind::Trash,
    ]
    .into_iter()
    .filter(|to| is_move_available(from, *to))
    .collect()
}

/// A move leaves the folder being viewed unless the destination is that folder.
pub fn move_hides_row(viewed: FolderKind, to: FolderKind) -> bool {
    viewed != to
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_core::AccountId;

    fn key(id: &str) -> MessageKey {
        MessageKey { account: AccountId::new("acct"), remote_id: id.to_string() }
    }

    #[test]
    fn the_inbox_offers_archive_spam_and_trash_and_nothing_else() {
        assert_eq!(
            available_moves(FolderKind::Inbox),
            vec![FolderKind::Archive, FolderKind::Spam, FolderKind::Trash]
        );
        assert!(!is_move_available(FolderKind::Inbox, FolderKind::Inbox));
        assert!(!is_move_available(FolderKind::Inbox, FolderKind::Snoozed));
    }

    #[test]
    fn a_sent_or_draft_row_offers_no_move_because_there_is_nothing_to_untag() {
        assert!(!is_move_available(FolderKind::Sent, FolderKind::Archive));
        assert!(!is_move_available(FolderKind::Drafts, FolderKind::Trash));
        assert!(available_moves(FolderKind::Sent).is_empty());
    }

    #[test]
    fn archive_and_spam_views_can_return_a_row_to_the_inbox() {
        assert!(is_move_available(FolderKind::Archive, FolderKind::Inbox));
        assert!(is_move_available(FolderKind::Spam, FolderKind::Inbox));
        assert!(!is_move_available(FolderKind::Spam, FolderKind::Archive));
    }

    #[test]
    fn moving_a_row_to_the_viewed_folder_keeps_it_visible() {
        assert!(!move_hides_row(FolderKind::Inbox, FolderKind::Inbox));
        assert!(move_hides_row(FolderKind::Inbox, FolderKind::Archive));
        assert!(move_hides_row(FolderKind::Inbox, FolderKind::Trash));
    }

    #[test]
    fn settling_an_action_forgets_it_and_handing_it_back_ends_it_once() {
        let mut pending = PendingActions::new();
        let action = PendingAction {
            id: pending.next_id(),
            kind: ActionKind::Star { starred: true },
            previous: vec![(key("m1"), RowFlags { unread: false, starred: false, folder: FolderKind::Inbox })],
            hid: Vec::new(),
            labels: Vec::new(),
        };
        let id = action.id;
        pending.record(action);
        assert_eq!(pending.open_for(&[key("m1")]), vec![id]);
        assert_eq!(pending.open_for(&[key("other")]), Vec::<u64>::new());
        assert!(pending.settle(id).is_some());
        assert!(pending.settle(id).is_none());
        assert!(pending.is_empty());
    }

    #[test]
    fn an_action_on_another_account_is_not_confused_with_this_one() {
        let mut pending = PendingActions::new();
        let mine = key("same-id");
        let theirs = MessageKey { account: AccountId::new("other"), remote_id: "same-id".into() };
        pending.record(PendingAction {
            id: 0,
            kind: ActionKind::Read { unread: false },
            previous: vec![(theirs, RowFlags { unread: true, starred: false, folder: FolderKind::Inbox })],
            hid: Vec::new(),
            labels: Vec::new(),
        });
        assert!(pending.open_for(&[mine]).is_empty());
    }
}
