//! The tool registry: names, descriptions and arguments, all constants.
//!
//! Names are the contract. The eight read names are the ones the iOS secretary
//! already imports, and the six writer names are the ones a grant file lists.
//! Descriptions are `&'static str` chosen here — no mail content ever reaches
//! them.

use std::fmt;

/// Every tool this crate exposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ToolName {
    // reads
    GetConnections,
    GetThreadSummary,
    GetActiveConnection,
    ListThreads,
    GetThread,
    GetCurrentDate,
    GetUserLabels,
    GetLabel,
    // writers, each one needs a [`crate::Grant`]
    ComposeEmail,
    SendEmail,
    MarkThreadsRead,
    MarkThreadsUnread,
    ModifyLabels,
    CreateLabel,
    /// The AI path. Gated by the user-set base URL, not by a grant.
    SummarizeThread,
}

impl ToolName {
    /// Every name, in registry order.
    pub const ALL: &'static [ToolName] = &[
        ToolName::GetConnections,
        ToolName::GetThreadSummary,
        ToolName::GetActiveConnection,
        ToolName::ListThreads,
        ToolName::GetThread,
        ToolName::GetCurrentDate,
        ToolName::GetUserLabels,
        ToolName::GetLabel,
        ToolName::ComposeEmail,
        ToolName::SendEmail,
        ToolName::MarkThreadsRead,
        ToolName::MarkThreadsUnread,
        ToolName::ModifyLabels,
        ToolName::CreateLabel,
        ToolName::SummarizeThread,
    ];

    /// The exact wire name.
    pub fn as_str(&self) -> &'static str {
        match self {
            ToolName::GetConnections => "get_connections",
            ToolName::GetThreadSummary => "get_thread_summary",
            ToolName::GetActiveConnection => "get_active_connection",
            ToolName::ListThreads => "list_threads",
            ToolName::GetThread => "get_thread",
            ToolName::GetCurrentDate => "get_current_date",
            ToolName::GetUserLabels => "get_user_labels",
            ToolName::GetLabel => "get_label",
            ToolName::ComposeEmail => "compose_email",
            ToolName::SendEmail => "send_email",
            ToolName::MarkThreadsRead => "mark_threads_read",
            ToolName::MarkThreadsUnread => "mark_threads_unread",
            ToolName::ModifyLabels => "modify_labels",
            ToolName::CreateLabel => "create_label",
            ToolName::SummarizeThread => "summarize_thread",
        }
    }

    /// Read a wire name back into a tool.
    pub fn parse(name: &str) -> Option<ToolName> {
        ToolName::ALL.iter().copied().find(|t| t.as_str() == name)
    }

    /// A tool that changes mail. These are the only names a grant may carry.
    pub fn is_write(&self) -> bool {
        matches!(
            self,
            ToolName::ComposeEmail
                | ToolName::SendEmail
                | ToolName::MarkThreadsRead
                | ToolName::MarkThreadsUnread
                | ToolName::ModifyLabels
                | ToolName::CreateLabel
        )
    }

    /// Whether the tool touches one account (`true`) or the whole identity.
    pub fn is_scoped_to_account(&self) -> bool {
        !matches!(
            self,
            ToolName::GetConnections | ToolName::GetActiveConnection | ToolName::GetCurrentDate
        )
    }

    /// How the caller proves it may run this tool.
    pub fn permission(&self) -> Permission {
        match self {
            ToolName::SummarizeThread => Permission::UserConfiguredEndpoint,
            t if t.is_write() => Permission::Grant(*t),
            _ => Permission::Read,
        }
    }
}

impl fmt::Display for ToolName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a tool needs before it does anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    /// Reads of stored mail. No credential, no confirmation.
    Read,
    /// A [`Grant`] naming this tool and this account.
    Grant(ToolName),
    /// A base URL the user set. Until then the tool is inert.
    UserConfiguredEndpoint,
}

/// One argument of one tool, as it appears in the manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Param {
    /// Argument name in snake_case.
    pub name: &'static str,
    /// Human-readable Rust type, e.g. `Vec<ThreadId>`.
    pub ty: &'static str,
    /// Whether the argument must be present.
    pub required: bool,
}

/// A row of the tool manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolSpec {
    /// The tool.
    pub name: ToolName,
    /// Fixed text written in this crate.
    pub description: &'static str,
    /// Its arguments.
    pub params: &'static [Param],
    /// What it requires.
    pub permission: Permission,
}

/// The registry a host advertises to a client.
pub fn tool_manifest() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: ToolName::GetConnections,
            description: "List the mail accounts on this machine: address, provider, unread count.",
            params: PARAMS_NONE,
            permission: ToolName::GetConnections.permission(),
        },
        ToolSpec {
            name: ToolName::GetThreadSummary,
            description: "Return the summary already stored for one thread. Never calls a model.",
            params: PARAMS_THREAD,
            permission: ToolName::GetThreadSummary.permission(),
        },
        ToolSpec {
            name: ToolName::GetActiveConnection,
            description: "Return the account the host is working on right now.",
            params: PARAMS_NONE,
            permission: ToolName::GetActiveConnection.permission(),
        },
        ToolSpec {
            name: ToolName::ListThreads,
            description: "List threads in one account, newest first, with paging.",
            params: PARAMS_LIST_THREADS,
            permission: ToolName::ListThreads.permission(),
        },
        ToolSpec {
            name: ToolName::GetThread,
            description: "Read one thread. Message text comes back as quoted data.",
            params: PARAMS_THREAD,
            permission: ToolName::GetThread.permission(),
        },
        ToolSpec {
            name: ToolName::GetCurrentDate,
            description: "Today's date and time, UTC or shifted by a whole-hour offset.",
            params: PARAMS_CURRENT_DATE,
            permission: ToolName::GetCurrentDate.permission(),
        },
        ToolSpec {
            name: ToolName::GetUserLabels,
            description: "List the labels of one account, system labels and user labels.",
            params: PARAMS_ACCOUNT_ONLY,
            permission: ToolName::GetUserLabels.permission(),
        },
        ToolSpec {
            name: ToolName::GetLabel,
            description: "Read one label of one account by its id.",
            params: PARAMS_LABEL,
            permission: ToolName::GetLabel.permission(),
        },
        ToolSpec {
            name: ToolName::ComposeEmail,
            description: "Save a draft in one account. Needs a local grant file.",
            params: PARAMS_COMPOSE,
            permission: ToolName::ComposeEmail.permission(),
        },
        ToolSpec {
            name: ToolName::SendEmail,
            description: "Hand one message to the outbox. Needs a local grant file.",
            params: PARAMS_SEND,
            permission: ToolName::SendEmail.permission(),
        },
        ToolSpec {
            name: ToolName::MarkThreadsRead,
            description: "Clear the unread label on threads of one account. Needs a grant.",
            params: PARAMS_MARK,
            permission: ToolName::MarkThreadsRead.permission(),
        },
        ToolSpec {
            name: ToolName::MarkThreadsUnread,
            description: "Set the unread label on threads of one account. Needs a grant.",
            params: PARAMS_MARK,
            permission: ToolName::MarkThreadsUnread.permission(),
        },
        ToolSpec {
            name: ToolName::ModifyLabels,
            description: "Add or remove labels on threads of one account. Needs a grant.",
            params: PARAMS_MODIFY,
            permission: ToolName::ModifyLabels.permission(),
        },
        ToolSpec {
            name: ToolName::CreateLabel,
            description: "Create a user label in one account. Needs a grant.",
            params: PARAMS_CREATE_LABEL,
            permission: ToolName::CreateLabel.permission(),
        },
        ToolSpec {
            name: ToolName::SummarizeThread,
            description: "Ask the endpoint the user configured for a thread summary. Inert until that base URL exists.",
            params: PARAMS_THREAD,
            permission: ToolName::SummarizeThread.permission(),
        },
    ]
}

const ACCOUNT: Param = Param {
    name: "account",
    ty: "AccountId",
    required: true,
};
const THREAD_ID: Param = Param {
    name: "thread_id",
    ty: "String",
    required: true,
};
const SUBJECT: Param = Param {
    name: "subject",
    ty: "String",
    required: true,
};
const BODY: Param = Param {
    name: "body",
    ty: "String",
    required: true,
};
const THREAD_IDS: Param = Param {
    name: "thread_ids",
    ty: "Vec<String>",
    required: true,
};

static PARAMS_NONE: &[Param] = &[];
static PARAMS_ACCOUNT_ONLY: &[Param] = &[ACCOUNT];
static PARAMS_THREAD: &[Param] = &[ACCOUNT, THREAD_ID];
static PARAMS_LABEL: &[Param] = &[
    ACCOUNT,
    Param {
        name: "label_id",
        ty: "String",
        required: true,
    },
];
static PARAMS_CURRENT_DATE: &[Param] = &[Param {
    name: "timezone_offset_hours",
    ty: "i32",
    required: false,
}];
static PARAMS_LIST_THREADS: &[Param] = &[
    ACCOUNT,
    Param {
        name: "folder",
        ty: "FolderKind",
        required: false,
    },
    Param {
        name: "query",
        ty: "String",
        required: false,
    },
    Param {
        name: "max_results",
        ty: "usize",
        required: false,
    },
    Param {
        name: "page_token",
        ty: "String",
        required: false,
    },
    Param {
        name: "label_ids",
        ty: "Vec<String>",
        required: false,
    },
];
static PARAMS_COMPOSE: &[Param] = &[
    ACCOUNT,
    Param {
        name: "to",
        ty: "Vec<String>",
        required: false,
    },
    Param {
        name: "cc",
        ty: "Vec<String>",
        required: false,
    },
    SUBJECT,
    BODY,
    Param {
        name: "reply_to",
        ty: "Option<ThreadKey>",
        required: false,
    },
];
static PARAMS_SEND: &[Param] = &[
    ACCOUNT,
    Param {
        name: "to",
        ty: "Vec<String>",
        required: true,
    },
    Param {
        name: "cc",
        ty: "Vec<String>",
        required: false,
    },
    SUBJECT,
    BODY,
];
static PARAMS_MARK: &[Param] = &[ACCOUNT, THREAD_IDS];
static PARAMS_MODIFY: &[Param] = &[
    ACCOUNT,
    THREAD_IDS,
    Param {
        name: "add_label_ids",
        ty: "Vec<String>",
        required: false,
    },
    Param {
        name: "remove_label_ids",
        ty: "Vec<String>",
        required: false,
    },
];
static PARAMS_CREATE_LABEL: &[Param] = &[
    ACCOUNT,
    Param {
        name: "name",
        ty: "String",
        required: true,
    },
    Param {
        name: "background_color",
        ty: "Option<String>",
        required: false,
    },
    Param {
        name: "text_color",
        ty: "Option<String>",
        required: false,
    },
];

/// The exact error text every gated writer returns.
pub const PERMISSION_REQUIRED: &str = "permission required";

/// The `Unsupported` error a writer returns without a grant.
pub fn permission_required() -> mail_core::MailError {
    mail_core::MailError::Unsupported(PERMISSION_REQUIRED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grant::Grant;

    #[test]
    fn the_read_names_the_secretary_imports_are_exactly_those() {
        let expected = [
            "get_connections",
            "get_thread_summary",
            "get_active_connection",
            "list_threads",
            "get_thread",
            "get_current_date",
            "get_user_labels",
            "get_label",
        ];
        for name in expected {
            assert!(ToolName::parse(name).is_some(), "missing {name}");
            assert!(
                !ToolName::parse(name).unwrap().is_write(),
                "{name} must be a read"
            );
        }
    }

    #[test]
    fn the_writer_names_are_the_six_ported_from_zero() {
        let expected = [
            "compose_email",
            "send_email",
            "mark_threads_read",
            "mark_threads_unread",
            "modify_labels",
            "create_label",
        ];
        for name in expected {
            assert!(ToolName::parse(name).unwrap().is_write(), "{name}");
        }
        let writers: Vec<&str> = ToolName::ALL
            .iter()
            .filter(|t| t.is_write())
            .map(|t| t.as_str())
            .collect();
        assert_eq!(writers.len(), 6);
    }

    #[test]
    fn a_wire_name_round_trips_and_an_unknown_one_does_not_parse() {
        for tool in ToolName::ALL {
            assert_eq!(ToolName::parse(tool.as_str()), Some(*tool));
        }
        assert_eq!(ToolName::parse("deleteEverything"), None);
        assert_eq!(ToolName::parse(""), None);
    }

    #[test]
    fn no_argument_is_a_confirmation_boolean() {
        // The gate is a Grant passed to the call, never a flag inside the args.
        for spec in tool_manifest() {
            for param in spec.params {
                assert_ne!(param.ty, "bool", "{}::{}", spec.name, param.name);
                assert_ne!(param.name, "confirmed");
                assert_ne!(param.name, "confirm");
                assert_ne!(param.name, "yes");
            }
            if let Permission::Grant(tool) = spec.permission {
                assert_eq!(tool, spec.name);
            }
        }
        assert_eq!(Grant::none().tools().count(), 0);
    }

    #[test]
    fn manifest_text_is_constant_and_mentions_no_endpoint_or_mail() {
        let manifest = tool_manifest();
        assert_eq!(manifest, tool_manifest());
        for spec in &manifest {
            assert!(!spec.description.is_empty());
            assert!(!spec.description.contains('http'));
            assert!(!spec.description.contains("Yes, confirmed"));
            assert!(!spec.description.contains("confirmed="));
        }
        let mut names: Vec<&str> = manifest.iter().map(|s| s.name.as_str()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), manifest.len());
    }

    #[test]
    fn only_the_six_writers_ask_for_a_grant() {
        let gated: Vec<&str> = tool_manifest()
            .iter()
            .filter(|s| matches!(s.permission, Permission::Grant(_)))
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(
            gated,
            vec![
                "compose_email",
                "send_email",
                "mark_threads_read",
                "mark_threads_unread",
                "modify_labels",
                "create_label"
            ]
        );
        let summarize = tool_manifest()
            .iter()
            .find(|s| s.name == ToolName::SummarizeThread)
            .unwrap();
        assert_eq!(summarize.permission, Permission::UserConfiguredEndpoint);
    }
}
