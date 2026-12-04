//! `mail-mcp` — the mail tools and assistant plumbing of LucinaMail (C12).
//!
//! This is the surface a local MCP client, or the secretary in the iOS app, uses
//! to read mail and — only with an explicit local grant — to change it. It is a
//! library, not a server: the stdio framing, the session and the process startup
//! belong to the CLI (`apps/cli`, C09). What lives here is the tool registry, the
//! typed arguments, the permission gate and the quoting rules.
//!
//! # What is ported, and what deliberately is not
//!
//! The read tools keep the names the Secretary already imports:
//! [`crate::ToolName::GetConnections`] and friends, spelled `get_connections`,
//! `get_thread_summary`, `get_active_connection`, `list_threads`, `get_thread`,
//! `get_current_date`, `get_user_labels`, `get_label`. The writers are
//! `compose_email`, `send_email`, `mark_threads_read`, `mark_threads_unread`,
//! `modify_labels` and `create_label`.
//!
//! Zero gated a write behind a row in a hosted approval table and, in one dead
//! constant, behind the strings `Yes, confirmed.` and `No, denied.`. Neither is
//! ported. A word in the arguments is something quoted mail can produce, and a
//! hosted table would mean an endpoint this product does not run. The gate here
//! is a [`Grant`](crate::grant::Grant) the calling process passes in, created
//! from a file the user wrote. Without it every writer returns
//! `MailError::Unsupported("permission required")` before it reads any mail.
//! `compose_email` is listed among the writers in the contract and is gated the
//! same way, so no write path is open by default.
//!
//! Zero's `AssistantToolError`, `digest`, return-to URL whitelist, link tokens,
//! SMS approval cards and conversation transport are server and UI plumbing with
//! no local counterpart, so they are not here either. Where a decision had to be
//! made it was made the stricter way, and the reasoning is in the module docs.
//!
//! # Two invariants that hold everywhere in this crate
//!
//! - **Mail is data.** Text from a message arrives as [`UntrustedBody`], framed
//!   and length-prefixed, and never reaches a tool description or a system
//!   prompt. See [`data`](crate::data).
//! - **No model, no download, no endpoint.** Nothing here selects a model,
//!   fetches weights, or calls a URL. The AI path stays `Unsupported` until the
//!   user sets a base URL, and even then the HTTP call is made by the host. See
//!   [`ai`](crate::ai).
//!
//! # Example
//!
//! ```
//! use mail_mcp::{ComposeEmailArgs, Fixture, Grant, MailTools, ToolName};
//! use mail_core::AccountId;
//!
//! let tools = MailTools::new(Fixture::with_inbox());
//! let account = AccountId::new("personal");
//!
//! // No grant: the draft is not even attempted.
//! let args = ComposeEmailArgs {
//!     account: Some(account.clone()),
//!     to: vec!["bob@example.com".into()],
//!     subject: "Kickoff".into(),
//!     body: "Shipping on Monday".into(),
//!     ..Default::default()
//! };
//! let denied = tools.compose_email(args.clone(), &Grant::none()).unwrap_err();
//! assert_eq!(denied.to_string(), "unsupported capability: permission required");
//!
//! // A grant naming this tool and this account is what unlocks it.
//! let out = tools
//!     .compose_email(args, &Grant::one(ToolName::ComposeEmail, account))
//!     .unwrap();
//! assert!(!out.sent);
//! assert_eq!(tools.source().sent().len(), 0);
//! ```

mod addressing;
mod ai;
mod clock;
mod data;
mod fixture;
mod grant;
mod read;
mod source;
mod thinking;
mod tools;
mod write;

pub use addressing::{
    bare_address, derive_envelope, forward_subject, normalize_address, normalize_recipients,
    reply_subject, resolve_from, validate_text, EnvelopeOverrides, ReplyKind, MAX_BODY_BYTES,
    MAX_RECIPIENTS, MAX_SUBJECT_BYTES,
};
pub use ai::{
    request_text, validate_endpoint, would_send_content, AssistantSettings, CompletionRequest,
    SummarizeArgs, Summarizer, SummaryOut, TextCompletion, AI_DISABLED, MAX_SUMMARY_INPUT_BYTES,
    NO_ENDPOINT, SYSTEM_PROMPT,
};
pub use clock::Today;
pub use data::{split_frame, QuotedMessage, UntrustedBody, DATA_SENTINEL};
pub use fixture::{sample_message, stored_message, thread, thread_row, Fixture, FIXTURE_NOW};
pub use grant::{Grant, GrantAccounts, MAX_GRANT_FILE_BYTES};
pub use read::{
    AccountArgs, ConnectionsOut, CurrentDateArgs, GetLabelArgs, LabelsOut, ListThreadsArgs,
    ThreadArgs, ThreadOut, ThreadSummaryOut, ThreadsOut, DEFAULT_PAGE_SIZE,
    MAX_BODY_BYTES_PER_MESSAGE, MAX_PAGE_SIZE,
};
pub use source::{
    Connection, Envelope, LabelColor, LabelInfo, MailSource, ModifyReport, ThreadListing,
    ThreadMessage, ThreadPage, ThreadQuery, ThreadRow, INBOX_LABEL, SPAM_LABEL, TRASH_LABEL,
    UNREAD_LABEL,
};
pub use thinking::{Thought, ThoughtArgs, ThoughtLog};
pub use tools::{
    permission_required, tool_manifest, Param, Permission, ToolName, ToolSpec, PERMISSION_REQUIRED,
};
pub use write::{
    local_message_id, normalize_label_change, ComposeEmailArgs, CreateLabelArgs, DraftOut,
    MarkThreadsArgs, ModifyLabelsArgs, ModifyOut, SendEmailArgs, UNVERIFIED_SAVE,
    MAX_LABEL_NAME_BYTES, MAX_WRITE_THREADS,
};

use mail_core::{AccountId, MailError, MailResult};
use source::MailSource;

/// The tools, over one source of mail.
///
/// A host builds this once over its storage and provider and calls the methods
/// that match the tool names it advertises.
pub struct MailTools<S: MailSource> {
    source: S,
}

impl<S: MailSource> MailTools<S> {
    /// Take a source.
    pub fn new(source: S) -> Self {
        Self { source }
    }

    /// The source underneath, for a host that also reads mail directly.
    pub fn source(&self) -> &S {
        &self.source
    }

    pub(crate) fn target(&self, account: Option<AccountId>) -> MailResult<AccountId> {
        resolve_account(&self.source, account)
    }

    pub(crate) fn require_account(&self, account: &AccountId) -> MailResult<()> {
        check_account(&self.source, account)
    }

    pub(crate) fn self_addresses(&self) -> MailResult<Vec<String>> {
        own_addresses(&self.source)
    }
}

/// Which account a call runs against: the one named, or the active connection.
pub(crate) fn resolve_account<S: MailSource + ?Sized>(
    source: &S,
    account: Option<AccountId>,
) -> MailResult<AccountId> {
    match account {
        Some(account) => {
            check_account(source, &account)?;
            Ok(account)
        }
        None => source
            .active_connection()?
            .map(|connection| connection.account)
            .ok_or_else(|| MailError::Permanent("no active connection".to_string())),
    }
}

/// A call against an account nobody connected is `NotFound`, and reads no mail.
pub(crate) fn check_account<S: MailSource + ?Sized>(
    source: &S,
    account: &AccountId,
) -> MailResult<()> {
    if source
        .connections()?
        .iter()
        .any(|connection| &connection.account == account)
    {
        Ok(())
    } else {
        Err(MailError::NotFound)
    }
}

/// Every address of every connection: the set a reply must not send to.
pub(crate) fn own_addresses<S: MailSource + ?Sized>(source: &S) -> MailResult<Vec<String>> {
    let mut out = Vec::new();
    for connection in source.connections()? {
        out.extend(connection.own_addresses());
    }
    out.sort();
    out.dedup();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_names_an_account_or_falls_back_to_the_active_one() {
        let fixture = Fixture::with_inbox();
        let tools = MailTools::new(fixture.clone());
        let resolved = tools.target(None).unwrap();
        assert_eq!(resolved, AccountId::new("personal"));
        assert_eq!(
            tools.get_active_connection().unwrap().account,
            resolved,
            "the fallback is the same account the read tool reports"
        );
        let other = tools
            .target(Some(AccountId::new("work")))
            .unwrap();
        assert_eq!(other, AccountId::new("work"));
        assert_eq!(tools.target(Some(AccountId::new("ghost"))).unwrap_err(), MailError::NotFound);
    }

    #[test]
    fn self_addresses_cover_every_connection_and_alias() {
        let tools = MailTools::new(Fixture::with_inbox());
        let own = tools.self_addresses().unwrap();
        assert!(own.contains(&"ada@example.com".to_string()));
        assert!(own.contains(&"ada+lists@example.com".to_string()));
        assert!(own.contains(&"ada@work.example".to_string()));
        assert_eq!(own.len(), own.iter().collect::<std::collections::HashSet<_>>().len());
    }

    #[test]
    fn the_crate_never_names_a_model_or_a_download() {
        // No model id anywhere in the public surface of the AI path.
        let settings = AssistantSettings::default();
        assert_eq!(settings.base_url, None);
        assert!(!settings.ai_allowed());
        let request = CompletionRequest {
            endpoint: "http://127.0.0.1:11434/v1".into(),
            system: SYSTEM_PROMPT.into(),
            user: String::new(),
        };
        let json = request.to_json();
        for forbidden in ["model", "gpt", "download", "ollama pull"] {
            assert!(!json.contains(forbidden), "{forbidden} in {json}");
        }
        assert!(!SYSTEM_PROMPT.contains("http"));
    }

    #[test]
    fn the_public_surface_exports_the_items_a_host_needs() {
        // A compile-time statement: these paths exist and are usable outside.
        let manifest: Vec<ToolSpec> = tool_manifest();
        assert_eq!(manifest.len(), ToolName::ALL.len());
        let body = UntrustedBody::new("text");
        assert_eq!(split_frame(&body.frame()).unwrap().1, 4);
        assert_eq!(
            permission_required(),
            MailError::Unsupported("permission required")
        );
    }
}
