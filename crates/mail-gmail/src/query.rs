//! Folder views and [`SearchQuery`] translated into Gmail's own `q` syntax.
//!
//! A Gmail search is one string, so anything the user typed is grouped before a folder
//! restriction is AND-ed onto it: an ungrouped `a OR b` under `in:archive` would bind the
//! OR across the folder instead of inside it.

use mail_core::{FolderKind, SearchQuery, SearchTerm};

/// The `labelIds` value for a folder view, when Gmail stores that folder as a label.
///
/// `Archive` and `Snoozed` have no label id — archive is the absence of `INBOX`, and
/// snooze is a user label Gmail creates on first use — so they restrict `q` instead.
pub fn folder_label_ids(kind: FolderKind) -> Option<&'static str> {
    match kind {
        FolderKind::Inbox => Some("INBOX"),
        FolderKind::Starred => Some("STARRED"),
        FolderKind::Sent => Some("SENT"),
        FolderKind::Drafts => Some("DRAFT"),
        FolderKind::Trash => Some("TRASH"),
        FolderKind::Spam => Some("SPAM"),
        FolderKind::Archive | FolderKind::Snoozed | FolderKind::Label => None,
    }
}

/// The `q` restriction a folder view needs, kept separate from the caller's own terms.
pub fn folder_query(kind: FolderKind, text: &str) -> Option<String> {
    let text = text.trim();
    let folder = match kind {
        FolderKind::Archive => "in:archive",
        FolderKind::Snoozed => "label:Snoozed",
        _ => {
            if text.is_empty() {
                return None;
            }
            return Some(text.to_string());
        }
    };
    if text.is_empty() {
        Some(folder.to_string())
    } else {
        Some(format!("{folder} AND ({text})"))
    }
}

/// Gmail omits spam and trash from a list unless the call asks for them, so a folder view
/// that targets either must set the flag or it silently reads as empty.
pub fn needs_spam_and_trash(kind: FolderKind) -> bool {
    matches!(kind, FolderKind::Trash | FolderKind::Spam)
}

/// Translates a parsed C01 query into one Gmail string. Returns `None` when every term was
/// `account:`, which is not Gmail's to answer: this client already is one mailbox.
pub fn search_to_gmail_query(query: &SearchQuery) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for term in &query.terms {
        match term {
            SearchTerm::From(value) => parts.push(format!("from:{}", bare(value))),
            SearchTerm::To(value) => parts.push(format!("to:{}", bare(value))),
            SearchTerm::Subject(value) => parts.push(format!("subject:{}", phrase(value))),
            SearchTerm::Before(date) => parts.push(format!("before:{}", date.format("%Y-%m-%d"))),
            SearchTerm::After(date) => parts.push(format!("after:{}", date.format("%Y-%m-%d"))),
            SearchTerm::HasAttachment => parts.push("has:attachment".to_string()),
            SearchTerm::IsUnread => parts.push("is:unread".to_string()),
            SearchTerm::IsStarred => parts.push("is:starred".to_string()),
            SearchTerm::In(value) => parts.push(format!("in:{}", bare(value))),
            SearchTerm::Label(value) => parts.push(format!("label:{}", bare(value))),
            // One provider instance is one account; C06 filters across accounts instead.
            SearchTerm::Account(_) => {}
            SearchTerm::Text(value) => parts.push(phrase(value)),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join(" "))
}

/// A value for an operator that takes no spaces: quotes and newlines would break the query.
fn bare(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '"' && *ch != '{' && *ch != '}')
        .collect()
}

/// A value that may contain spaces is quoted, and an inner quote is dropped rather than
/// allowed to end the phrase early.
fn phrase(value: &str) -> String {
    let cleaned: String = value.chars().filter(|ch| *ch != '"' && !ch.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.split_whitespace().count() > 1 {
        format!("\"{trimmed}\"")
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_core::parse_search;

    #[test]
    fn label_backed_folders_restrict_by_label_and_archive_by_query() {
        assert_eq!(folder_label_ids(FolderKind::Inbox), Some("INBOX"));
        assert_eq!(folder_label_ids(FolderKind::Drafts), Some("DRAFT"));
        assert_eq!(folder_label_ids(FolderKind::Spam), Some("SPAM"));
        assert_eq!(folder_label_ids(FolderKind::Archive), None);
        assert_eq!(folder_label_ids(FolderKind::Snoozed), None);
    }

    #[test]
    fn archive_and_snoozed_group_the_callers_terms_before_anding() {
        assert_eq!(
            folder_query(FolderKind::Archive, "a OR b").as_deref(),
            Some("in:archive AND (a OR b)")
        );
        assert_eq!(
            folder_query(FolderKind::Snoozed, "").as_deref(),
            Some("label:Snoozed")
        );
        assert_eq!(
            folder_query(FolderKind::Inbox, "invoice").as_deref(),
            Some("invoice")
        );
        assert_eq!(folder_query(FolderKind::Inbox, "  "), None);
    }

    #[test]
    fn trash_and_spam_views_ask_gmail_for_otherwise_hidden_mail() {
        assert!(needs_spam_and_trash(FolderKind::Trash));
        assert!(needs_spam_and_trash(FolderKind::Spam));
        assert!(!needs_spam_and_trash(FolderKind::Inbox));
    }

    #[test]
    fn the_product_example_search_becomes_one_gmail_query() {
        let query = parse_search("from:github.com is:unread").expect("parses");
        assert_eq!(
            search_to_gmail_query(&query).as_deref(),
            Some("from:github.com is:unread")
        );
        let query = parse_search("subject:invoice has:attachment").expect("parses");
        assert_eq!(
            search_to_gmail_query(&query).as_deref(),
            Some("subject:invoice has:attachment")
        );
    }

    #[test]
    fn dates_keep_the_iso_form_gmail_expects_and_multiword_text_is_quoted() {
        let query = parse_search("after:2026-01-01 before:2027-01-01").expect("parses");
        assert_eq!(
            search_to_gmail_query(&query).as_deref(),
            Some("after:2026-01-01 before:2027-01-01")
        );
        let query = SearchQuery {
            terms: vec![SearchTerm::Subject("quarterly report".to_string())],
        };
        assert_eq!(
            search_to_gmail_query(&query).as_deref(),
            Some("subject:\"quarterly report\"")
        );
    }

    #[test]
    fn account_is_dropped_because_one_client_is_one_mailbox() {
        let query = parse_search("account:personal hello").expect("parses");
        assert_eq!(search_to_gmail_query(&query).as_deref(), Some("hello"));
        let query = parse_search("account:personal").expect("parses");
        assert_eq!(search_to_gmail_query(&query), None);
    }

    #[test]
    fn a_quote_or_newline_in_a_term_cannot_end_the_phrase_early() {
        let query = SearchQuery {
            terms: vec![SearchTerm::Text("evil\" OR in:trash".to_string())],
        };
        let built = search_to_gmail_query(&query).expect("builds");
        assert_eq!(built, "evil OR in:trash");
        let built = search_to_gmail_query(&SearchQuery {
            terms: vec![SearchTerm::From("a b\nquoted:1".to_string())],
        })
        .expect("builds");
        assert_eq!(built, "from:abquoted:1");
    }
}
