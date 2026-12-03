//! Turning a thread into a reply envelope, without obeying the thread.
//!
//! The addresses come from stored columns and from the account list, never from
//! text inside a message body. A reply to mail that says `to: attacker@x` in
//! its prose therefore goes to whoever the message was actually addressed to,
//! and Bcc is never inherited — a reply-all must not expose a hidden recipient.

use crate::source::{Envelope, ThreadMessage};
use mail_core::{MailError, MailResult};

/// Most recipients one write may name.
pub const MAX_RECIPIENTS: usize = 100;
/// A subject longer than this is not a subject.
pub const MAX_SUBJECT_BYTES: usize = 998;
/// A plain-text body over this must be finished in the mail client itself.
pub const MAX_BODY_BYTES: usize = 64_000;

/// Which kind of reply is being drafted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyKind {
    /// Only the person who wrote it, or their Reply-To.
    Reply,
    /// Everyone already on the message.
    ReplyAll,
    /// Nobody from the source. New recipients only.
    Forward,
}

/// What the caller said about recipients. `None` keeps the derived value;
/// `Some(vec![])` clears it. They are different answers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvelopeOverrides {
    /// Override for To.
    pub to: Option<Vec<String>>,
    /// Override for Cc.
    pub cc: Option<Vec<String>>,
    /// Override for Bcc. Never derived.
    pub bcc: Option<Vec<String>>,
}

/// Trim and lowercase an address for comparison.
pub fn normalize_address(address: &str) -> String {
    bare_address(address).trim().to_ascii_lowercase()
}

/// Drop the display name: `Ada <ada@example.com>` is the address on the right.
pub fn bare_address(raw: &str) -> &str {
    let Some(open) = raw.rfind('<') else {
        return raw.trim();
    };
    let tail = &raw[open + 1..];
    match tail.find('>') {
        Some(close) => tail[..close].trim(),
        None => raw.trim(),
    }
}

fn is_self(address: &str, self_addresses: &[String]) -> bool {
    let needle = normalize_address(address);
    !needle.is_empty() && self_addresses.iter().any(|a| a == &needle)
}

fn clean(list: &[String], self_addresses: &[String], seen: &mut Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in list {
        let address = normalize_address(raw);
        if address.is_empty() || is_self(&address, self_addresses) {
            continue;
        }
        if seen.iter().any(|kept| kept == &address) || out.iter().any(|kept| kept == &address) {
            continue;
        }
        seen.push(address.clone());
        out.push(address);
    }
    out
}

/// Build the recipient list for a reply, a reply-all or a forward.
///
/// Self-addresses are dropped from every list, duplicates are dropped in To, Cc,
/// Bcc order, and a reply whose only participant was the user is an error
/// instead of a message to nobody.
pub fn derive_envelope(
    kind: ReplyKind,
    source: &ThreadMessage,
    self_addresses: &[String],
    overrides: EnvelopeOverrides,
) -> MailResult<Envelope> {
    let from_envelope = &source.envelope;
    let (mut to, mut cc) = match kind {
        ReplyKind::Reply => {
            let base = if from_envelope.reply_to.is_empty() {
                vec![from_envelope.from.clone()]
            } else {
                from_envelope.reply_to.clone()
            };
            // Replying to your own mail goes to whoever you wrote, not to you.
            if base.iter().any(|a| is_self(a, self_addresses)) {
                (from_envelope.to.clone(), Vec::new())
            } else {
                (base, Vec::new())
            }
        }
        ReplyKind::ReplyAll => {
            let mut to = Vec::new();
            if from_envelope.reply_to.is_empty() {
                to.push(from_envelope.from.clone());
            } else {
                to.extend(from_envelope.reply_to.iter().cloned());
            }
            to.extend(from_envelope.to.iter().cloned());
            (to, from_envelope.cc.clone())
        }
        ReplyKind::Forward => (Vec::new(), Vec::new()),
    };
    if let Some(list) = overrides.to {
        to = list;
    }
    if let Some(list) = overrides.cc {
        cc = list;
    }
    let bcc = overrides.bcc.unwrap_or_default();
    finish(to, cc, bcc, self_addresses)
}

/// Clean recipients the caller named, with the same rules as a derived list:
/// lowercased, deduplicated in To, Cc, Bcc order, self-addresses dropped.
pub fn normalize_recipients(
    to: &[String],
    cc: &[String],
    bcc: &[String],
    self_addresses: &[String],
) -> MailResult<Envelope> {
    finish(
        to.to_vec(),
        cc.to_vec(),
        bcc.to_vec(),
        self_addresses,
    )
}

fn finish(
    to: Vec<String>,
    cc: Vec<String>,
    bcc: Vec<String>,
    self_addresses: &[String],
) -> MailResult<Envelope> {
    let mut seen = Vec::new();
    let to = clean(&to, self_addresses, &mut seen);
    let cc = clean(&cc, self_addresses, &mut seen);
    let bcc = clean(&bcc, self_addresses, &mut seen);
    if to.is_empty() && cc.is_empty() && bcc.is_empty() {
        return Err(MailError::Permanent(
            "reply_recipient_unavailable".to_string(),
        ));
    }
    if to.len() + cc.len() + bcc.len() > MAX_RECIPIENTS {
        return Err(MailError::Permanent(format!(
            "too many recipients: {}",
            to.len() + cc.len() + bcc.len()
        )));
    }
    Ok(Envelope {
        from: String::new(),
        to,
        cc,
        bcc,
        reply_to: Vec::new(),
    })
}

/// Subject of a reply: one `Re:` prefix, and never two.
pub fn reply_subject(subject: &str) -> String {
    if is_reply_prefix(subject, "re") {
        return subject.to_string();
    }
    format!("Re: {}", subject.trim())
}

/// Subject of a forward: strip every `re:`/`fw:`/`fwd:` run, then add one `Fwd:`.
pub fn forward_subject(subject: &str) -> String {
    let mut rest = subject.trim();
    loop {
        let next = strip_one_prefix(rest);
        if next == rest {
            break;
        }
        rest = next;
    }
    format!("Fwd: {}", rest.trim())
}

fn is_reply_prefix(subject: &str, word: &str) -> bool {
    let head = subject.trim_start();
    let Some((prefix, _)) = head.split_once(':') else {
        return false;
    };
    prefix.trim().eq_ignore_ascii_case(word)
}

fn strip_one_prefix(subject: &str) -> &str {
    let trimmed = subject.trim_start();
    for word in ["re", "fw", "fwd"] {
        if is_reply_prefix(trimmed, word) {
            return trimmed.split_once(':').map(|(_, rest)| rest.trim_start()).unwrap_or(trimmed);
        }
    }
    trimmed
}

/// Subject and body limits for a draft or a send.
pub fn validate_text(subject: &str, body: &str) -> MailResult<()> {
    let subject = subject.trim();
    if subject.is_empty() || subject.len() > MAX_SUBJECT_BYTES {
        return Err(MailError::Permanent(format!(
            "subject must be 1..{MAX_SUBJECT_BYTES} bytes"
        )));
    }
    if body.is_empty() || body.len() > MAX_BODY_BYTES {
        return Err(MailError::Permanent(format!(
            "body must be 1..{MAX_BODY_BYTES} bytes"
        )));
    }
    Ok(())
}

/// The address a draft is sent from: the account's own address unless the
/// caller named one of its aliases, and never an address from the mail.
pub fn resolve_from(
    own_addresses: &[String],
    requested: Option<&str>,
) -> MailResult<String> {
    let first = own_addresses
        .first()
        .cloned()
        .ok_or_else(|| MailError::Permanent("account_not_found".to_string()))?;
    match requested {
        None => Ok(first),
        Some(want) => {
            let want = normalize_address(want);
            if own_addresses.iter().any(|a| a == &want) {
                Ok(want)
            } else {
                Err(MailError::Permanent("sender_not_authorized".to_string()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_core::{AccountId, ThreadKey};

    fn thread_message(from: &str, to: &[&str], cc: &[&str], reply_to: &[&str]) -> ThreadMessage {
        ThreadMessage {
            message: crate::fixture::sample_message("m1"),
            envelope: Envelope {
                from: from.into(),
                to: to.iter().map(|a| a.to_string()).collect(),
                cc: cc.iter().map(|a| a.to_string()).collect(),
                bcc: vec![],
                reply_to: reply_to.iter().map(|a| a.to_string()).collect(),
            },
        }
    }

    fn me() -> Vec<String> {
        vec!["ada@example.com".to_string()]
    }

    #[test]
    fn a_reply_targets_the_sender_or_the_reply_to_of_the_source() {
        let source = thread_message("Bob <bob@example.com>", &["ada@example.com"], &[], &[]);
        let envelope = derive_envelope(ReplyKind::Reply, &source, &me(), Default::default()).unwrap();
        assert_eq!(envelope.to, vec!["bob@example.com"]);

        let with_reply_to = thread_message("bob@example.com", &["ada@example.com"], &[], &["team@list.example"]);
        let envelope =
            derive_envelope(ReplyKind::Reply, &with_reply_to, &me(), Default::default()).unwrap();
        assert_eq!(envelope.to, vec!["team@list.example"]);
    }

    #[test]
    fn replying_to_your_own_message_writes_to_the_original_recipients() {
        let source = thread_message(
            "ada@example.com",
            &["carol@example.com", "ada@example.com"],
            &[],
            &[],
        );
        let envelope = derive_envelope(ReplyKind::Reply, &source, &me(), Default::default()).unwrap();
        assert_eq!(envelope.to, vec!["carol@example.com"]);
    }

    #[test]
    fn reply_all_keeps_to_and_cc_but_never_inherits_bcc() {
        let mut source = thread_message("bob@example.com", &["dave@example.com"], &["erin@example.com"], &[]);
        source.envelope.bcc = vec!["secret@example.com".into()];
        let envelope =
            derive_envelope(ReplyKind::ReplyAll, &source, &me(), Default::default()).unwrap();
        assert_eq!(envelope.to, vec!["bob@example.com", "dave@example.com"]);
        assert_eq!(envelope.cc, vec!["erin@example.com"]);
        assert!(envelope.bcc.is_empty(), "bcc must never be inherited");
    }

    #[test]
    fn addresses_are_trimmed_lowercased_and_deduplicated_across_the_lists() {
        let source = thread_message(
            "  Bob@Example.COM ",
            &["bob@example.com", " CAROL@example.com "],
            &["carol@example.com"],
            &[],
        );
        let envelope =
            derive_envelope(ReplyKind::ReplyAll, &source, &me(), Default::default()).unwrap();
        assert_eq!(envelope.to, vec!["bob@example.com", "carol@example.com"]);
        assert!(envelope.cc.is_empty(), "already in To");
    }

    #[test]
    fn a_display_name_never_hides_your_own_address_and_never_reaches_the_list() {
        assert_eq!(bare_address("Ada <ada@example.com>"), "ada@example.com");
        assert_eq!(
            normalize_address(" Ada L <ADA@Example.COM> "),
            "ada@example.com"
        );
        assert_eq!(normalize_address("plain@x.example"), "plain@x.example");
        assert_eq!(normalize_address("odd <unclosed"), "odd <unclosed");

        let source = thread_message(
            "Ada L <ADA@example.com>",
            &["Bob <bob@example.com>"],
            &[],
            &[],
        );
        let envelope =
            derive_envelope(ReplyKind::ReplyAll, &source, &me(), Default::default()).unwrap();
        assert_eq!(envelope.to, vec!["bob@example.com"]);
    }

    #[test]
    fn a_reply_to_nobody_but_yourself_is_an_error_not_an_empty_draft() {
        let source = thread_message("ada@example.com", &["ada@example.com"], &[], &[]);
        let err = derive_envelope(ReplyKind::ReplyAll, &source, &me(), Default::default())
            .unwrap_err();
        assert!(
            matches!(&err, MailError::Permanent(text) if text == "reply_recipient_unavailable"),
            "{err}"
        );
    }

    #[test]
    fn clearing_a_list_and_leaving_it_out_are_different_answers() {
        let source = thread_message("bob@example.com", &["dave@example.com"], &["erin@example.com"], &[]);
        let kept = derive_envelope(ReplyKind::ReplyAll, &source, &me(), Default::default()).unwrap();
        assert_eq!(kept.cc, vec!["erin@example.com"]);
        let cleared = derive_envelope(
            ReplyKind::ReplyAll,
            &source,
            &me(),
            EnvelopeOverrides {
                cc: Some(vec![]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(cleared.cc.is_empty());
        let named = derive_envelope(
            ReplyKind::Forward,
            &source,
            &me(),
            EnvelopeOverrides {
                to: Some(vec!["frank@example.com".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(named.to, vec!["frank@example.com"]);
    }

    #[test]
    fn more_than_a_hundred_recipients_is_refused() {
        let source = thread_message("bob@example.com", &[], &[], &[]);
        let many: Vec<String> = (0..=MAX_RECIPIENTS)
            .map(|i| format!("person{i}@example.com"))
            .collect();
        let err = derive_envelope(
            ReplyKind::Forward,
            &source,
            &me(),
            EnvelopeOverrides {
                to: Some(many),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, MailError::Permanent(_)), "{err}");
    }

    #[test]
    fn explicit_recipients_follow_the_same_rules_as_derived_ones() {
        let envelope = normalize_recipients(
            &[" Bob@Example.COM ".into(), "bob@example.com".into(), "ada@example.com".into()],
            &["carol@example.com".into()],
            &[],
            &me(),
        )
        .unwrap();
        assert_eq!(envelope.to, vec!["bob@example.com"]);
        assert_eq!(envelope.cc, vec!["carol@example.com"]);
        let err = normalize_recipients(&["ada@example.com".into()], &[], &[], &me()).unwrap_err();
        assert!(
            matches!(&err, MailError::Permanent(text) if text == "reply_recipient_unavailable"),
            "{err}"
        );
    }

    #[test]
    fn subjects_get_exactly_one_prefix_and_forwarding_strips_the_old_ones() {
        assert_eq!(reply_subject("hello"), "Re: hello");
        assert_eq!(reply_subject("Re: hello"), "Re: hello");
        assert_eq!(reply_subject("re: RE: hello"), "re: RE: hello");
        assert_eq!(forward_subject("Re: Fwd: FW: hello"), "Fwd: hello");
        assert_eq!(forward_subject("hello"), "Fwd: hello");
    }

    #[test]
    fn an_empty_or_huge_subject_or_body_is_refused() {
        assert!(validate_text("", "body").is_err());
        assert!(validate_text("hi", "").is_err());
        assert!(validate_text(&"s".repeat(MAX_SUBJECT_BYTES + 1), "body").is_err());
        assert!(validate_text("hi", &"b".repeat(MAX_BODY_BYTES + 1)).is_err());
        assert!(validate_text("hi", "body").is_ok());
    }

    #[test]
    fn you_can_only_send_from_an_address_you_own() {
        let own = me();
        assert_eq!(resolve_from(&own, None).unwrap(), "ada@example.com");
        assert_eq!(
            resolve_from(&own, Some(" ADA@example.com ")).unwrap(),
            "ada@example.com"
        );
        let err = resolve_from(&own, Some("nobody@else.example")).unwrap_err();
        assert!(
            matches!(&err, MailError::Permanent(text) if text == "sender_not_authorized"),
            "{err}"
        );
        assert!(resolve_from(&[], None).is_err());
    }

    #[test]
    fn the_thread_key_never_changes_when_an_envelope_is_derived() {
        let mut source = thread_message("bob@example.com", &["ada@example.com"], &[], &[]);
        source.message.summary.thread.remote_id = "t9".into();
        source.message.summary.thread.account = AccountId::new("work");
        let envelope = derive_envelope(ReplyKind::Reply, &source, &me(), Default::default()).unwrap();
        assert_eq!(
            source.message.summary.thread,
            ThreadKey {
                account: AccountId::new("work"),
                remote_id: "t9".into()
            }
        );
        assert!(!envelope.to.is_empty());
    }
}
