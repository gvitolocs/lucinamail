//! Compose: what the user types, what is worth saving, and the one command that sends.
//!
//! A tab holds the draft as plain data. Nothing reaches the network without a command the user
//! gave: opening a reply, typing, or applying a template never sends. Sending emits exactly one
//! [`crate::Effect::Send`] per attempt and the tab then waits, so a second press cannot start a
//! second delivery.

use mail_core::{AccountId, AttachmentMeta, Draft, OutgoingMessage, SendState, ThreadKey};

use crate::address::{normalize, partition_addresses, Address, NameDirectory};
use crate::command::{Effect, Rejection};
use crate::reply::{
    is_likely_no_reply, mode_for_draft, pick_from_alias, quoted_forward, quoted_reply,
    reply_recipients, subject_for, Parties, ReplyMode, ReplyTargets,
};

/// A draft held on a compose tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TabId(pub u32);

/// Which header a recipient belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecipientKind {
    To,
    Cc,
    Bcc,
}

/// Words that usually mean the writer meant to add a file.
const ATTACHMENT_WORDS: [&str; 5] =
    ["attachment", "attached", "attaching", "see the file", "see the files"];

/// A stored form letter the user can drop into a tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    pub name: String,
    pub subject: String,
    pub body: String,
    pub to: Vec<String>,
}

/// The message a reply, a reply-all or a forward is built from. The summary does not carry
/// recipients, so the app hands these over with it.
#[derive(Debug, Clone, Default)]
pub struct Origin {
    pub thread: Option<ThreadKey>,
    pub entry_id: String,
    pub rfc_message_id: Option<String>,
    pub references: Vec<String>,
    pub subject: String,
    pub sent_on: String,
    pub parties: Parties,
    pub plain: String,
    pub attachments: Vec<AttachmentMeta>,
}

impl Origin {
    /// Whether the party a reply would go to looks like an unattended mailbox. The screen shows
    /// this as a hint; it never stops the user from writing anyway.
    pub fn sender_is_unattended(&self) -> bool {
        let addresses: Vec<&Address> = if self.parties.reply_to.is_empty() {
            self.parties.sender.iter().collect()
        } else {
            self.parties.reply_to.iter().collect()
        };
        match addresses.first() {
            Some(address) => is_likely_no_reply(&address.email),
            None => false,
        }
    }

    /// Who a reply would reach, so the screen can show it before the tab is built.
    pub fn targets(&self, mode: ReplyMode, own: &[String]) -> Parties {
        let ReplyTargets { to, cc } = reply_recipients(&self.parties, mode, own);
        Parties {
            sender: self.parties.sender.clone(),
            to,
            cc,
            bcc: Vec::new(),
            reply_to: Vec::new(),
        }
    }
}

/// What the app reports back for a send it carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendReport {
    /// The provider took the message.
    Accepted { remote_id: Option<String> },
    /// It refused before anything could be delivered, with the reason to show.
    Rejected(String),
    /// The request may have arrived. Nothing may be assumed about the message.
    Uncertain(String),
}

/// Whether a reported send left the tab behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendOutcome {
    /// The draft went out; the tab is finished.
    Sent,
    /// The draft is still here, to be fixed or tried again.
    Kept,
}

/// One open draft.
#[derive(Debug, Clone)]
pub struct Tab {
    pub id: TabId,
    pub local_id: String,
    pub remote_id: Option<String>,
    pub mode: Option<ReplyMode>,
    pub from_alias: String,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub body: String,
    pub quoted: Option<String>,
    pub attachments: Vec<AttachmentMeta>,
    pub show_cc: bool,
    pub show_bcc: bool,
    pub thread: Option<ThreadKey>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub answer: Option<String>,
    pub state: SendState,
    pub error: Option<String>,
    pub dirty: bool,
    pub saving: bool,
    pub message_id: Option<String>,
}

impl Tab {
    pub fn recipients_count(&self) -> usize {
        self.to.len() + self.cc.len() + self.bcc.len()
    }

    /// True when the tab holds something worth keeping: text, a subject or a recipient.
    pub fn has_content(&self) -> bool {
        !self.body.trim().is_empty() || !self.subject.trim().is_empty() || !self.to.is_empty()
    }

    /// Warns when the text mentions a file and none is attached. A warning, never a block.
    pub fn mentions_a_file_without_one(&self) -> bool {
        if !self.attachments.is_empty() {
            return false;
        }
        let lower = self.body.to_ascii_lowercase();
        ATTACHMENT_WORDS.iter().any(|word| lower.contains(word))
    }

    /// The text that will be sent: what was typed, then the quoted original underneath.
    pub fn outgoing_text(&self) -> String {
        match &self.quoted {
            Some(quoted) if !self.body.trim().is_empty() => format!("{}\n\n{}", self.body, quoted),
            Some(quoted) => quoted.clone(),
            None => self.body.clone(),
        }
    }

    /// The draft as the contract stores it: only what the user wrote. The quoted original is
    /// added when the message goes out, so a resumed draft is never quoted twice.
    pub fn draft(&self, account: &AccountId) -> Draft {
        self.draft_with(account, self.body.clone())
    }

    /// The draft as it will be sent: the text, then the quoted original under it.
    pub fn sent_draft(&self, account: &AccountId) -> Draft {
        self.draft_with(account, self.outgoing_text())
    }

    fn draft_with(&self, account: &AccountId, plain: String) -> Draft {
        let entries = |list: &[Address]| list.iter().map(Address::display).collect::<Vec<String>>();
        Draft {
            account: account.clone(),
            local_id: self.local_id.clone(),
            remote_id: self.remote_id.clone(),
            to: entries(&self.to),
            cc: entries(&self.cc),
            bcc: entries(&self.bcc),
            subject: self.subject.clone(),
            plain,
            in_reply_to: self.in_reply_to.clone(),
            references: self.references.clone(),
            thread: self.thread.clone(),
        }
    }

    fn holds(&self, kind: RecipientKind) -> &Vec<Address> {
        match kind {
            RecipientKind::To => &self.to,
            RecipientKind::Cc => &self.cc,
            RecipientKind::Bcc => &self.bcc,
        }
    }

    fn holds_mut(&mut self, kind: RecipientKind) -> &mut Vec<Address> {
        match kind {
            RecipientKind::To => &mut self.to,
            RecipientKind::Cc => &mut self.cc,
            RecipientKind::Bcc => &mut self.bcc,
        }
    }

    fn is_listed_anywhere(&self, email: &str) -> bool {
        self.to.iter().chain(self.cc.iter()).chain(self.bcc.iter()).any(|held| held.matches(email))
    }
}

/// Everything compose holds: the tabs, which one is up, and the addresses the user owns.
#[derive(Debug, Clone)]
pub struct Composer {
    account: AccountId,
    tabs: Vec<Tab>,
    active: Option<TabId>,
    next_tab: u32,
    next_local: u32,
    aliases: Vec<String>,
    names: NameDirectory,
}

/// What a new tab starts with.
struct Seed {
    remote_id: Option<String>,
    from: Option<String>,
    to: Vec<Address>,
    cc: Vec<Address>,
    bcc: Vec<Address>,
    subject: String,
    body: String,
    quoted: Option<String>,
    attachments: Vec<AttachmentMeta>,
    thread: Option<ThreadKey>,
    in_reply_to: Option<String>,
    references: Vec<String>,
    answer: Option<String>,
}

impl Seed {
    fn blank() -> Self {
        Self {
            remote_id: None,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: String::new(),
            body: String::new(),
            quoted: None,
            attachments: Vec::new(),
            thread: None,
            in_reply_to: None,
            references: Vec::new(),
            answer: None,
        }
    }
}

impl Composer {
    pub fn new(account: AccountId) -> Self {
        Self {
            account,
            tabs: Vec::new(),
            active: None,
            next_tab: 1,
            next_local: 1,
            aliases: Vec::new(),
            names: NameDirectory::new(),
        }
    }

    /// The addresses the user owns: the account address first, then every alias. Reply
    /// recipients are filtered against this list, and one of them is chosen as the sender.
    pub fn set_identity(&mut self, aliases: &[String]) {
        self.aliases = aliases.to_vec();
    }

    pub fn own_addresses(&self) -> &[String] {
        &self.aliases
    }

    pub fn account(&self) -> &AccountId {
        &self.account
    }

    /// Remembers display names from the thread so a typed address keeps its name.
    pub fn remember(&mut self, addresses: &[Address]) {
        for address in addresses {
            self.names.remember(address);
        }
    }

    pub fn name_for(&self, email: &str) -> Option<&str> {
        self.names.name_for(email)
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn active(&self) -> Option<TabId> {
        self.active
    }

    pub fn tab(&self, id: TabId) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.active.and_then(|id| self.tab(id))
    }

    pub fn state_of(&self, id: TabId) -> Option<SendState> {
        self.tab(id).map(|tab| tab.state)
    }

    pub fn is_sending(&self) -> bool {
        self.tabs.iter().any(|tab| tab.state == SendState::Sending)
    }

    /// Every tab still holding unsaved work.
    pub fn unsaved(&self) -> Vec<TabId> {
        self.tabs.iter().filter(|tab| tab.dirty).map(|tab| tab.id).collect()
    }

    fn tab_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    fn default_alias(&self) -> String {
        self.aliases.first().cloned().unwrap_or_default()
    }

    /// Opens a blank draft, keeping whatever the tab it replaces had not saved yet.
    pub fn open_blank(&mut self) -> (TabId, Vec<Effect>) {
        let kept = self.flush_all();
        let id = self.push_tab(None, Seed::blank());
        (id, kept)
    }

    /// Opens a reply, a reply-all or a forward prefilled from the message being answered.
    pub fn begin(&mut self, mode: ReplyMode, origin: &Origin) -> (TabId, Vec<Effect>) {
        let kept = self.flush_all();
        let mut seed = Seed::blank();
        seed.subject = subject_for(&origin.subject, mode);
        seed.thread = origin.thread.clone();
        seed.in_reply_to = origin.rfc_message_id.clone();
        let mut references = origin.references.clone();
        if let Some(id) = &origin.rfc_message_id {
            if !references.iter().any(|held| held == id) {
                references.push(id.clone());
            }
        }
        seed.references = references;
        seed.answer = Some(origin.entry_id.clone());
        seed.from = pick_from_alias(&origin.parties, &self.aliases);

        match mode {
            ReplyMode::Reply | ReplyMode::ReplyAll => {
                let targets = reply_recipients(&origin.parties, mode, &self.aliases);
                seed.to = targets.to;
                seed.cc = targets.cc;
                seed.quoted = Some(quoted_reply(
                    &origin.sent_on,
                    origin.parties.sender.as_ref(),
                    &origin.plain,
                ));
            }
            ReplyMode::Forward => {
                seed.attachments = origin
                    .attachments
                    .iter()
                    .filter(|meta| meta.inline_cid.is_none())
                    .cloned()
                    .collect();
                seed.quoted = Some(quoted_forward(
                    &origin.sent_on,
                    origin.parties.sender.as_ref(),
                    &origin.subject,
                    &origin.parties.to,
                    &origin.parties.cc,
                    &origin.plain,
                ));
            }
        }

        let id = self.push_tab(Some(mode), seed);
        (id, kept)
    }

    /// Puts a stored draft back on a tab so the user can go on writing it.
    pub fn resume(&mut self, draft: Draft) -> Result<TabId, Rejection> {
        if draft.account != self.account {
            return Err(Rejection::AccountMismatch);
        }
        let mut seed = Seed::blank();
        seed.remote_id = draft.remote_id.clone();
        seed.subject = draft.subject.clone();
        seed.to = parse_entries(&draft.to, &self.names);
        seed.cc = parse_entries(&draft.cc, &self.names);
        seed.bcc = parse_entries(&draft.bcc, &self.names);
        seed.thread = draft.thread.clone();
        seed.in_reply_to = draft.in_reply_to.clone();
        seed.references = draft.references.clone();
        // A draft written elsewhere may already carry the original quoted under the text. Parking
        // that quote keeps the user's part editable and stops a second copy going out.
        let (written, quoted) = split_quoted(&draft.plain);
        seed.body = written;
        seed.quoted = quoted;
        let mode = mode_for_draft(&draft.subject, seed.to.len(), seed.cc.len());
        let local_id = draft.local_id.clone();
        let id = self.push_tab(Some(mode), seed);
        if let Some(tab) = self.tab_mut(id) {
            tab.local_id = local_id;
        }
        Ok(id)
    }

    fn push_tab(&mut self, mode: Option<ReplyMode>, seed: Seed) -> TabId {
        let id = TabId(self.next_tab);
        self.next_tab += 1;
        let number = self.next_local;
        self.next_local += 1;
        let tab = Tab {
            id,
            local_id: format!("screen-draft-{}", number),
            remote_id: seed.remote_id,
            mode,
            from_alias: seed.from.clone().unwrap_or_else(|| self.default_alias()),
            to: seed.to,
            cc: seed.cc,
            bcc: seed.bcc,
            subject: seed.subject,
            body: seed.body,
            quoted: seed.quoted,
            attachments: seed.attachments,
            show_cc: !seed.cc.is_empty(),
            show_bcc: !seed.bcc.is_empty(),
            thread: seed.thread,
            in_reply_to: seed.in_reply_to,
            references: seed.references,
            answer: seed.answer,
            state: SendState::Draft,
            error: None,
            dirty: false,
            saving: false,
            message_id: None,
        };
        self.tabs.push(tab);
        self.active = Some(id);
        id
    }

    /// Keeps the text of every tab that has unsaved work, which is what happens when a tab is
    /// replaced: writing in progress is never dropped on the floor.
    pub fn flush_all(&mut self) -> Vec<Effect> {
        let ids: Vec<TabId> = self.tabs.iter().map(|tab| tab.id).collect();
        let mut effects = Vec::new();
        for id in ids {
            if let Ok(mut saved) = self.autosave(id) {
                effects.append(&mut saved);
            }
        }
        effects
    }

    /// Saves the tab when it holds something new that is worth keeping.
    pub fn autosave(&mut self, id: TabId) -> Result<Vec<Effect>, Rejection> {
        let account = self.account.clone();
        let tab = self.tab_mut(id).ok_or(Rejection::UnknownTab)?;
        if matches!(tab.state, SendState::Sending | SendState::Sent) {
            return Err(Rejection::SendInFlight);
        }
        if tab.saving || !tab.dirty {
            return Err(Rejection::NothingToSave);
        }
        if tab.to.is_empty() || (tab.body.trim().is_empty() && tab.attachments.is_empty()) {
            return Err(Rejection::DraftTooEmpty);
        }
        tab.saving = true;
        tab.dirty = false;
        Ok(vec![Effect::SaveDraft(tab.draft(&account))])
    }

    /// The provider answered a save.
    pub fn draft_saved(&mut self, id: TabId, remote_id: Option<String>) {
        if let Some(tab) = self.tab_mut(id) {
            tab.saving = false;
            if remote_id.is_some() {
                tab.remote_id = remote_id;
            }
        }
    }

    /// A save failed, so the work counts as unsaved again and will be tried later.
    pub fn save_failed(&mut self, id: TabId, reason: impl Into<String>) {
        if let Some(tab) = self.tab_mut(id) {
            tab.saving = false;
            tab.dirty = true;
            tab.error = Some(reason.into());
        }
    }

    pub fn add_recipient(
        &mut self,
        id: TabId,
        kind: RecipientKind,
        address: &Address,
    ) -> Result<(), Rejection> {
        let tab = self.tab_mut(id).ok_or(Rejection::UnknownTab)?;
        if address.email.trim().is_empty() || !address.email.contains('@') {
            return Err(Rejection::InvalidRecipient);
        }
        if tab.is_listed_anywhere(&address.email) {
            return Err(Rejection::DuplicateRecipient);
        }
        tab.holds_mut(kind).push(address.clone());
        tab.dirty = true;
        Ok(())
    }

    /// Adds every address in pasted text and hands back the pieces that were not addresses.
    pub fn paste_recipients(
        &mut self,
        id: TabId,
        kind: RecipientKind,
        text: &str,
    ) -> Result<(usize, Vec<String>), Rejection> {
        let (accepted, rejected) = partition_addresses(text);
        let tab = self.tab_mut(id).ok_or(Rejection::UnknownTab)?;
        let mut added = 0usize;
        for address in accepted {
            if !address.email.trim().is_empty() && !tab.is_listed_anywhere(&address.email) {
                tab.holds_mut(kind).push(address);
                added += 1;
            }
        }
        if added > 0 {
            tab.dirty = true;
        }
        Ok((added, rejected))
    }

    pub fn remove_recipient(
        &mut self,
        id: TabId,
        kind: RecipientKind,
        email: &str,
    ) -> Result<bool, Rejection> {
        let tab = self.tab_mut(id).ok_or(Rejection::UnknownTab)?;
        let before = tab.holds(kind).len();
        tab.holds_mut(kind).retain(|held| !held.matches(email));
        let removed = tab.holds(kind).len() != before;
        if removed {
            tab.dirty = true;
        }
        Ok(removed)
    }

    pub fn set_subject(&mut self, id: TabId, subject: &str) -> Result<(), Rejection> {
        let tab = self.tab_mut(id).ok_or(Rejection::UnknownTab)?;
        if tab.subject != subject {
            tab.subject = subject.to_string();
            tab.dirty = true;
        }
        Ok(())
    }

    pub fn set_body(&mut self, id: TabId, body: &str) -> Result<(), Rejection> {
        let tab = self.tab_mut(id).ok_or(Rejection::UnknownTab)?;
        if tab.body != body {
            tab.body = body.to_string();
            tab.dirty = true;
        }
        Ok(())
    }

    /// Sends from another address the user owns.
    pub fn set_from(&mut self, id: TabId, alias: &str) -> Result<(), Rejection> {
        let known = self.aliases.iter().any(|held| normalize(held) == normalize(alias));
        if !known {
            return Err(Rejection::NotAnAlias);
        }
        let tab = self.tab_mut(id).ok_or(Rejection::UnknownTab)?;
        if tab.from_alias != alias {
            tab.from_alias = alias.to_string();
            tab.dirty = true;
        }
        Ok(())
    }

    pub fn set_cc_visible(&mut self, id: TabId, visible: bool) -> Result<(), Rejection> {
        let tab = self.tab_mut(id).ok_or(Rejection::UnknownTab)?;
        tab.show_cc = visible;
        if !visible {
            tab.cc.clear();
        }
        Ok(())
    }

    pub fn set_bcc_visible(&mut self, id: TabId, visible: bool) -> Result<(), Rejection> {
        let tab = self.tab_mut(id).ok_or(Rejection::UnknownTab)?;
        tab.show_bcc = visible;
        if !visible {
            tab.bcc.clear();
        }
        Ok(())
    }

    pub fn attach(&mut self, id: TabId, meta: AttachmentMeta) -> Result<(), Rejection> {
        let tab = self.tab_mut(id).ok_or(Rejection::UnknownTab)?;
        if !tab.attachments.iter().any(|held| held.id == meta.id) {
            tab.attachments.push(meta);
            tab.dirty = true;
        }
        Ok(())
    }

    pub fn detach(&mut self, id: TabId, attachment_id: &str) -> Result<bool, Rejection> {
        let tab = self.tab_mut(id).ok_or(Rejection::UnknownTab)?;
        let before = tab.attachments.len();
        tab.attachments.retain(|held| held.id != attachment_id);
        let removed = tab.attachments.len() != before;
        if removed {
            tab.dirty = true;
        }
        Ok(removed)
    }

    /// Drops a stored letter into the tab. Text the user already wrote is not overwritten.
    pub fn apply_template(&mut self, id: TabId, template: &Template) -> Result<(), Rejection> {
        let entries = parse_entries(&template.to, &self.names);
        let tab = self.tab_mut(id).ok_or(Rejection::UnknownTab)?;
        if tab.subject.trim().is_empty() {
            tab.subject = template.subject.clone();
        }
        if tab.body.trim().is_empty() {
            tab.body = template.body.clone();
        }
        if tab.to.is_empty() {
            tab.to = entries;
        }
        tab.dirty = true;
        Ok(())
    }

    /// The explicit send: one outgoing message, one provider call, and the tab waits for the
    /// report.
    ///
    /// Zero saved the draft and then sent it, which is two calls. The contract allows one, so
    /// the outgoing message is built from what the tab holds and the local draft record is
    /// written only after the send is answered.
    pub fn send(
        &mut self,
        id: TabId,
        message_id: impl Into<String>,
    ) -> Result<Vec<Effect>, Rejection> {
        let account = self.account.clone();
        let tab = self.tab_mut(id).ok_or(Rejection::UnknownTab)?;
        match tab.state {
            SendState::Sending => return Err(Rejection::SendInFlight),
            SendState::Sent => return Err(Rejection::AlreadySent),
            _ => {}
        }
        if tab.to.is_empty() {
            return Err(Rejection::NoRecipients);
        }
        if tab.body.trim().is_empty() && tab.attachments.is_empty() {
            return Err(Rejection::EmptyMessage);
        }
        let message_id = message_id.into();
        let mut draft = tab.sent_draft(&account);
        // Threading: the chain the message belongs to, then the one it answers, then itself.
        if !draft.references.iter().any(|held| held == &message_id) {
            draft.references.push(message_id.clone());
        }
        let outgoing = OutgoingMessage { draft, rfc_message_id: message_id.clone() };
        tab.state = SendState::Sending;
        tab.message_id = Some(message_id);
        tab.error = None;
        tab.dirty = false;
        tab.saving = false;
        Ok(vec![Effect::Send(outgoing)])
    }

    /// Tries a send the provider never answered. Same Message-ID, so a later reconciliation can
    /// find the message in Sent, and still one call.
    pub fn retry(&mut self, id: TabId) -> Result<Vec<Effect>, Rejection> {
        let message_id = match self.tab(id) {
            None => return Err(Rejection::UnknownTab),
            Some(tab) => match tab.state {
                SendState::Failed | SendState::DeliveryUnknown => match &tab.message_id {
                    Some(message_id) => message_id.clone(),
                    None => return Err(Rejection::NothingToRetry),
                },
                _ => return Err(Rejection::NothingToRetry),
            },
        };
        self.send(id, message_id)
    }

    /// The app reports what happened to a send.
    pub fn report_send(&mut self, id: TabId, report: SendReport) -> SendOutcome {
        let tab = match self.tab_mut(id) {
            Some(tab) => tab,
            None => return SendOutcome::Kept,
        };
        match report {
            SendReport::Accepted { remote_id } => {
                tab.state = SendState::Sent;
                tab.dirty = false;
                tab.error = None;
                if remote_id.is_some() {
                    tab.remote_id = remote_id;
                }
                SendOutcome::Sent
            }
            SendReport::Rejected(reason) => {
                tab.state = SendState::Failed;
                tab.error = Some(reason);
                tab.dirty = true;
                tab.saving = false;
                SendOutcome::Kept
            }
            SendReport::Uncertain(reason) => {
                tab.state = SendState::DeliveryUnknown;
                tab.error = Some(reason);
                SendOutcome::Kept
            }
        }
    }

    /// Takes a tab away, keeping its text: a tab the user closes is not a tab they threw away.
    pub fn remove(&mut self, id: TabId) -> (Option<Tab>, Vec<Effect>) {
        let tab = match self.take(id) {
            Some(tab) => tab,
            None => return (None, Vec::new()),
        };
        let effects = match tab.state {
            SendState::Sent | SendState::Sending => Vec::new(),
            _ if tab.dirty && !tab.to.is_empty() && !tab.body.trim().is_empty() => {
                vec![Effect::SaveDraft(tab.draft(&self.account))]
            }
            _ => Vec::new(),
        };
        (Some(tab), effects)
    }

    /// Throws a draft away on purpose: nothing is saved, and a stored copy is deleted.
    pub fn discard(&mut self, id: TabId) -> Vec<Effect> {
        let tab = match self.take(id) {
            Some(tab) => tab,
            None => return Vec::new(),
        };
        match tab.remote_id {
            Some(remote) => vec![Effect::DeleteDraft {
                account: self.account.clone(),
                local_id: tab.local_id.clone(),
                remote_id: Some(remote),
            }],
            None => Vec::new(),
        }
    }

    fn take(&mut self, id: TabId) -> Option<Tab> {
        let index = self.tabs.iter().position(|tab| tab.id == id)?;
        let tab = self.tabs.remove(index);
        if self.active == Some(id) {
            self.active = self.tabs.last().map(|tab| tab.id);
        }
        Some(tab)
    }

    pub fn activate(&mut self, id: TabId) -> Result<(), Rejection> {
        if self.tab(id).is_none() {
            return Err(Rejection::UnknownTab);
        }
        self.active = Some(id);
        Ok(())
    }
}

/// Turns stored address-list entries back into recipients, putting display names back on the
/// addresses that have them.
fn parse_entries(entries: &[String], names: &NameDirectory) -> Vec<Address> {
    entries.iter().map(|entry| names.resolve(entry)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> AccountId {
        AccountId::new("acct")
    }

    fn composer() -> Composer {
        let mut composer = Composer::new(account());
        composer.set_identity(&["me@example.com".into(), "me+work@example.com".into()]);
        composer
    }

    fn origin() -> Origin {
        Origin {
            thread: Some(ThreadKey { account: account(), remote_id: "t1".into() }),
            entry_id: "m1".into(),
            rfc_message_id: Some("<m1@x>".into()),
            references: vec!["<root@x>".into()],
            subject: "Invoice".into(),
            sent_on: "Mon 1 Jan".into(),
            parties: Parties {
                sender: Some(Address::named("Ann", "ann@x.com")),
                to: vec![Address::email_only("me@example.com")],
                cc: vec![Address::email_only("bob@x.com")],
                bcc: Vec::new(),
                reply_to: Vec::new(),
            },
            plain: "the original text".into(),
            attachments: vec![AttachmentMeta {
                id: "a1".into(),
                filename: "invoice.pdf".into(),
                mime: "application/pdf".into(),
                size: 2048,
                inline_cid: None,
            }],
        }
    }

    fn file() -> AttachmentMeta {
        AttachmentMeta {
            id: "a9".into(),
            filename: "note.txt".into(),
            mime: "text/plain".into(),
            size: 12,
            inline_cid: None,
        }
    }

    fn addressed(composer: &mut Composer, id: TabId) {
        composer.add_recipient(id, RecipientKind::To, &Address::email_only("ann@x.com")).unwrap();
    }

    #[test]
    fn a_new_tab_starts_empty_and_holds_nothing_to_send() {
        let mut composer = composer();
        let (id, effects) = composer.open_blank();
        assert!(effects.is_empty());
        let tab = composer.tab(id).unwrap();
        assert_eq!(tab.state, SendState::Draft);
        assert!(!tab.dirty);
        assert_eq!(tab.recipients_count(), 0);
        assert_eq!(tab.from_alias, "me@example.com");
        assert_eq!(composer.active(), Some(id));
    }

    #[test]
    fn a_reply_is_prefilled_with_the_person_being_answered_and_the_subject() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::Reply, &origin());
        let tab = composer.tab(id).unwrap();
        assert_eq!(tab.to.len(), 1);
        assert_eq!(tab.to[0].email, "ann@x.com");
        assert_eq!(tab.subject, "Re: Invoice");
        assert!(tab.cc.is_empty());
        assert_eq!(tab.mode, Some(ReplyMode::Reply));
    }

    #[test]
    fn a_prefilled_reply_counts_as_no_unsaved_work() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::Reply, &origin());
        assert!(!composer.tab(id).unwrap().dirty);
        assert_eq!(composer.autosave(id), Err(Rejection::NothingToSave));
    }

    #[test]
    fn a_reply_records_what_it_answers_so_threading_survives_to_the_send() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::Reply, &origin());
        let tab = composer.tab(id).unwrap();
        assert_eq!(tab.in_reply_to.as_deref(), Some("<m1@x>"));
        assert_eq!(tab.references, vec!["<root@x>".to_string(), "<m1@x>".to_string()]);
        assert_eq!(tab.thread.as_ref().map(|thread| thread.remote_id.as_str()), Some("t1"));
        assert_eq!(tab.answer.as_deref(), Some("m1"));
    }

    #[test]
    fn a_reply_all_is_prefilled_with_everyone_but_me() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::ReplyAll, &origin());
        let tab = composer.tab(id).unwrap();
        let emails: Vec<&str> = tab.to.iter().map(|a| a.email.as_str()).collect();
        assert_eq!(emails, vec!["ann@x.com"]);
        let cc: Vec<&str> = tab.cc.iter().map(|a| a.email.as_str()).collect();
        assert_eq!(cc, vec!["bob@x.com"]);
        assert!(tab.show_cc);
    }

    #[test]
    fn a_forward_starts_without_a_recipient_and_carries_the_files() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::Forward, &origin());
        let tab = composer.tab(id).unwrap();
        assert!(tab.to.is_empty());
        assert_eq!(tab.subject, "Fwd: Invoice");
        assert_eq!(tab.attachments.len(), 1);
    }

    #[test]
    fn the_reply_is_sent_from_the_alias_the_message_was_addressed_to() {
        let mut composer = composer();
        let mut source = origin();
        source.parties.to = vec![Address::email_only("ME+WORK@example.com")];
        let (id, _) = composer.begin(ReplyMode::Reply, &source);
        assert_eq!(composer.tab(id).unwrap().from_alias, "me+work@example.com");
    }

    #[test]
    fn typing_marks_a_tab_unsaved_and_a_save_hands_over_the_draft() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        addressed(&mut composer, id);
        composer.set_body(id, "hello").unwrap();
        assert!(composer.tab(id).unwrap().dirty);
        let effects = composer.autosave(id).unwrap();
        assert_eq!(effects.len(), 1);
        match effects.first().unwrap() {
            Effect::SaveDraft(draft) => {
                assert_eq!(draft.plain, "hello");
                assert_eq!(draft.to, vec!["ann@x.com".to_string()]);
                assert_eq!(draft.account, account());
                assert_eq!(draft.local_id, "screen-draft-1");
            }
            other => panic!("expected a draft save, got {:?}", other),
        }
        assert!(!composer.tab(id).unwrap().dirty);
        assert_eq!(composer.autosave(id), Err(Rejection::NothingToSave));
    }

    #[test]
    fn a_draft_is_never_stored_without_a_recipient_or_any_text() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        composer.set_subject(id, "meeting").unwrap();
        assert_eq!(composer.autosave(id), Err(Rejection::DraftTooEmpty));
        addressed(&mut composer, id);
        assert_eq!(composer.autosave(id), Err(Rejection::DraftTooEmpty));
        composer.set_body(id, "content").unwrap();
        assert!(composer.autosave(id).is_ok());
    }

    #[test]
    fn a_file_counts_as_text_when_saving_an_otherwise_blank_draft() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        addressed(&mut composer, id);
        composer.attach(id, file()).unwrap();
        assert!(composer.autosave(id).is_ok());
    }

    #[test]
    fn a_failed_save_makes_the_work_unsaved_again() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        addressed(&mut composer, id);
        composer.set_body(id, "text").unwrap();
        composer.autosave(id).unwrap();
        composer.save_failed(id, "disk full");
        assert!(composer.tab(id).unwrap().dirty);
        assert_eq!(composer.tab(id).unwrap().error.as_deref(), Some("disk full"));
    }

    #[test]
    fn an_address_is_listed_once_across_all_three_headers() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        addressed(&mut composer, id);
        assert_eq!(
            composer.add_recipient(id, RecipientKind::Cc, &Address::email_only("ANN@x.com")),
            Err(Rejection::DuplicateRecipient)
        );
        assert!(composer.tab(id).unwrap().cc.is_empty());
    }

    #[test]
    fn an_address_needs_an_at_sign() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        assert_eq!(
            composer.add_recipient(id, RecipientKind::To, &Address::email_only("ann")),
            Err(Rejection::InvalidRecipient)
        );
    }

    #[test]
    fn pasted_addresses_are_added_and_the_junk_is_handed_back() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        let (added, rejected) = composer
            .paste_recipients(id, RecipientKind::To, "ann@x.com, bob@x.com hello")
            .unwrap();
        assert_eq!(added, 2);
        assert_eq!(rejected, vec!["hello".to_string()]);
        assert_eq!(composer.tab(id).unwrap().to.len(), 2);
    }

    #[test]
    fn removing_a_recipient_leaves_the_others() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        composer
            .paste_recipients(id, RecipientKind::To, "ann@x.com bob@x.com")
            .unwrap();
        assert!(composer.remove_recipient(id, RecipientKind::To, "ANN@x.com").unwrap());
        assert_eq!(composer.tab(id).unwrap().to.len(), 1);
        assert!(!composer.remove_recipient(id, RecipientKind::To, "gone@x.com").unwrap());
    }

    #[test]
    fn hiding_a_header_that_was_filled_removes_its_recipients() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::ReplyAll, &origin());
        composer.set_cc_visible(id, false).unwrap();
        assert!(composer.tab(id).unwrap().cc.is_empty());
        assert!(!composer.tab(id).unwrap().show_cc);
    }

    #[test]
    fn sending_from_an_address_the_user_does_not_own_is_refused() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        assert_eq!(composer.set_from(id, "other@x.com"), Err(Rejection::NotAnAlias));
        composer.set_from(id, "me+work@example.com").unwrap();
        assert_eq!(composer.tab(id).unwrap().from_alias, "me+work@example.com");
    }

    #[test]
    fn nothing_is_sent_until_the_user_asks() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::Reply, &origin());
        composer.set_body(id, "on it").unwrap();
        let effects = composer.autosave(id).unwrap();
        assert!(matches!(effects.first().unwrap(), Effect::SaveDraft(_)));
        assert!(!composer.is_sending());
        assert_eq!(composer.state_of(id), Some(SendState::Draft));
    }

    #[test]
    fn a_send_hands_over_exactly_one_outgoing_message() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::Reply, &origin());
        composer.set_body(id, "on it").unwrap();
        let effects = composer.send(id, "<mid-1@lucina>").unwrap();
        assert_eq!(effects.len(), 1);
        match effects.first().unwrap() {
            Effect::Send(outgoing) => {
                assert_eq!(outgoing.rfc_message_id, "<mid-1@lucina>");
                assert_eq!(outgoing.draft.to, vec!["Ann <ann@x.com>".to_string()]);
                assert_eq!(outgoing.draft.in_reply_to.as_deref(), Some("<m1@x>"));
                assert_eq!(
                    outgoing.draft.references,
                    vec!["<root@x>".to_string(), "<m1@x>".to_string(), "<mid-1@lucina>".to_string()]
                );
                assert!(outgoing.draft.plain.starts_with("on it"));
                assert!(outgoing.draft.plain.contains("> the original text"));
            }
            other => panic!("expected a send, got {:?}", other),
        }
        assert_eq!(composer.state_of(id), Some(SendState::Sending));
    }

    #[test]
    fn the_quoted_original_is_not_part_of_the_text_being_written() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::Reply, &origin());
        assert_eq!(composer.tab(id).unwrap().body, "");
        assert!(composer.tab(id).unwrap().outgoing_text().contains("wrote:"));
    }

    #[test]
    fn a_second_send_while_one_is_in_flight_is_refused() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::Reply, &origin());
        composer.set_body(id, "on it").unwrap();
        composer.send(id, "<mid-1@lucina>").unwrap();
        assert_eq!(composer.send(id, "<mid-2@lucina>"), Err(Rejection::SendInFlight));
        assert_eq!(composer.tab(id).unwrap().message_id.as_deref(), Some("<mid-1@lucina>"));
    }

    #[test]
    fn a_send_needs_somebody_to_send_it_to() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        composer.set_body(id, "hi").unwrap();
        assert_eq!(composer.send(id, "<m@lucina>"), Err(Rejection::NoRecipients));
        assert_eq!(composer.state_of(id), Some(SendState::Draft));
    }

    #[test]
    fn a_send_needs_text_or_a_file() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        addressed(&mut composer, id);
        assert_eq!(composer.send(id, "<m@lucina>"), Err(Rejection::EmptyMessage));
        composer.attach(id, file()).unwrap();
        assert!(composer.send(id, "<m@lucina>").is_ok());
    }

    #[test]
    fn a_message_about_an_attachment_warns_instead_of_blocking() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        addressed(&mut composer, id);
        composer.set_body(id, "see the file attached").unwrap();
        assert!(composer.tab(id).unwrap().mentions_a_file_without_one());
        assert!(composer.send(id, "<m@lucina>").is_ok());
        composer.attach(id, file()).unwrap();
        assert!(!composer.tab(id).unwrap().mentions_a_file_without_one());
    }

    #[test]
    fn a_send_leaves_no_autosave_behind_to_resurrect_the_draft() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::Reply, &origin());
        composer.set_body(id, "on it").unwrap();
        composer.autosave(id).unwrap();
        composer.send(id, "<mid@lucina>").unwrap();
        assert_eq!(composer.autosave(id), Err(Rejection::SendInFlight));
        assert!(composer.unsaved().is_empty());
    }

    #[test]
    fn an_accepted_send_ends_the_tab() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::Reply, &origin());
        composer.set_body(id, "on it").unwrap();
        composer.send(id, "<mid@lucina>").unwrap();
        let report = SendReport::Accepted { remote_id: Some("d9".into()) };
        assert_eq!(composer.report_send(id, report), SendOutcome::Sent);
        let (tab, effects) = composer.remove(id);
        assert!(tab.unwrap().remote_id.is_some());
        assert!(effects.is_empty());
        assert!(composer.tab(id).is_none());
        assert_eq!(composer.active(), None);
    }

    #[test]
    fn a_refused_send_keeps_every_word_the_user_typed() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::Reply, &origin());
        composer.set_body(id, "on it").unwrap();
        composer.send(id, "<mid@lucina>").unwrap();
        let report = SendReport::Rejected("quota reached".into());
        assert_eq!(composer.report_send(id, report), SendOutcome::Kept);
        assert_eq!(composer.state_of(id), Some(SendState::Failed));
        assert_eq!(composer.tab(id).unwrap().body, "on it");
        assert!(composer.tab(id).unwrap().dirty);
    }

    #[test]
    fn a_send_that_may_have_arrived_is_left_uncertain_and_is_never_retried_by_itself() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::Reply, &origin());
        composer.set_body(id, "on it").unwrap();
        composer.send(id, "<mid@lucina>").unwrap();
        composer.report_send(id, SendReport::Uncertain("connection lost".into()));
        assert_eq!(composer.state_of(id), Some(SendState::DeliveryUnknown));
        assert!(!composer.is_sending());
        assert!(composer.unsaved().is_empty());
        assert_eq!(composer.autosave(id), Err(Rejection::NothingToSave));
    }

    #[test]
    fn retrying_an_uncertain_send_reuses_the_same_message_id() {
        let mut composer = composer();
        let (id, _) = composer.begin(ReplyMode::Reply, &origin());
        composer.set_body(id, "on it").unwrap();
        composer.send(id, "<mid@lucina>").unwrap();
        composer.report_send(id, SendReport::Uncertain("lost".into()));
        let effects = composer.retry(id).unwrap();
        assert_eq!(effects.len(), 1);
        match effects.first().unwrap() {
            Effect::Send(outgoing) => assert_eq!(outgoing.rfc_message_id, "<mid@lucina>"),
            other => panic!("expected a send, got {:?}", other),
        }
        assert_eq!(composer.state_of(id), Some(SendState::Sending));
    }

    #[test]
    fn nothing_is_retried_that_is_not_waiting_on_a_send() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        assert_eq!(composer.retry(id), Err(Rejection::NothingToRetry));
        addressed(&mut composer, id);
        composer.set_body(id, "text").unwrap();
        assert_eq!(composer.retry(id), Err(Rejection::NothingToRetry));
    }

    #[test]
    fn closing_a_tab_that_holds_unsaved_work_saves_it_first() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        addressed(&mut composer, id);
        composer.set_body(id, "unfinished").unwrap();
        let (tab, effects) = composer.remove(id);
        assert!(tab.is_some());
        assert_eq!(effects.len(), 1);
        assert!(matches!(effects.first().unwrap(), Effect::SaveDraft(_)));
    }

    #[test]
    fn closing_a_tab_that_was_already_saved_stores_it_no_again() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        addressed(&mut composer, id);
        composer.set_body(id, "finished draft").unwrap();
        composer.autosave(id).unwrap();
        composer.draft_saved(id, Some("d1".into()));
        let (_, effects) = composer.remove(id);
        assert!(effects.is_empty());
    }

    #[test]
    fn discarding_throws_away_a_draft_that_was_never_stored_without_saving_it() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        addressed(&mut composer, id);
        composer.set_body(id, "junk").unwrap();
        assert!(composer.discard(id).is_empty());
        assert!(composer.tab(id).is_none());
    }

    #[test]
    fn discarding_a_stored_draft_deletes_the_stored_copy() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        addressed(&mut composer, id);
        composer.set_body(id, "junk").unwrap();
        composer.autosave(id).unwrap();
        composer.draft_saved(id, Some("d1".into()));
        let effects = composer.discard(id);
        assert_eq!(
            effects,
            vec![Effect::DeleteDraft {
                account: account(),
                local_id: "screen-draft-1".into(),
                remote_id: Some("d1".into()),
            }]
        );
    }

    #[test]
    fn two_drafts_can_be_open_at_once_and_switching_keeps_both_texts() {
        let mut composer = composer();
        let (first, _) = composer.open_blank();
        addressed(&mut composer, first);
        composer.set_body(first, "to ann").unwrap();
        let (second, kept) = composer.open_blank();
        assert_eq!(kept.len(), 1);
        addressed(&mut composer, second);
        composer.set_body(second, "to bob").unwrap();
        composer.activate(first).unwrap();
        assert_eq!(composer.active_tab().unwrap().id, first);
        assert_eq!(composer.tab(first).unwrap().body, "to ann");
        assert_eq!(composer.tab(second).unwrap().body, "to bob");
    }

    #[test]
    fn opening_a_second_reply_saves_the_reply_that_was_being_written() {
        let mut composer = composer();
        let (first, _) = composer.begin(ReplyMode::Reply, &origin());
        composer.set_body(first, "half written").unwrap();
        let (second, effects) = composer.begin(ReplyMode::ReplyAll, &origin());
        assert_ne!(first, second);
        assert_eq!(effects.len(), 1);
        assert!(matches!(effects.first().unwrap(), Effect::SaveDraft(_)));
        assert_eq!(composer.tabs().len(), 2);
    }

    #[test]
    fn a_stored_draft_comes_back_on_a_tab_with_its_recipients_and_linkage() {
        let mut composer = composer();
        let draft = Draft {
            account: account(),
            local_id: "screen-draft-7".into(),
            remote_id: Some("d9".into()),
            to: vec!["Ann <ann@x.com>".into()],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Re: Invoice".into(),
            plain: "half written".into(),
            in_reply_to: Some("<m1@x>".into()),
            references: vec!["<root@x>".into()],
            thread: Some(ThreadKey { account: account(), remote_id: "t1".into() }),
        };
        let id = composer.resume(draft).unwrap();
        let tab = composer.tab(id).unwrap();
        assert_eq!(tab.to[0].display(), "Ann <ann@x.com>");
        assert_eq!(tab.body, "half written");
        assert_eq!(tab.local_id, "screen-draft-7");
        assert_eq!(tab.remote_id.as_deref(), Some("d9"));
        assert!(!tab.dirty);
        assert_eq!(tab.mode, Some(ReplyMode::Reply));
        assert_eq!(composer.autosave(id), Err(Rejection::NothingToSave));
    }

    #[test]
    fn a_draft_from_another_account_does_not_open_on_this_one() {
        let mut composer = composer();
        let draft = Draft {
            account: AccountId::new("other"),
            local_id: "x".into(),
            remote_id: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: String::new(),
            plain: String::new(),
            in_reply_to: None,
            references: Vec::new(),
            thread: None,
        };
        assert_eq!(composer.resume(draft), Err(Rejection::AccountMismatch));
    }

    #[test]
    fn a_template_fills_an_empty_tab_and_leaves_written_text_alone() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        composer.set_body(id, "my own words").unwrap();
        composer
            .apply_template(
                id,
                &Template {
                    name: "Follow up".into(),
                    subject: "Checking in".into(),
                    body: "Dear ".into(),
                    to: vec!["ann@x.com".into()],
                },
            )
            .unwrap();
        let tab = composer.tab(id).unwrap();
        assert_eq!(tab.body, "my own words");
        assert_eq!(tab.subject, "Checking in");
        assert_eq!(tab.to.len(), 1);
        assert!(tab.dirty);
    }

    #[test]
    fn a_name_seen_in_the_thread_is_offered_for_a_typed_address() {
        let mut composer = composer();
        composer.remember(&[Address::named("Ann", "ann@x.com")]);
        let (id, _) = composer.open_blank();
        composer.add_recipient(id, RecipientKind::To, &Address::email_only("ANN@x.com")).unwrap();
        assert_eq!(composer.name_for("ann@x.com"), Some("Ann"));
        assert_eq!(composer.tab(id).unwrap().to[0].email, "ANN@x.com");
    }

    #[test]
    fn a_draft_holds_its_files_as_metadata_only() {
        let mut composer = composer();
        let (id, _) = composer.open_blank();
        addressed(&mut composer, id);
        composer.set_body(id, "here").unwrap();
        composer.attach(id, file()).unwrap();
        assert_eq!(composer.detach(id, "a9").unwrap(), true);
        assert!(composer.tab(id).unwrap().attachments.is_empty());
        assert!(composer.tab(id).unwrap().dirty);
    }
}
