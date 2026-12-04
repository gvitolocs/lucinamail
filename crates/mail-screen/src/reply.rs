//! How a reply, a reply-all and a forward are built from the message being answered.
//!
//! Zero kept the quoted original in an HTML block. This port quotes plain text only: the
//! screen never holds markup. The quote is not part of the editable body; it is appended when
//! the outgoing message is assembled, so what the user typed stays separable from what was
//! quoted.

use std::collections::{BTreeMap, HashSet};

use crate::address::{normalize, Address};

/// Which composer the user asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyMode {
    Reply,
    ReplyAll,
    Forward,
}

/// The people on the message being answered. `bcc` is read only to work out which of my own
/// aliases was addressed; it is never copied into a reply.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Parties {
    pub sender: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub reply_to: Vec<Address>,
}

impl Parties {
    pub fn from_sender(email: impl Into<String>) -> Self {
        Self {
            sender: Some(Address::email_only(email)),
            ..Self::default()
        }
    }
}

/// The reply form's recipient lists.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReplyTargets {
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
}

impl ReplyTargets {
    pub fn total(&self) -> usize {
        self.to.len() + self.cc.len()
    }
}

const REPLY_WORDS: [&str; 4] = ["re", "aw", "sv", "antw"];
const FORWARD_WORDS: [&str; 4] = ["fwd", "fw", "wg", "tr"];

/// Skips ASCII whitespace, returning a byte index on a character boundary.
fn skip_space(text: &str, mut index: usize) -> usize {
    let bytes = text.as_bytes();
    while index < bytes.len() && bytes[index].is_ascii_whitespace() {
        index += 1;
    }
    index
}

/// Removes one leading `Re:`-shaped prefix, including the `Re[2]:` form seen in threads.
fn strip_prefix_once(text: &str, words: &[&str]) -> Option<String> {
    let head = text.trim_start();
    let lower = head.to_ascii_lowercase();
    for word in words {
        if !lower.starts_with(word) {
            continue;
        }
        let mut index = skip_space(&lower, word.len());
        if lower[index..].starts_with('[') {
            let close = match lower[index..].find(']') {
                Some(offset) => index + offset,
                None => continue,
            };
            let digits = &lower[index + 1..close];
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            index = skip_space(&lower, close + 1);
        }
        if !lower[index..].starts_with(':') {
            continue;
        }
        index = skip_space(&lower, index + 1);
        return Some(head[index..].to_string());
    }
    None
}

fn starts_with_reply_prefix(subject: &str) -> bool {
    strip_prefix_once(subject, &REPLY_WORDS).is_some()
}

fn starts_with_forward_prefix(subject: &str) -> bool {
    strip_prefix_once(subject, &FORWARD_WORDS).is_some()
}

/// Removes every stacked prefix: `RE: Fwd: re: Hello` becomes `Hello`.
pub fn strip_subject_prefixes(subject: &str) -> String {
    let mut current = subject.to_string();
    loop {
        let mut next = match strip_prefix_once(&current, &REPLY_WORDS) {
            Some(stripped) => stripped,
            None => current.clone(),
        };
        next = match strip_prefix_once(&next, &FORWARD_WORDS) {
            Some(stripped) => stripped,
            None => next,
        };
        if next == current {
            break;
        }
        current = next;
    }
    current.trim().to_string()
}

/// A reply never stacks a prefix, so threaded subjects stay identical across a conversation.
/// A forward always carries exactly one `Fwd:`.
pub fn subject_for(subject: &str, mode: ReplyMode) -> String {
    let original = subject.trim();
    match mode {
        ReplyMode::Forward => {
            format!("Fwd: {}", strip_subject_prefixes(original)).trim().to_string()
        }
        ReplyMode::Reply | ReplyMode::ReplyAll => {
            let base = match strip_prefix_once(original, &REPLY_WORDS) {
                Some(stripped) => stripped,
                None => original.to_string(),
            };
            format!("Re: {}", base).trim().to_string()
        }
    }
}

struct Picker {
    own: HashSet<String>,
    seen: HashSet<String>,
}

impl Picker {
    fn take(&mut self, list: &[Address]) -> Vec<Address> {
        let mut out = Vec::new();
        for address in list {
            if address.email.is_empty() {
                continue;
            }
            let key = normalize(&address.email);
            if self.seen.contains(&key) || self.own.contains(&key) {
                continue;
            }
            self.seen.insert(key);
            out.push(address.clone());
        }
        out
    }
}

/// Works out who a reply goes to.
///
/// Reply-To wins over the sender. Any of my own addresses, every alias included, is removed,
/// case-insensitively, and no address appears twice. A message I sent myself is followed up
/// with its original recipients; when that nets nobody, the note goes back to me.
pub fn reply_recipients(parties: &Parties, mode: ReplyMode, own: &[String]) -> ReplyTargets {
    if mode == ReplyMode::Forward {
        return ReplyTargets::default();
    }

    let mut picker = Picker {
        own: own.iter().filter(|a| !a.is_empty()).map(|a| normalize(a)).collect(),
        seen: HashSet::new(),
    };

    let mine = parties.sender.as_ref().map(|s| normalize(&s.email)).unwrap_or_default();
    let sent_by_me = !mine.is_empty() && picker.own.contains(&mine);

    if sent_by_me {
        let to = picker.take(&parties.to);
        let cc = if mode == ReplyMode::ReplyAll { picker.take(&parties.cc) } else { Vec::new() };
        if to.is_empty() && cc.is_empty() {
            if let Some(sender) = &parties.sender {
                return ReplyTargets { to: vec![sender.clone()], cc: Vec::new() };
            }
        }
        return ReplyTargets { to, cc };
    }

    let primary: Vec<Address> = if !parties.reply_to.is_empty() {
        parties.reply_to.clone()
    } else {
        parties.sender.clone().into_iter().collect()
    };
    let mut to = picker.take(&primary);
    if mode == ReplyMode::Reply {
        return ReplyTargets { to, cc: Vec::new() };
    }
    to.extend(picker.take(&parties.to));
    let cc = picker.take(&parties.cc);
    ReplyTargets { to, cc }
}

/// Which of my aliases this message was addressed to, so the reply is sent from that one.
/// To, then Cc, then Bcc, then the sender: the first address that is mine wins.
pub fn pick_from_alias(parties: &Parties, aliases: &[String]) -> Option<String> {
    if aliases.is_empty() {
        return None;
    }
    let mut candidates: Vec<&Address> = Vec::new();
    candidates.extend(parties.to.iter());
    candidates.extend(parties.cc.iter());
    candidates.extend(parties.bcc.iter());
    if let Some(sender) = &parties.sender {
        candidates.push(sender);
    }
    for candidate in candidates {
        if let Some(hit) = aliases.iter().find(|a| normalize(a) == normalize(&candidate.email)) {
            return Some(hit.clone());
        }
    }
    None
}

/// True when reply-all would address nobody but the original sender.
pub fn can_reply_all(parties: &Parties, mode: ReplyMode, own: &[String]) -> bool {
    reply_recipients(parties, mode, own).total() > 1
}

const BULK_LOCAL_WORDS: [&[&str]; 12] = [
    &["no", "reply"],
    &["do", "not", "reply"],
    &["mailer", "daemon"],
    &["bounce"],
    &["bounces"],
    &["notification"],
    &["notifications"],
    &["notify"],
    &["newsletter"],
    &["news"],
    &["marketing"],
    &["automated"],
];

const BULK_LOCAL_ALONE: [&str; 3] = ["alert", "alerts", "postmaster"];

const BULK_DOMAINS: [&str; 12] = [
    "mailer",
    "mailers",
    "bounce",
    "bounces",
    "newsletter",
    "newsletters",
    "notification",
    "notifications",
    "mkt",
    "marketing",
    "campaign",
    "campaigns",
];

fn followed_by_boundary(text: &str) -> bool {
    text.is_empty()
        || matches!(text.chars().next(), Some('-') | Some('_') | Some('.') | Some('+'))
}

fn strip_separator(tail: &str) -> &str {
    match tail.chars().next() {
        Some(c @ ('-' | '_' | '.')) => &tail[c.len_utf8()..],
        _ => tail,
    }
}

fn local_is_unattended(local: &str) -> bool {
    for word in BULK_LOCAL_ALONE {
        if let Some(rest) = strip_prefix_ci(local, word) {
            if followed_by_boundary(rest) {
                return true;
            }
        }
    }
    BULK_LOCAL_WORDS.iter().any(|segments| matches_segments(local, segments))
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    if text.len() >= prefix.len() && text[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&text[prefix.len()..])
    } else {
        None
    }
}

/// Joins `segments` with at most one `-`, `_` or `.` between them, then requires a boundary.
fn matches_segments(local: &str, segments: &[&str]) -> bool {
    let mut rest = local;
    for (index, segment) in segments.iter().enumerate() {
        match strip_prefix_ci(rest, segment) {
            None => return false,
            Some(tail) => {
                let last = index + 1 == segments.len();
                if last {
                    return followed_by_boundary(tail);
                }
                rest = strip_separator(tail);
            }
        }
    }
    false
}

/// True for an address that looks like unattended bulk mail, so the reader can warn before a
/// reply goes nowhere.
pub fn is_likely_no_reply(email: &str) -> bool {
    let normalized = normalize(email);
    let at = match normalized.find('@') {
        Some(index) => index,
        None => return false,
    };
    let (local, domain) = (&normalized[..at], &normalized[at + 1..]);
    if local.is_empty() || domain.is_empty() {
        return false;
    }
    if local_is_unattended(local) {
        return true;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    labels.len() >= 3 && BULK_DOMAINS.contains(&labels[labels.len() - 3])
}

fn quote_lines(body: &str) -> String {
    body.lines()
        .map(|line| {
            if line.is_empty() {
                ">".to_string()
            } else {
                format!("> {}", line)
            }
        })
        .collect::<Vec<String>>()
        .join("\n")
}

/// The plain-text block appended under a reply.
pub fn quoted_reply(sent_on: &str, sender: Option<&Address>, body: &str) -> String {
    let who = match sender {
        Some(address) if !address.email.is_empty() => address.display(),
        _ => "Unknown sender".to_string(),
    };
    format!("On {}, {} wrote:\n\n{}", sent_on, who, quote_lines(body))
}

/// The plain-text block appended under a forward, with the original headers.
pub fn quoted_forward(
    sent_on: &str,
    sender: Option<&Address>,
    subject: &str,
    to: &[Address],
    cc: &[Address],
    body: &str,
) -> String {
    let join = |list: &[Address]| {
        list.iter().map(Address::display).collect::<Vec<String>>().join(", ")
    };
    let mut lines = vec![
        "---------- Forwarded message ---------".to_string(),
        format!(
            "From: {}",
            match sender {
                Some(address) if !address.email.is_empty() => address.display(),
                _ => "Unknown sender".to_string(),
            }
        ),
        format!("Date: {}", sent_on),
        format!("Subject: {}", if subject.trim().is_empty() { "(no subject)" } else { subject }),
        format!("To: {}", join(to)),
    ];
    if !cc.is_empty() {
        lines.push(format!("Cc: {}", join(cc)));
    }
    format!("{}\n\n{}", lines.join("\n"), quote_lines(body))
}

/// One message in a thread, as far as draft placement is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadEntry {
    pub id: String,
    pub rfc_message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub subject: String,
    pub is_draft: bool,
}

/// Compares Message-IDs loosely: no angle brackets, no case.
pub fn bare_message_id(id: Option<&str>) -> String {
    let trimmed = id.unwrap_or("").trim().trim_start_matches('<').trim_end_matches('>');
    trimmed.to_ascii_lowercase()
}

/// Which existing draft a new reply should resume.
///
/// A draft that explicitly answers the chosen message wins. Otherwise only a reply to the
/// newest message resumes a legacy draft that never recorded what it answered, and never one
/// that plainly answers a different message. A forward resumes forwards only.
pub fn pick_resumable_draft<'a>(
    entries: &'a [ThreadEntry],
    answer: &ThreadEntry,
    mode: ReplyMode,
    answering_latest: bool,
) -> Option<&'a ThreadEntry> {
    let wants_forward = mode == ReplyMode::Forward;
    let drafts: Vec<&ThreadEntry> = entries
        .iter()
        .filter(|entry| {
            entry.is_draft && starts_with_forward_prefix(&entry.subject) == wants_forward
        })
        .collect();
    if drafts.is_empty() {
        return None;
    }

    let target = bare_message_id(answer.rfc_message_id.as_deref());
    if !target.is_empty() {
        if let Some(exact) = drafts
            .iter()
            .rev()
            .find(|d| bare_message_id(d.in_reply_to.as_deref()) == target)
            .copied()
        {
            return Some(exact);
        }
    }
    if !answering_latest {
        return None;
    }

    let others: HashSet<String> = entries
        .iter()
        .filter(|m| !m.is_draft && m.id != answer.id)
        .map(|m| bare_message_id(m.rfc_message_id.as_deref()))
        .filter(|id| !id.is_empty())
        .collect();
    drafts
        .iter()
        .rev()
        .find(|d| match d.in_reply_to.as_deref() {
            Some(id) if !id.trim().is_empty() => !others.contains(&bare_message_id(Some(id))),
            _ => true,
        })
        .copied()
}

/// Places each draft under the message it answers, or after the newest message when that is
/// unknown. Draft order within an anchor is kept.
pub fn anchor_drafts(
    messages: &[ThreadEntry],
    drafts: &[ThreadEntry],
) -> BTreeMap<String, Vec<String>> {
    let mut by_message_id: BTreeMap<String, String> = BTreeMap::new();
    for message in messages {
        let key = bare_message_id(message.rfc_message_id.as_deref());
        if !key.is_empty() {
            by_message_id.insert(key, message.id.clone());
        }
    }
    let last = messages.last().map(|m| m.id.clone());
    let mut anchored: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for draft in drafts {
        let anchor = match bare_message_id(draft.in_reply_to.as_deref()) {
            key if !key.is_empty() => by_message_id.get(&key).cloned(),
            _ => None,
        }
        .or_else(|| last.clone());
        if let Some(anchor) = anchor {
            anchored.entry(anchor).or_default().push(draft.id.clone());
        }
    }
    anchored
}

/// Which composer an existing draft was written with.
pub fn mode_for_draft(subject: &str, to_count: usize, cc_count: usize) -> ReplyMode {
    if starts_with_forward_prefix(subject) {
        ReplyMode::Forward
    } else if to_count + cc_count > 1 {
        ReplyMode::ReplyAll
    } else {
        ReplyMode::Reply
    }
}

/// Reads a mode as a caller spells it, so a link or a saved screen can name one. Anything else
/// is refused rather than guessed at.
pub fn is_reply_mode(mode: &str) -> Option<ReplyMode> {
    match mode {
        "reply" => Some(ReplyMode::Reply),
        "replyAll" => Some(ReplyMode::ReplyAll),
        "forward" => Some(ReplyMode::Forward),
        _ => None,
    }
}

const FORWARD_MARK: &str = "---------- Forwarded message ---------";

/// Splits a draft into what the user wrote and the original quoted under it. A draft left by
/// another client already carries its quote, and this screen appends one of its own when the
/// message goes out, so the stored copy has to come apart again.
pub fn split_quoted(body: &str) -> (String, Option<String>) {
    if let Some(index) = body.find(FORWARD_MARK) {
        return (body[..index].trim_end().to_string(), Some(body[index..].to_string()));
    }
    let lines: Vec<&str> = body.lines().collect();
    for (number, line) in lines.iter().enumerate() {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("on ") && lower.ends_with("wrote:") {
            let taken = |range: std::ops::Range<usize>| {
                range.map(|index| lines[index]).collect::<Vec<&str>>().join("\n")
            };
            return (taken(0..number).trim_end().to_string(), Some(taken(number..lines.len())));
        }
    }
    (body.to_string(), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "me@example.com";
    const ALIAS: &str = "me+work@example.com";

    fn address(email: &str) -> Address {
        Address::email_only(email.to_string())
    }

    fn emails(list: &[Address]) -> Vec<String> {
        list.iter().map(|a| a.email.clone()).collect()
    }

    fn entry(id: &str) -> ThreadEntry {
        ThreadEntry {
            id: id.to_string(),
            rfc_message_id: Some(format!("<{}@x>", id)),
            in_reply_to: None,
            subject: "Re: Hi".to_string(),
            is_draft: false,
        }
    }

    fn base_parties() -> Parties {
        Parties {
            sender: Some(Address::named("Ann", "ann@x.com")),
            to: vec![address(ME), address("bob@x.com")],
            cc: vec![address("Carl@x.com"), address("ME@example.com")],
            bcc: Vec::new(),
            reply_to: Vec::new(),
        }
    }

    #[test]
    fn a_reply_never_stacks_re() {
        assert_eq!(subject_for("Hello", ReplyMode::Reply), "Re: Hello");
        assert_eq!(subject_for("Re: Hello", ReplyMode::Reply), "Re: Hello");
        assert_eq!(subject_for("RE: Hello", ReplyMode::ReplyAll), "Re: Hello");
        assert_eq!(subject_for("re:Hello", ReplyMode::Reply), "Re: Hello");
    }

    #[test]
    fn a_reply_keeps_a_forward_prefix_it_was_handed() {
        assert_eq!(subject_for("Fwd: Hi", ReplyMode::Reply), "Re: Fwd: Hi");
    }

    #[test]
    fn a_reply_understands_the_local_prefixes_and_counters() {
        assert_eq!(subject_for("AW: Hi", ReplyMode::Reply), "Re: Hi");
        assert_eq!(subject_for("RE[2]: Hi", ReplyMode::Reply), "Re: Hi");
        assert_eq!(subject_for("Resume now", ReplyMode::Reply), "Re: Resume now");
    }

    #[test]
    fn a_forward_carries_exactly_one_fwd() {
        assert_eq!(subject_for("Fwd: Re: Hello", ReplyMode::Forward), "Fwd: Hello");
        assert_eq!(subject_for("FW: Hello", ReplyMode::Forward), "Fwd: Hello");
        assert_eq!(subject_for("Fwd: Fwd: Hi", ReplyMode::Forward), "Fwd: Hi");
        assert_eq!(strip_subject_prefixes("RE: Fwd: re: Hello"), "Hello");
    }

    #[test]
    fn an_answered_message_without_a_subject_still_reads_as_a_reply() {
        assert_eq!(subject_for("", ReplyMode::Reply), "Re:");
        assert_eq!(subject_for("   ", ReplyMode::Forward), "Fwd:");
    }

    #[test]
    fn a_reply_goes_to_the_sender_only() {
        let targets = reply_recipients(&base_parties(), ReplyMode::Reply, &[ME.into()]);
        assert_eq!(emails(&targets.to), vec!["ann@x.com"]);
        assert!(targets.cc.is_empty());
    }

    #[test]
    fn reply_to_wins_over_the_sender() {
        let mut parties = base_parties();
        parties.reply_to = vec![Address::named("List", "list@x.com")];
        let targets = reply_recipients(&parties, ReplyMode::Reply, &[ME.into()]);
        assert_eq!(emails(&targets.to), vec!["list@x.com"]);
    }

    #[test]
    fn reply_all_drops_every_own_address_and_never_repeats_one() {
        let mut parties = base_parties();
        parties.to.push(address(ALIAS));
        parties.to.push(address("ANN@x.com"));
        let targets = reply_recipients(&parties, ReplyMode::ReplyAll, &[ME.into(), ALIAS.into()]);
        assert_eq!(emails(&targets.to), vec!["ann@x.com", "bob@x.com"]);
        assert_eq!(emails(&targets.cc), vec!["Carl@x.com"]);
    }

    #[test]
    fn a_reply_all_never_copies_the_blind_recipients() {
        let mut parties = base_parties();
        parties.bcc = vec![address("hidden@x.com")];
        let targets = reply_recipients(&parties, ReplyMode::ReplyAll, &[ME.into()]);
        assert!(!emails(&targets.to).contains(&"hidden@x.com".to_string()));
        assert!(!emails(&targets.cc).contains(&"hidden@x.com".to_string()));
    }

    #[test]
    fn following_up_something_i_sent_goes_to_its_recipients() {
        let parties = Parties {
            sender: Some(address(ME)),
            to: vec![address("bob@x.com")],
            cc: vec![address("carl@x.com")],
            bcc: Vec::new(),
            reply_to: Vec::new(),
        };
        let targets = reply_recipients(&parties, ReplyMode::Reply, &[ME.into()]);
        assert_eq!(emails(&targets.to), vec!["bob@x.com"]);
        assert!(targets.cc.is_empty());
    }

    #[test]
    fn a_note_to_myself_replies_to_myself() {
        let parties = Parties {
            sender: Some(address(ME)),
            to: vec![address(ME)],
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: Vec::new(),
        };
        let targets = reply_recipients(&parties, ReplyMode::Reply, &[ME.into()]);
        assert_eq!(emails(&targets.to), vec![ME]);
    }

    #[test]
    fn a_forward_starts_with_nobody_in_mind() {
        let targets = reply_recipients(&base_parties(), ReplyMode::Forward, &[ME.into()]);
        assert!(targets.to.is_empty() && targets.cc.is_empty());
    }

    #[test]
    fn reply_all_is_offered_only_when_more_than_one_person_is_left() {
        assert!(!can_reply_all(
            &base_parties(),
            ReplyMode::ReplyAll,
            &[ME.into(), "Carl@x.com".into()]
        ));
        assert!(can_reply_all(&base_parties(), ReplyMode::ReplyAll, &[ME.into()]));
    }

    #[test]
    fn the_reply_is_sent_from_the_alias_the_message_addressed() {
        let parties = Parties {
            sender: Some(address("ann@x.com")),
            to: vec![address("ME+WORK@example.com")],
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: Vec::new(),
        };
        assert_eq!(pick_from_alias(&parties, &[ME.into(), ALIAS.into()]).as_deref(), Some(ALIAS));
        assert_eq!(pick_from_alias(&parties, &[]), None);
    }

    #[test]
    fn a_message_i_sent_replies_from_the_alias_i_used() {
        let parties = Parties {
            sender: Some(address(ALIAS)),
            to: vec![address("bob@x.com")],
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: Vec::new(),
        };
        assert_eq!(pick_from_alias(&parties, &[ME.into(), ALIAS.into()]).as_deref(), Some(ALIAS));
    }

    #[test]
    fn bulk_senders_are_flagged_as_unattended() {
        assert!(is_likely_no_reply("contact@mailer.humblebundle.com"));
        assert!(is_likely_no_reply("no-reply@github.com"));
        assert!(is_likely_no_reply("noreply@x.com"));
        assert!(is_likely_no_reply("notifications@github.com"));
        assert!(is_likely_no_reply("bounce+tag@news.example.org"));
    }

    #[test]
    fn a_real_person_is_not_flagged() {
        assert!(!is_likely_no_reply("ann@x.com"));
        assert!(!is_likely_no_reply("student@mail.utoronto.ca"));
        assert!(!is_likely_no_reply("newspaperclub@x.com"));
        assert!(!is_likely_no_reply("not-an-email"));
    }

    #[test]
    fn a_quoted_reply_attributes_the_original_and_stays_plain_text() {
        let quote = quoted_reply(
            "Mon 1 Jan",
            Some(&Address::named("Ann <script>", "ann@x.com")),
            "first line\n\nsecond",
        );
        assert!(quote.starts_with("On Mon 1 Jan, Ann <script> <ann@x.com> wrote:"));
        assert!(quote.contains("> first line"));
        assert!(quote.contains("> second"));
        assert!(!quote.contains("blockquote"));
    }

    #[test]
    fn a_quoted_reply_without_a_sender_says_unknown() {
        assert!(quoted_reply("Mon 1", None, "body").contains("Unknown sender wrote:"));
    }

    #[test]
    fn a_forwarded_block_lists_the_original_headers() {
        let quote = quoted_forward(
            "Mon 1",
            Some(&address("ann@x.com")),
            "",
            &[Address::named("Bob", "bob@x.com")],
            &[],
            "b",
        );
        assert!(quote.contains("---------- Forwarded message ---------"));
        assert!(quote.contains("Subject: (no subject)"));
        assert!(quote.contains("To: Bob <bob@x.com>"));
        assert!(!quote.contains("Cc:"));
    }

    #[test]
    fn a_forwarded_block_adds_cc_only_when_there_was_one() {
        let quote = quoted_forward(
            "Mon 1",
            Some(&address("ann@x.com")),
            "Hi",
            &[],
            &[address("carl@x.com")],
            "b",
        );
        assert!(quote.contains("Cc: carl@x.com"));
    }

    #[test]
    fn the_composer_mode_is_read_back_from_an_existing_draft() {
        assert_eq!(mode_for_draft("Fwd: x", 0, 0), ReplyMode::Forward);
        assert_eq!(mode_for_draft("Re: x", 1, 0), ReplyMode::Reply);
        assert_eq!(mode_for_draft("Re: x", 1, 1), ReplyMode::ReplyAll);
    }

    #[test]
    fn a_resumable_draft_prefers_the_one_answering_the_chosen_message() {
        let a = entry("a");
        let b = entry("b");
        let d1 = ThreadEntry { is_draft: true, in_reply_to: Some("<a@x>".into()), ..entry("d1") };
        let d2 = ThreadEntry { is_draft: true, in_reply_to: Some("<b@x>".into()), ..entry("d2") };
        let entries = vec![a.clone(), b.clone(), d1, d2];
        assert_eq!(
            pick_resumable_draft(&entries, &a, ReplyMode::Reply, false).map(|d| d.id.clone()),
            Some("d1".to_string())
        );
        assert_eq!(
            pick_resumable_draft(&entries, &b, ReplyMode::Reply, true).map(|d| d.id.clone()),
            Some("d2".to_string())
        );
    }

    #[test]
    fn a_legacy_draft_resumes_only_while_answering_the_newest_message() {
        let a = entry("a");
        let b = entry("b");
        let draft = ThreadEntry { is_draft: true, in_reply_to: None, ..entry("d") };
        let entries = vec![a.clone(), b.clone(), draft];
        assert_eq!(
            pick_resumable_draft(&entries, &b, ReplyMode::Reply, true).map(|d| d.id.clone()),
            Some("d".to_string())
        );
        assert!(pick_resumable_draft(&entries, &a, ReplyMode::Reply, false).is_none());
    }

    #[test]
    fn a_draft_answering_a_different_message_is_not_resumed() {
        let a = entry("a");
        let b = entry("b");
        let draft = ThreadEntry { is_draft: true, in_reply_to: Some("<a@x>".into()), ..entry("d") };
        assert!(pick_resumable_draft(&[a, b, draft], &b, ReplyMode::Reply, true).is_none());
    }

    #[test]
    fn a_forward_never_resumes_a_reply_draft() {
        let a = entry("a");
        let forward = ThreadEntry {
            is_draft: true,
            subject: "Fwd: Hi".to_string(),
            ..entry("f")
        };
        assert!(pick_resumable_draft(&[a.clone(), forward.clone()], &a, ReplyMode::Reply, true)
            .is_none());
        assert_eq!(
            pick_resumable_draft(&[a, forward], &a, ReplyMode::Forward, true).map(|d| d.id.clone()),
            Some("f".to_string())
        );
    }

    #[test]
    fn drafts_are_placed_under_the_message_they_answer() {
        let a = entry("a");
        let b = entry("b");
        let d1 = ThreadEntry {
            id: "d1".into(),
            rfc_message_id: None,
            in_reply_to: Some("a@x".into()),
            subject: String::new(),
            is_draft: true,
        };
        let d2 = ThreadEntry {
            id: "d2".into(),
            rfc_message_id: None,
            in_reply_to: None,
            subject: String::new(),
            is_draft: true,
        };
        let d3 = ThreadEntry {
            id: "d3".into(),
            rfc_message_id: None,
            in_reply_to: Some("<gone@x>".into()),
            subject: String::new(),
            is_draft: true,
        };
        let anchored = anchor_drafts(&[a, b], &[d1, d2, d3]);
        assert_eq!(anchored.get("a"), Some(&vec!["d1".to_string()]));
        assert_eq!(anchored.get("b"), Some(&vec!["d2".to_string(), "d3".to_string()]));
    }

    #[test]
    fn a_draft_in_an_empty_thread_is_not_shown_anywhere() {
        let draft = ThreadEntry { id: "d".into(), rfc_message_id: None, in_reply_to: None, subject: String::new(), is_draft: true };
        assert!(anchor_drafts(&[], &[draft]).is_empty());
    }

    #[test]
    fn only_a_spelled_mode_is_accepted() {
        assert_eq!(is_reply_mode("reply"), Some(ReplyMode::Reply));
        assert_eq!(is_reply_mode("replyAll"), Some(ReplyMode::ReplyAll));
        assert_eq!(is_reply_mode("forward"), Some(ReplyMode::Forward));
        assert_eq!(is_reply_mode("Forward"), None);
        assert_eq!(is_reply_mode(""), None);
    }

    #[test]
    fn a_quote_written_elsewhere_comes_off_the_draft_text() {
        let reply = "my answer\n\nOn Mon 1, Ann &lt;ann@x.com&gt; wrote:\n\n> the original";
        let (written, quoted) = split_quoted(reply);
        assert_eq!(written, "my answer");
        assert_eq!(quoted, Some("On Mon 1, Ann &lt;ann@x.com&gt; wrote:\n\n> the original".into()));

        let forward = "notes\n\n---------- Forwarded message ---------\nFrom: ann@x.com\n\n> old";
        let (written, quoted) = split_quoted(forward);
        assert_eq!(written, "notes");
        assert!(quoted.unwrap().starts_with(FORWARD_MARK));
    }

    #[test]
    fn text_that_only_looks_like_a_quote_stays_where_it_is() {
        let plain = "On Monday we ship.\n\nLet me know.";
        assert_eq!(split_quoted(plain), (plain.to_string(), None));
    }
}
