//! The eight read tools.
//!
//! Reads need no credential: they see what is already on this machine. Every
//! result keeps the account id in the key, keeps columns out of the data frame,
//! and never returns a link — this crate invents no endpoints.

use crate::clock::Today;
use crate::data::{QuotedMessage, UntrustedBody};
use crate::source::{Connection, LabelInfo, MailSource, ThreadListing, ThreadQuery};
use mail_core::{AccountId, FolderKind, MailError, MailResult, ThreadKey};

/// Most rows one page may ask for.
pub const MAX_PAGE_SIZE: usize = 50;
/// The default page, small because a model reads it.
pub const DEFAULT_PAGE_SIZE: usize = 5;
/// How much body text one message contributes to a result.
pub const MAX_BODY_BYTES_PER_MESSAGE: usize = 12_000;

/// `list_threads` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListThreadsArgs {
    /// The account to read. `None` uses the active connection.
    pub account: Option<AccountId>,
    /// Restrict to one folder kind.
    pub folder: Option<FolderKind>,
    /// A search string, handed over untouched.
    pub query: Option<String>,
    /// Page size, clamped to [`MAX_PAGE_SIZE`].
    pub max_results: usize,
    /// Token from the previous page.
    pub page_token: Option<String>,
    /// Restrict to these label ids.
    pub label_ids: Vec<String>,
}

impl Default for ListThreadsArgs {
    fn default() -> Self {
        Self {
            account: None,
            folder: Some(FolderKind::Inbox),
            query: None,
            max_results: DEFAULT_PAGE_SIZE,
            page_token: None,
            label_ids: Vec::new(),
        }
    }
}

impl ListThreadsArgs {
    /// Reject a date operator the domain parser rejects, instead of quietly
    /// returning a page full of unrelated mail.
    pub fn validate(&self) -> MailResult<()> {
        if self.max_results == 0 {
            return Err(MailError::Permanent(
                "max_results must be at least 1".to_string(),
            ));
        }
        if let Some(query) = &self.query {
            mail_core::parse_search(query)
                .map_err(|e| MailError::Permanent(format!("bad search: {e}")))?;
        }
        Ok(())
    }
}

/// One page of threads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadsOut {
    /// The account the page came from.
    pub account: AccountId,
    /// Rows, newest first.
    pub threads: Vec<ThreadListing>,
    /// Ask again with this to get the next page.
    pub next_page_token: Option<String>,
}

impl ThreadsOut {
    /// The text blocks an MCP client sees.
    pub fn content(&self) -> Vec<String> {
        if self.threads.is_empty() {
            return vec!["No threads found".to_string()];
        }
        self.threads
            .iter()
            .flat_map(|thread| {
                vec![
                    format!(
                        "Subject: {} | ID: {} | Latest Message Received: {}",
                        thread.subject, thread.key.remote_id, thread.latest_unix
                    ),
                    format!(
                        "Latest Message Sender: {} <{}> | Unread: {}",
                        thread.latest_from_name, thread.latest_from_email, thread.unread
                    ),
                ]
            })
            .collect()
    }
}

/// `get_thread` and `get_thread_summary` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadArgs {
    /// The account to read. `None` uses the active connection.
    pub account: Option<AccountId>,
    /// The thread id. Required.
    pub thread_id: Option<String>,
}

impl ThreadArgs {
    fn key(&self, account: AccountId) -> MailResult<ThreadKey> {
        let remote_id = self
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| MailError::Permanent("thread_id is required".to_string()))?;
        Ok(ThreadKey {
            account,
            remote_id: remote_id.to_string(),
        })
    }
}

/// One thread, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadOut {
    /// Which account it came from.
    pub key: ThreadKey,
    /// Subject of the newest message.
    pub subject: String,
    /// Messages oldest first, each body quoted as data.
    pub messages: Vec<QuotedMessage>,
    /// Label ids on the newest message.
    pub labels: Vec<String>,
}

impl ThreadOut {
    /// The text blocks an MCP client sees: four metadata lines, then one quoted
    /// frame per message.
    pub fn content(&self) -> Vec<String> {
        let mut out = vec![
            format!("Subject: {}", self.subject),
            format!("Thread ID: {}", self.key.remote_id),
            format!("Account: {}", self.key.account.as_str()),
            format!("Messages: {}", self.messages.len()),
        ];
        out.extend(self.messages.iter().map(QuotedMessage::render));
        out
    }
}

/// The stored summary of a thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSummaryOut {
    /// Whether anything was stored.
    pub found: bool,
    /// The stored line, as data. It was written from mail content.
    pub summary: Option<UntrustedBody>,
    /// Subject of the newest message.
    pub subject: String,
    /// Display name of the newest sender.
    pub latest_from_name: String,
    /// Address of the newest sender.
    pub latest_from_email: String,
    /// Newest arrival, unix seconds.
    pub latest_unix: i64,
}

impl ThreadSummaryOut {
    /// The text blocks an MCP client sees.
    pub fn content(&self) -> Vec<String> {
        if !self.found {
            return vec!["No summary found".to_string()];
        }
        let mut out = vec![self
            .summary
            .as_ref()
            .map(UntrustedBody::frame)
            .unwrap_or_default()];
        out.extend([
            format!("Subject: {}", self.subject),
            format!(
                "Sender: {} <{}>",
                self.latest_from_name, self.latest_from_email
            ),
            format!("Date: {}", self.latest_unix),
        ]);
        out
    }
}

/// The accounts of this identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionsOut {
    /// One row per connected account.
    pub connections: Vec<Connection>,
}

impl ConnectionsOut {
    /// The text blocks an MCP client sees.
    pub fn content(&self) -> Vec<String> {
        self.connections
            .iter()
            .map(|connection| {
                format!(
                    "Email: {} | Provider: {} | Account: {} | Unread: {}",
                    connection.email,
                    connection.provider,
                    connection.account.as_str(),
                    connection.unread
                )
            })
            .collect()
    }
}

/// Labels of one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelsOut {
    /// The account they belong to.
    pub account: AccountId,
    /// System labels first, then user labels by name.
    pub labels: Vec<LabelInfo>,
}

impl LabelsOut {
    /// The text blocks an MCP client sees.
    pub fn content(&self) -> Vec<String> {
        if self.labels.is_empty() {
            return vec!["No labels found".to_string()];
        }
        vec![self
            .labels
            .iter()
            .map(|label| {
                format!(
                    "Name: {} ID: {} Kind: {} Messages: {}",
                    label.name,
                    label.id,
                    label_kind(label),
                    label.messages
                )
            })
            .collect::<Vec<_>>()
            .join("\n")]
    }
}

fn label_kind(label: &LabelInfo) -> &'static str {
    if label.is_system() {
        "system"
    } else {
        "user"
    }
}

/// `get_label` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetLabelArgs {
    /// The account to read. `None` uses the active connection.
    pub account: Option<AccountId>,
    /// The label id, for example `INBOX` or `Label_7`.
    pub label_id: String,
}

/// `get_current_date` arguments.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CurrentDateArgs {
    /// Whole hours from UTC. Absent means UTC.
    pub timezone_offset_hours: Option<i32>,
}

/// `get_user_labels` and the account-only reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountArgs {
    /// The account to read. `None` uses the active connection.
    pub account: Option<AccountId>,
}

impl<S: MailSource> crate::MailTools<S> {
    /// `get_connections` — every account of this one local identity.
    pub fn get_connections(&self) -> MailResult<ConnectionsOut> {
        let mut connections = self.source.connections()?;
        connections.sort_by(|a, b| a.account.as_str().cmp(b.account.as_str()));
        Ok(ConnectionsOut { connections })
    }

    /// `get_active_connection` — the account the host is working on.
    pub fn get_active_connection(&self) -> MailResult<Connection> {
        self.source
            .active_connection()?
            .ok_or_else(|| MailError::Permanent("no active connection".to_string()))
    }

    /// `list_threads` — one page, newest first.
    pub fn list_threads(&self, args: ListThreadsArgs) -> MailResult<ThreadsOut> {
        args.validate()?;
        let account = self.target(args.account)?;
        self.require_account(&account)?;
        let query = ThreadQuery {
            account: account.clone(),
            folder: args.folder,
            query: args.query,
            max_results: args.max_results.clamp(1, MAX_PAGE_SIZE),
            page_token: args.page_token,
            label_ids: args.label_ids,
        };
        let page = self.source.list_threads(&query)?;
        Ok(ThreadsOut {
            account,
            threads: page.threads,
            next_page_token: page.next_page_token,
        })
    }

    /// `get_thread` — the thread, with every body quoted as data.
    pub fn get_thread(&self, args: ThreadArgs) -> MailResult<ThreadOut> {
        let account = self.target(args.account.clone())?;
        self.require_account(&account)?;
        let key = args.key(account)?;
        let row = self.source.thread(&key)?;
        let mut messages = row.messages;
        messages.sort_by(|a, b| {
            a.message
                .summary
                .internal_date
                .timestamp()
                .cmp(&b.message.summary.internal_date.timestamp())
        });
        let labels = messages
            .last()
            .map(|thread_message| thread_message.message.label_ids.clone())
            .unwrap_or_default();
        Ok(ThreadOut {
            subject: row.subject,
            labels,
            messages: messages
                .into_iter()
                .map(|thread_message| QuotedMessage {
                    body: UntrustedBody::from_body(&thread_message.message.body)
                        .truncated(MAX_BODY_BYTES_PER_MESSAGE),
                    message: thread_message.message,
                })
                .collect(),
            key,
        })
    }

    /// `get_thread_summary` — a summary that is already stored. Nothing here
    /// calls a model; the AI path is [`crate::ai::Summarizer::summarize_thread`].
    pub fn get_thread_summary(&self, args: ThreadArgs) -> MailResult<ThreadSummaryOut> {
        let account = self.target(args.account.clone())?;
        self.require_account(&account)?;
        let key = args.key(account)?;
        let row = self.source.thread(&key)?;
        let latest = row.latest();
        let stored = self.source.stored_summary(&key)?;
        let found = stored.is_some();
        Ok(ThreadSummaryOut {
            found,
            summary: stored.map(UntrustedBody::new),
            subject: latest
                .map(|m| m.message.summary.subject.clone())
                .unwrap_or_else(|| row.subject.clone()),
            latest_from_name: latest
                .map(|m| m.message.summary.from_name.clone())
                .unwrap_or_default(),
            latest_from_email: latest
                .map(|m| m.message.summary.from_email.clone())
                .unwrap_or_default(),
            latest_unix: latest.map(|m| m.message.summary.internal_date.timestamp()).unwrap_or(0),
        })
    }

    /// `get_current_date` — the clock, no model guessing the year.
    pub fn get_current_date(&self, args: CurrentDateArgs) -> MailResult<Today> {
        let now = self.source.now();
        match args.timezone_offset_hours {
            None => Ok(Today::utc(now)),
            Some(offset) => Today::with_offset(now, offset),
        }
    }

    /// `get_user_labels` — the labels of exactly one account.
    pub fn get_user_labels(&self, args: AccountArgs) -> MailResult<LabelsOut> {
        let account = self.target(args.account)?;
        self.require_account(&account)?;
        let mut labels = self.source.labels(&account)?;
        labels.sort_by(|a, b| {
            b.is_system()
                .cmp(&a.is_system())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(LabelsOut { account, labels })
    }

    /// `get_label` — one label, refused when it belongs to another account.
    pub fn get_label(&self, args: GetLabelArgs) -> MailResult<LabelInfo> {
        let account = self.target(args.account)?;
        self.require_account(&account)?;
        let id = args.label_id.trim();
        if id.is_empty() {
            return Err(MailError::Permanent("label_id is required".to_string()));
        }
        let label = self.source.label(&account, id)?;
        if label.account != account {
            return Err(MailError::NotFound);
        }
        Ok(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::Fixture;
    use crate::MailTools;
    use mail_core::{MessageKey, ThreadKey};

    fn tools() -> MailTools<Fixture> {
        MailTools::new(Fixture::with_inbox())
    }

    #[test]
    fn get_connections_lists_accounts_and_no_mail_content() {
        let out = tools().get_connections().unwrap();
        assert_eq!(out.connections.len(), 2);
        let content = out.content();
        assert!(content.iter().any(|line| line.contains("Email: ada@example.com")));
        assert!(content.iter().all(|line| !line.contains("password")));
        assert!(content.iter().all(|line| !line.contains("http")));
    }

    #[test]
    fn get_active_connection_names_one_account_and_says_so_when_there_is_none() {
        let out = tools().get_active_connection().unwrap();
        assert_eq!(out.email, "ada@example.com");
        let empty = MailTools::new(Fixture::disconnected());
        let err = empty.get_active_connection().unwrap_err();
        assert!(
            matches!(&err, MailError::Permanent(text) if text == "no active connection"),
            "{err}"
        );
    }

    #[test]
    fn list_threads_pages_newest_first_and_hands_the_token_straight_through() {
        let source = Fixture::with_ten_threads();
        let tools = MailTools::new(source.clone());
        let first = tools
            .list_threads(ListThreadsArgs {
                account: Some(AccountId::new("personal")),
                max_results: 4,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(first.threads.len(), 4);
        assert_eq!(first.threads[0].latest_unix, 100);
        let token = first.next_page_token.clone().expect("a second page");
        let second = tools
            .list_threads(ListThreadsArgs {
                account: Some(AccountId::new("personal")),
                max_results: 4,
                page_token: Some(token.clone()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(second.threads[0].latest_unix, 96);
        let seen = source.last_query();
        assert_eq!(seen.page_token.as_deref(), Some(token.as_str()));
        assert_eq!(seen.max_results, 4);
    }

    #[test]
    fn a_page_size_over_the_cap_or_of_zero_is_not_silently_accepted() {
        let tools = tools();
        let out = tools
            .list_threads(ListThreadsArgs {
                account: Some(AccountId::new("personal")),
                max_results: 10_000,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(tools.source().last_query().max_results, MAX_PAGE_SIZE);
        assert!(out.threads.len() <= MAX_PAGE_SIZE);
        let err = tools
            .list_threads(ListThreadsArgs {
                account: Some(AccountId::new("personal")),
                max_results: 0,
                ..Default::default()
            })
            .unwrap_err();
        assert!(matches!(err, MailError::Permanent(_)), "{err}");
    }

    #[test]
    fn a_query_with_a_bad_date_is_rejected_instead_of_returning_everything() {
        let err = tools()
            .list_threads(ListThreadsArgs {
                account: Some(AccountId::new("personal")),
                query: Some("after:01-02-2026 subject:invoice".into()),
                ..Default::default()
            })
            .unwrap_err();
        assert!(
            matches!(&err, MailError::Permanent(text) if text.contains("bad date")),
            "{err}"
        );
    }

    #[test]
    fn an_empty_thread_list_says_no_threads_found() {
        let out = tools()
            .list_threads(ListThreadsArgs {
                account: Some(AccountId::new("personal")),
                folder: Some(FolderKind::Snoozed),
                ..Default::default()
            })
            .unwrap();
        assert!(out.threads.is_empty());
        assert_eq!(out.content(), vec!["No threads found".to_string()]);
    }

    #[test]
    fn get_thread_orders_messages_and_quotes_each_body_as_data() {
        let out = tools()
            .get_thread(ThreadArgs {
                account: Some(AccountId::new("personal")),
                thread_id: Some("t1".into()),
            })
            .unwrap();
        assert_eq!(out.messages.len(), 3);
        assert_eq!(
            out.messages
                .iter()
                .map(|m| m.message.summary.key.remote_id.clone())
                .collect::<Vec<_>>(),
            vec!["m1", "m2", "m3"]
        );
        let content = out.content();
        let (data, declared) = crate::data::split_frame(content.last().unwrap())
            .expect("the last block is a frame");
        assert_eq!(declared, data.len());
        assert!(data.contains("quoted reply"));
    }

    #[test]
    fn a_huge_body_is_cut_at_the_limit_and_says_the_frame_is_shorter() {
        let tools = tools();
        let out = tools
            .get_thread(ThreadArgs {
                account: Some(AccountId::new("personal")),
                thread_id: Some("t-long".into()),
            })
            .unwrap();
        let body = &out.messages[0].body;
        assert_eq!(body.len(), MAX_BODY_BYTES_PER_MESSAGE);
        assert_eq!(
            body.frame().lines().next().unwrap(),
            format!("BEGIN {} ({MAX_BODY_BYTES_PER_MESSAGE} bytes)", crate::data::DATA_SENTINEL)
        );
    }

    #[test]
    fn the_same_thread_id_in_two_accounts_never_mixes() {
        let tools = tools();
        let in_work = tools
            .get_thread(ThreadArgs {
                account: Some(AccountId::new("work")),
                thread_id: Some("t1".into()),
            })
            .unwrap();
        assert_eq!(in_work.subject, "Work thread with the same id");
        assert_eq!(in_work.key.account, AccountId::new("work"));
        assert!(in_work
            .messages
            .iter()
            .all(|m| m.message.summary.thread.account == AccountId::new("work")));
        let missing = tools
            .get_thread(ThreadArgs {
                account: Some(AccountId::new("personal")),
                thread_id: Some("t1-but-not-really".into()),
            })
            .unwrap_err();
        assert_eq!(missing, MailError::NotFound);
    }

    #[test]
    fn an_unknown_or_absent_account_is_refused_before_any_read() {
        let unknown = tools()
            .get_thread(ThreadArgs {
                account: Some(AccountId::new("nobody")),
                thread_id: Some("t1".into()),
            })
            .unwrap_err();
        assert!(matches!(unknown, MailError::NotFound), "{unknown}");

        let mut fixture = Fixture::disconnected();
        fixture.add_orphan_thread();
        let err = MailTools::new(fixture)
            .get_thread(ThreadArgs {
                account: None,
                thread_id: Some("t1".into()),
            })
            .unwrap_err();
        assert!(
            matches!(&err, MailError::Permanent(text) if text == "no active connection"),
            "{err}"
        );
    }

    #[test]
    fn a_missing_thread_id_is_a_typed_error_not_a_default() {
        for id in [None, Some("".into()), Some("   ".into())] {
            let err = tools()
                .get_thread(ThreadArgs {
                    account: Some(AccountId::new("personal")),
                    thread_id: id.clone(),
                })
                .unwrap_err();
            assert!(
                matches!(&err, MailError::Permanent(text) if text == "thread_id is required"),
                "{id:?}: {err}"
            );
        }
    }

    #[test]
    fn a_thread_result_carries_no_link_because_this_crate_invents_no_endpoint() {
        let out = tools()
            .get_thread(ThreadArgs {
                account: Some(AccountId::new("personal")),
                thread_id: Some("t1".into()),
            })
            .unwrap();
        assert!(out
            .content()
            .iter()
            .all(|line| !line.starts_with("URL") && !line.starts_with("Link")));
        assert!(out
            .content()
            .iter()
            .take(4)
            .all(|line| !line.contains("://")));
    }

    #[test]
    fn get_thread_summary_returns_a_stored_summary_and_never_invents_one() {
        let tools = tools();
        let stored = tools
            .get_thread_summary(ThreadArgs {
                account: Some(AccountId::new("personal")),
                thread_id: Some("t1".into()),
            })
            .unwrap();
        assert!(stored.found);
        let content = stored.content();
        let (data, _) = crate::data::split_frame(&content[0]).expect("a framed summary");
        assert_eq!(data, "3 messages, most recent about the invoice");
        assert!(content[1].starts_with("Subject: "));

        let missing = tools
            .get_thread_summary(ThreadArgs {
                account: Some(AccountId::new("personal")),
                thread_id: Some("t-nosummary".into()),
            })
            .unwrap();
        assert!(!missing.found);
        assert_eq!(missing.content(), vec!["No summary found".to_string()]);
    }

    #[test]
    fn get_current_date_reports_utc_and_a_shifted_clock() {
        let tools = tools();
        let utc = tools.get_current_date(CurrentDateArgs::default()).unwrap();
        assert_eq!(utc.datetime, "2026-12-03 17:20:31");
        let shifted = tools
            .get_current_date(CurrentDateArgs {
                timezone_offset_hours: Some(2),
            })
            .unwrap();
        assert_eq!(shifted.datetime, "2026-12-03 19:20:31");
        assert_eq!(shifted.offset_hours, 2);
        assert!(tools
            .get_current_date(CurrentDateArgs {
                timezone_offset_hours: Some(99),
            })
            .is_err());
    }

    #[test]
    fn get_user_labels_lists_only_the_labels_of_the_asked_account() {
        let out = tools()
            .get_user_labels(AccountArgs {
                account: Some(AccountId::new("personal")),
            })
            .unwrap();
        assert!(out.labels.iter().all(|l| l.account == AccountId::new("personal")));
        assert!(out.labels.iter().any(|l| l.name == "receipts"));
        assert_eq!(label_kind(&out.labels[0]), "system", "system labels first");
        let other = tools()
            .get_user_labels(AccountArgs {
                account: Some(AccountId::new("work")),
            })
            .unwrap();
        assert!(other.labels.iter().all(|l| l.account == AccountId::new("work")));
        assert!(!other.labels.iter().any(|l| l.name == "receipts"));
    }

    #[test]
    fn get_label_resolves_one_label_and_refuses_another_accounts_id() {
        let label = tools()
            .get_label(GetLabelArgs {
                account: Some(AccountId::new("personal")),
                label_id: "Label_7".into(),
            })
            .unwrap();
        assert_eq!(label.name, "receipts");
        let err = tools()
            .get_label(GetLabelArgs {
                account: Some(AccountId::new("work")),
                label_id: "Label_7".into(),
            })
            .unwrap_err();
        assert_eq!(err, MailError::NotFound);
        let empty = tools()
            .get_label(GetLabelArgs {
                account: Some(AccountId::new("personal")),
                label_id: " ".into(),
            })
            .unwrap_err();
        assert!(
            matches!(&empty, MailError::Permanent(text) if text == "label_id is required"),
            "{empty}"
        );
    }

    #[test]
    fn a_thread_key_always_carries_the_account_it_was_read_from() {
        let out = tools()
            .get_thread(ThreadArgs {
                account: Some(AccountId::new("personal")),
                thread_id: Some("t1".into()),
            })
            .unwrap();
        assert_eq!(
            out.key,
            ThreadKey {
                account: AccountId::new("personal"),
                remote_id: "t1".into()
            }
        );
        assert!(out
            .messages
            .iter()
            .all(|m| m.message.summary.key.account == AccountId::new("personal")));
        assert_eq!(
            out.messages[0].message.summary.key,
            MessageKey {
                account: AccountId::new("personal"),
                remote_id: "m1".into(),
            },
            "the domain message key carries the account, as C00 requires"
        );
    }
}
