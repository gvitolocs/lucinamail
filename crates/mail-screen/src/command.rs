//! Commands going in, effects coming out, and the reasons a command can be refused.
//!
//! Nothing here touches a network or a database. A command either changes screen state and
//! returns the work the app has to carry out, or it is refused and the screen stays as it was.
//! One [`Command`] therefore maps to at most one provider call per message, which is what makes
//! "sending calls the provider once" something a test can count.

use mail_core::{
    AccountId, Draft, FolderKind, MessageChanges, MessageKey, OutgoingMessage, SearchQuery,
    SearchParseError, ThreadKey,
};

use crate::address::Address;

/// How the app says the account is reachable right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
    /// Requests may be made.
    Online,
    /// Requests are held: the app is re-establishing what it had.
    Reconnecting,
    /// Nothing can be read or sent until the connection returns.
    Offline,
}

impl ConnectionState {
    pub fn is_online(&self) -> bool {
        *self == ConnectionState::Online
    }

    /// Reading mail on screen is allowed while reconnecting, because what is shown is already
    /// here; anything that asks the provider for new data is not.
    pub fn allows_reads(&self) -> bool {
        *self != ConnectionState::Offline
    }

    /// Mail only leaves the device on a connection the app calls usable.
    pub fn allows_send(&self) -> bool {
        *self == ConnectionState::Online
    }

    /// The words a disabled control shows.
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            ConnectionState::Online => None,
            ConnectionState::Reconnecting => Some("reconnecting"),
            ConnectionState::Offline => Some("offline"),
        }
    }
}

/// Work the app has to carry out, in the order the screen asks for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Read one page of a folder. A cursor continues where the last page stopped.
    FetchPage {
        account: AccountId,
        folder: FolderKind,
        query: Option<SearchQuery>,
        cursor: Option<String>,
    },
    /// Read the body of one message. Only asked when the user opens it.
    LoadMessage(MessageKey),
    /// Write flags and labels back for one message.
    Modify { key: MessageKey, changes: MessageChanges },
    /// Write the same changes to a whole selection.
    ModifyMany { keys: Vec<MessageKey>, changes: MessageChanges },
    /// Move mail to another folder.
    Move { keys: Vec<MessageKey>, from: FolderKind, to: FolderKind },
    /// Add and remove labels over a selection.
    SetLabels { keys: Vec<MessageKey>, add: Vec<String>, remove: Vec<String> },
    /// Throw a message away for good.
    DeleteMessage(MessageKey),
    /// Keep a draft.
    SaveDraft(Draft),
    /// Hand an outgoing message to the provider. One command, one delivery attempt.
    Send(OutgoingMessage),
    /// Throw a stored draft away.
    DeleteDraft {
        account: AccountId,
        local_id: String,
        remote_id: Option<String>,
    },
    /// Read one attachment so it can be opened or saved.
    DownloadAttachment { key: MessageKey, attachment_id: String },
    /// Show a compose tab: the id the app draws it under.
    Compose(crate::compose::TabId),
}

/// Why a command was refused. Every case is something the screen can say out loud.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejection {
    /// The account cannot be reached, so nothing was asked of it.
    Offline,
    /// No message is open.
    NothingSelected,
    /// Nothing was ticked.
    EmptySelection,
    /// The folder is still filling, so a second request would race it.
    ListBusy,
    /// The end of the folder is in sight; there is nothing further to fetch.
    NoMorePages,
    /// The screen was never asked for this, so there is nothing to say about it.
    NotAskedYet,
    /// This folder does not offer that destination.
    MoveUnavailable,
    /// A search operator was malformed; the filter in force is unchanged.
    SearchRejected(SearchParseError),
    /// No compose tab answers to that id.
    UnknownTab,
    /// That message is not on this screen.
    UnknownMessage,
    /// Mail from another account never opens here.
    AccountMismatch,
    /// The tab is waiting on a send that has not been answered.
    SendInFlight,
    /// That draft went out already.
    AlreadySent,
    /// The tab holds nothing the provider has not been given.
    NothingToSave,
    /// A draft needs somebody to send it to before it is worth storing.
    DraftTooEmpty,
    /// Sending needs a recipient.
    NoRecipients,
    /// Sending needs a word or a file.
    EmptyMessage,
    /// Nothing on this tab is waiting to be tried again.
    NothingToRetry,
    /// That address is already on the letter.
    DuplicateRecipient,
    /// That is not an address.
    InvalidRecipient,
    /// The user can only send as an address they own.
    NotAnAlias,
    /// There is no undo left for that action.
    NothingToUndo,
    /// The newest message of a thread stays open; anything else may be folded away.
    NewestStaysOpen,
    /// An inline picture is part of the text, not a file to open.
    AlreadyInText,
    /// That file is not on the letter.
    UnknownAttachment,
}

/// Everything the screen can be told to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Ask for the folder the screen is showing, from its first page.
    RefreshList,
    /// Ask for the page after the ones already shown.
    LoadMore,
    /// Show a different folder.
    OpenFolder(FolderKind),
    /// Open a row: this is what asks for its body.
    SelectMessage(MessageKey),
    /// Close what is open.
    CloseReader,
    /// Walk to the next or the previous row in the list.
    Step(isize),
    /// Search. An empty box clears the filter instead.
    Search { text: String, run: bool },
    ClearSearch,
    /// Tick or untick one row.
    ToggleBulk(MessageKey),
    /// Tick every row on screen.
    SelectAllLoaded,
    /// Tick everything the search matched, including what is not loaded.
    SelectEverythingMatching(Vec<MessageKey>),
    ClearBulk,
    /// Archive, or move to any folder the view offers.
    MoveTo(FolderKind),
    MarkRead,
    MarkUnread,
    /// Put back every flag an action changed.
    Undo(u64),
    /// The provider answered an action, so it stops being undoable.
    Settle(u64),
    /// The list has a new first page.
    ListLoaded { items: Vec<mail_core::MessageSummary>, cursor: Option<String> },
    /// The list has a further page.
    PageLoaded { items: Vec<mail_core::MessageSummary>, cursor: Option<String> },
    /// A read failed.
    ListFailed(String),
    /// A body arrived.
    BodyLoaded(mail_core::Message),
    /// A body could not be read.
    BodyFailed { key: MessageKey, reason: String },
    /// A send was answered.
    SendReported { tab: crate::compose::TabId, report: crate::compose::SendReport },
    /// A draft save was answered.
    DraftSaved { tab: crate::compose::TabId, remote_id: Option<String> },
    DraftSaveFailed { tab: crate::compose::TabId, reason: String },
    /// The user asked for a reply, a reply-all or a forward of a message the app describes.
    Reply { mode: crate::reply::ReplyMode, origin: crate::compose::Origin },
    /// Open a draft that is already stored.
    ResumeDraft(Draft),
    NewMessage,
    CloseCompose(crate::compose::TabId),
    /// The one command that sends anything.
    Send { tab: crate::compose::TabId, message_id: String },
    /// Send an unanswered attempt again, under the Message-ID it already has.
    RetrySend(crate::compose::TabId),
    /// Ask for an attachment.
    Download { key: MessageKey, attachment_id: String },
    /// Whether opening a message marks it read.
    SetAutoRead(bool),
    /// What the app says about the link, which decides what may be asked for at all.
    SetConnection(ConnectionState),
    /// Star or unstar what is ticked, or what is open.
    SetStarred(bool),
    /// Put labels on or take them off the same set.
    Label { add: Vec<String>, remove: Vec<String> },
    /// Throw the open message, or the ticked ones, away for good.
    Delete,
    /// The messages the reader draws above the one open, drafts included.
    SetThread { thread: ThreadKey, entries: Vec<crate::reply::ThreadEntry> },
    /// Open an older message of the thread without leaving this one.
    Expand(String),
    /// Fold an older message away again.
    Collapse(String),
    /// Show the remote pictures in the message open, for this look only.
    AllowImages,
    /// Stop asking for the sender's pictures again, on top of this look.
    TrustSender,
    /// Type a recipient, a subject or the text of a tab.
    AddRecipient { tab: crate::compose::TabId, kind: crate::compose::RecipientKind, address: Address },
    /// Take one recipient off the letter again.
    RemoveRecipient {
        tab: crate::compose::TabId,
        kind: crate::compose::RecipientKind,
        email: String,
    },
    /// Type or paste a whole list of recipients; what was not an address is left out.
    PasteRecipients { tab: crate::compose::TabId, kind: crate::compose::RecipientKind, text: String },
    /// Show or hide the Cc line. Hiding it clears what stood on it.
    ShowCc { tab: crate::compose::TabId, visible: bool },
    /// Show or hide the Bcc line. Hiding it clears what stood on it.
    ShowBcc { tab: crate::compose::TabId, visible: bool },
    /// Send as one of the addresses the account owns.
    SetFromAlias { tab: crate::compose::TabId, alias: String },
    /// Drop a stored form letter into a tab, overwriting nothing the user already wrote.
    UseTemplate { tab: crate::compose::TabId, template: crate::compose::Template },
    /// Put a file on the letter, or take it off again.
    Attach { tab: crate::compose::TabId, meta: mail_core::AttachmentMeta },
    Detach { tab: crate::compose::TabId, attachment_id: String },
    SetSubjectText { tab: crate::compose::TabId, subject: String },
    SetBodyText { tab: crate::compose::TabId, body: String },
    /// Keep a tab now, rather than when it is next replaced.
    SaveDraftNow(crate::compose::TabId),
    /// Put a tab in front, without touching the others.
    ActivateCompose(crate::compose::TabId),
    /// Throw a draft away on purpose, deleting the stored copy.
    DiscardDraft(crate::compose::TabId),
}
