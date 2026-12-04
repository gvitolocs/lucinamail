//! The one trait this crate needs from the rest of LucinaMail.
//!
//! `mail-mcp` owns no database and speaks to no provider. It reads and writes
//! through [`MailSource`], which the host implements over `mail-storage` and
//! `mail-sync`. Keeping the surface here means a tool test needs a fixture, not
//! a network, and it means the account id travels with every call, as C00
//! demands.
//!
//! The trait is synchronous on purpose: this crate has no async runtime
//! dependency, so a host that owns one calls through `spawn_blocking`.

use crate::data::UntrustedBody;
use mail_core::{
    AccountId, Draft, FolderKind, MailResult, Message, OutgoingMessage, SendReceipt, ThreadKey,
};

/// A connected mail account, as a tool may describe it.
///
/// No token, no scope, no path. A refresh token lives in the OS keyring and
/// never crosses this boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    /// The account this row belongs to.
    pub account: AccountId,
    /// The address mail is sent from.
    pub email: String,
    /// The name the user sees in the sidebar.
    pub display_name: String,
    /// Which provider implementation answers for it, for example `gmail`.
    pub provider: String,
    /// Unread count in the inbox.
    pub unread: u32,
    /// Extra addresses the user may send from.
    pub aliases: Vec<String>,
}

impl Connection {
    /// Every address this connection speaks for, lowercased.
    pub fn own_addresses(&self) -> Vec<String> {
        std::iter::once(self.email.as_str())
            .chain(self.aliases.iter().map(|a| a.as_str()))
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty())
            .collect()
    }
}

/// Who a message was addressed to. Stored columns, so this is metadata rather
/// than body text — but it still arrives from another machine, so nothing here
/// is a command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Envelope {
    /// The sender address.
    pub from: String,
    /// The To line.
    pub to: Vec<String>,
    /// The Cc line.
    pub cc: Vec<String>,
    /// The Bcc line as stored locally. Never inherited by a reply.
    pub bcc: Vec<String>,
    /// The Reply-To line, empty when the message had none.
    pub reply_to: Vec<String>,
}

/// A message plus the addresses it was carried with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadMessage {
    /// The stored message, body included.
    pub message: Message,
    /// Its addresses.
    pub envelope: Envelope,
}

/// One thread as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadRow {
    /// The thread key, account included.
    pub key: ThreadKey,
    /// The subject of the newest message.
    pub subject: String,
    /// Messages oldest first.
    pub messages: Vec<ThreadMessage>,
}

impl ThreadRow {
    /// The newest message, or `None` for an empty thread row.
    pub fn latest(&self) -> Option<&ThreadMessage> {
        self.messages.last()
    }
}

/// A line in a thread listing. The snippet is body-derived, so it is data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadListing {
    /// The thread key, account included.
    pub key: ThreadKey,
    /// Subject column.
    pub subject: String,
    /// Display name of the newest sender.
    pub latest_from_name: String,
    /// Address of the newest sender.
    pub latest_from_email: String,
    /// When the newest message arrived, unix seconds.
    pub latest_unix: i64,
    /// How many messages the thread holds.
    pub message_count: u32,
    /// Whether the thread has unread mail in it.
    pub unread: bool,
    /// Whether the thread is starred.
    pub starred: bool,
    /// Whether any message has an attachment.
    pub has_attachment: bool,
    /// Quoted text from the newest message.
    pub snippet: UntrustedBody,
}

/// What the caller asked to see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadQuery {
    /// The account to read.
    pub account: AccountId,
    /// A folder to restrict to. `None` means every folder.
    pub folder: Option<FolderKind>,
    /// A search string. This crate does not reinterpret it; a local query goes
    /// through `mail_core::parse_search` in the search crate.
    pub query: Option<String>,
    /// How many rows to return at most.
    pub max_results: usize,
    /// An opaque token from the previous page.
    pub page_token: Option<String>,
    /// Restrict to these label ids.
    pub label_ids: Vec<String>,
}

/// One page of listings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadPage {
    /// The rows.
    pub threads: Vec<ThreadListing>,
    /// The token for the next page, absent when the list ended.
    pub next_page_token: Option<String>,
}

/// A label in one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelInfo {
    /// The account that owns the label.
    pub account: AccountId,
    /// The provider id, for example `INBOX` or `Label_7`.
    pub id: String,
    /// The name the user gave it.
    pub name: String,
    /// Which system folder it maps onto, or [`FolderKind::Label`].
    pub kind: FolderKind,
    /// Messages carrying it.
    pub messages: u32,
    /// Unread messages carrying it.
    pub unread: u32,
    /// Colors, only if the user set both.
    pub colors: Option<LabelColor>,
}

impl LabelInfo {
    /// A label the provider owns cannot be created or renamed by a tool.
    pub fn is_system(&self) -> bool {
        self.kind != FolderKind::Label
    }
}

/// A label color pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LabelColor {
    /// `#rrggbb`.
    pub background: String,
    /// `#rrggbb`.
    pub text: String,
}

/// What a label write did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModifyReport {
    /// Thread ids the source accepted.
    pub updated: Vec<String>,
    /// Thread ids the source refused, each with a reason.
    pub failed: Vec<(String, String)>,
}

impl ModifyReport {
    /// How many threads changed.
    pub fn updated_count(&self) -> usize {
        self.updated.len()
    }
}

/// Everything a tool may ask of the host.
///
/// Every method takes an [`AccountId`] or a key that contains one, so no call
/// can silently land in the wrong mailbox.
pub trait MailSource: Send + Sync {
    /// All connected accounts of this one local identity.
    fn connections(&self) -> MailResult<Vec<Connection>>;

    /// The account the host is working on, if any.
    fn active_connection(&self) -> MailResult<Option<Connection>>;

    /// One page of threads, newest first.
    fn list_threads(&self, query: &ThreadQuery) -> MailResult<ThreadPage>;

    /// One thread with its messages, oldest first.
    fn thread(&self, key: &ThreadKey) -> MailResult<ThreadRow>;

    /// A summary already stored for the thread. `None` when nothing is stored;
    /// the tool must not generate one.
    fn stored_summary(&self, key: &ThreadKey) -> MailResult<Option<String>>;

    /// The labels of one account.
    fn labels(&self, account: &AccountId) -> MailResult<Vec<LabelInfo>>;

    /// One label of one account.
    fn label(&self, account: &AccountId, id: &str) -> MailResult<LabelInfo>;

    /// Wall clock in unix seconds. Tests drive it.
    fn now(&self) -> i64;

    /// Store a draft. Returns it with its local id filled in.
    fn save_draft(&self, draft: Draft) -> MailResult<Draft>;

    /// Read a stored draft back, which is how a save gets verified.
    fn draft(&self, account: &AccountId, local_id: &str) -> MailResult<Option<Draft>>;

    /// Hand a message to the outbox. The outbox owns retries, not this crate.
    fn send(&self, message: OutgoingMessage) -> MailResult<SendReceipt>;

    /// Add and remove labels on whole threads.
    fn modify_threads(
        &self,
        keys: &[ThreadKey],
        add: &[String],
        remove: &[String],
    ) -> MailResult<ModifyReport>;

    /// Create a user label in one account.
    fn create_label(
        &self,
        account: &AccountId,
        name: &str,
        colors: Option<LabelColor>,
    ) -> MailResult<LabelInfo>;
}

/// The unread label, spelled the way the provider spells it.
pub const UNREAD_LABEL: &str = "UNREAD";
/// The inbox label.
pub const INBOX_LABEL: &str = "INBOX";
/// The trash label.
pub const TRASH_LABEL: &str = "TRASH";
/// The spam label.
pub const SPAM_LABEL: &str = "SPAM";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_lists_every_address_it_speaks_for_in_lower_case() {
        let connection = Connection {
            account: AccountId::new("personal"),
            email: " Ada@Example.COM ".into(),
            display_name: "Ada".into(),
            provider: "gmail".into(),
            unread: 0,
            aliases: vec!["list+ada@example.com".into(), " ".into()],
        };
        assert_eq!(
            connection.own_addresses(),
            vec!["ada@example.com", "list+ada@example.com"]
        );
    }

    #[test]
    fn only_user_labels_are_a_label_kind() {
        let system = LabelInfo {
            account: AccountId::new("personal"),
            id: INBOX_LABEL.into(),
            name: "Inbox".into(),
            kind: FolderKind::Inbox,
            messages: 4,
            unread: 1,
            colors: None,
        };
        let user = LabelInfo {
            kind: FolderKind::Label,
            id: "Label_7".into(),
            name: "receipts".into(),
            ..system.clone()
        };
        assert!(system.is_system() && !user.is_system());
    }

    #[test]
    fn the_latest_message_of_a_thread_is_the_last_one() {
        let mut row = ThreadRow {
            key: ThreadKey {
                account: AccountId::new("personal"),
                remote_id: "t1".into(),
            },
            subject: "hi".into(),
            messages: vec![],
        };
        assert_eq!(row.latest(), None);
        row.messages.push(ThreadMessage {
            message: crate::fixture::sample_message("m1"),
            envelope: Envelope::default(),
        });
        row.messages.push(ThreadMessage {
            message: crate::fixture::sample_message("m2"),
            envelope: Envelope::default(),
        });
        assert_eq!(row.latest().unwrap().message.summary.key.remote_id, "m2");
    }
}
