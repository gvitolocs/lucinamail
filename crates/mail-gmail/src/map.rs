//! Gmail payloads onto the frozen C01 shapes.
//!
//! Nothing here sanitizes. The HTML that arrives from Gmail is untrusted content and is
//! returned as [`RawMessage::raw_html`] for C05 to reduce; the domain field is named
//! `sanitized_html`, so this crate leaves it `None` rather than claiming work it has not done.

use chrono::{DateTime, Utc};
use mail_core::{
    AccountId, AttachmentMeta, FolderKind, MailError, Message, MessageBody, MessageKey,
    MessageSummary, ThreadKey,
};

use crate::codec::decode_base64url_text;
use crate::json::Json;

/// Standing in for the `payload` member Gmail omits on `format=metadata` reads.
const ABSENT: Json = Json::Null;

/// How deep a MIME tree is walked, matching the recursion cap C05 agrees to.
const MAX_MIME_DEPTH: usize = 8;

/// The system labels that name a place in the mailbox, in the order a message's folder is
/// decided. `UNREAD` is one of the seven labels C04 lists but it is a flag rather than a
/// place, so it is last: it reads as the inbox view and the per-message truth lives on
/// [`MessageSummary::unread`].
const FOLDER_PRIORITY: [(&str, FolderKind); 6] = [
    ("TRASH", FolderKind::Trash),
    ("SPAM", FolderKind::Spam),
    ("DRAFT", FolderKind::Drafts),
    ("SENT", FolderKind::Sent),
    ("INBOX", FolderKind::Inbox),
    ("STARRED", FolderKind::Starred),
];

/// The seven labels C04 requires, mapped onto a domain folder kind.
pub fn folder_kind_for_label(label_id: &str) -> Option<FolderKind> {
    match label_id {
        "INBOX" => Some(FolderKind::Inbox),
        "STARRED" => Some(FolderKind::Starred),
        "UNREAD" => Some(FolderKind::Inbox),
        "SENT" => Some(FolderKind::Sent),
        "DRAFT" => Some(FolderKind::Drafts),
        "TRASH" => Some(FolderKind::Trash),
        "SPAM" => Some(FolderKind::Spam),
        _ => None,
    }
}

/// The label a folder kind is stored under. `Archive` has none: in Gmail, archive is the
/// absence of `INBOX`. `Snoozed` is a user label Gmail creates, not a system id.
pub fn label_id_for_kind(kind: FolderKind) -> Option<&'static str> {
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

/// Labels Gmail owns, as opposed to labels the user made.
pub fn is_system_label(label_id: &str) -> bool {
    matches!(
        label_id,
        "INBOX"
            | "TRASH"
            | "SPAM"
            | "DRAFT"
            | "SENT"
            | "STARRED"
            | "UNREAD"
            | "IMPORTANT"
            | "CATEGORY_PERSONAL"
            | "CATEGORY_SOCIAL"
            | "CATEGORY_UPDATES"
            | "CATEGORY_FORUMS"
            | "CATEGORY_PROMOTIONS"
            | "MUTED"
    )
}

/// The single folder a message is filed under, most specific first.
pub fn folder_for_label_ids(label_ids: &[String]) -> FolderKind {
    for (label, kind) in FOLDER_PRIORITY {
        if label_ids.iter().any(|have| have == label) {
            return kind;
        }
    }
    if label_ids.iter().any(|have| have == "UNREAD") {
        return FolderKind::Inbox;
    }
    FolderKind::Archive
}

/// One `labelIds` array, kept as strings because Gmail ids are opaque.
pub(crate) fn label_ids(message: &Json) -> Vec<String> {
    message
        .array_of("labelIds")
        .iter()
        .filter_map(|label| label.as_text().map(str::to_string))
        .collect()
}

pub(crate) fn header<'a>(container: &'a Json, name: &str) -> Option<&'a str> {
    container
        .array_of("headers")
        .iter()
        .find(|entry| {
            entry
                .string("name")
                .is_some_and(|have| have.eq_ignore_ascii_case(name))
        })
        .and_then(|entry| entry.string("value"))
}

/// Gmail repeats `To`, `Cc` and `Received`, so every value is wanted, not just the first.
pub(crate) fn headers_of<'a>(container: &'a Json, name: &str) -> Vec<&'a str> {
    container
        .array_of("headers")
        .iter()
        .filter(|entry| {
            entry
                .string("name")
                .is_some_and(|have| have.eq_ignore_ascii_case(name))
        })
        .filter_map(|entry| entry.string("value"))
        .collect()
}

/// Splits `Display Name <a@b>` into its two halves, and accepts a bare address.
pub fn split_address(value: &str) -> (String, String) {
    let value = value.trim();
    let open = value.rfind('<');
    let close = value.rfind('>');
    match (open, close) {
        (Some(open), Some(close)) if close > open => {
            let email = value[open + 1..close].trim().to_string();
            let name = value[..open].trim().trim_matches('"').trim().to_string();
            (name, email)
        }
        _ => (String::new(), value.trim_matches(',').trim().to_string()),
    }
}

/// Walks the MIME tree depth-first, the order Gmail delivers parts in.
fn visit_parts<F>(parts: &[Json], depth: usize, visit: &mut F)
where
    F: FnMut(&Json, usize),
{
    if depth > MAX_MIME_DEPTH {
        return;
    }
    for part in parts {
        visit(part, depth);
        visit_parts(part.array_of("parts"), depth + 1, visit);
    }
}

/// A part is an attachment when it has a file name and is not an inline `cid:` image.
fn is_attachment(part: &Json) -> bool {
    let named = part.string("filename").is_some_and(|name| !name.is_empty());
    let disposition = header(part, "content-disposition").unwrap_or_default();
    let inline = disposition.to_ascii_lowercase().contains("inline");
    let cid = header(part, "content-id").is_some();
    if named && (!inline || !cid) {
        return true;
    }
    named
        && part
            .field("body")
            .and_then(|body| body.string("attachmentId"))
            .is_some()
        && part.string("mimeType") == Some("message/rfc822")
}

fn inline_cid(part: &Json) -> Option<String> {
    header(part, "content-id")
        .map(|value| value.trim().trim_matches('<').trim_matches('>').to_string())
        .filter(|value| !value.is_empty())
}

/// Attachment metadata only; bytes are fetched on demand, never during a sync.
pub(crate) fn attachments(payload: &Json) -> Vec<AttachmentMeta> {
    let mut found: Vec<AttachmentMeta> = Vec::new();
    visit_parts(payload.array_of("parts"), 1, &mut |part, _| {
        if !is_attachment(part) {
            return;
        }
        let body = part.field("body").unwrap_or(&ABSENT);
        found.push(AttachmentMeta {
            id: body.string("attachmentId").unwrap_or_default().to_string(),
            filename: part.string("filename").unwrap_or_default().to_string(),
            mime: part
                .string("mimeType")
                .unwrap_or("application/octet-stream")
                .to_string(),
            size: body.field("size").and_then(Json::as_u64).unwrap_or(0),
            inline_cid: inline_cid(part),
        });
    });
    found.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.filename.cmp(&b.filename)));
    found
}

pub(crate) fn has_attachment(payload: &Json) -> bool {
    !attachments(payload).is_empty()
}

/// The first part of a mime type that carries data, including a single-part payload body.
fn part_text(payload: &Json, mime: &str) -> Option<String> {
    if payload.string("mimeType") == Some(mime) {
        if let Some(data) = payload
            .field("body")
            .and_then(|body| body.string("data"))
            .filter(|data| !data.is_empty())
        {
            return Some(decode_base64url_text(data));
        }
    }
    let mut found: Option<String> = None;
    visit_parts(payload.array_of("parts"), 1, &mut |part, _| {
        if found.is_some() {
            return;
        }
        let unnamed = part.string("filename").unwrap_or("").is_empty();
        if unnamed && part.string("mimeType") == Some(mime) {
            if let Some(data) = part
                .field("body")
                .and_then(|body| body.string("data"))
                .filter(|data| !data.is_empty())
            {
                found = Some(decode_base64url_text(data));
            }
        }
    });
    found
}

/// Gmail's `internalDate` is epoch milliseconds, delivered as a string.
pub(crate) fn internal_date(message: &Json, date_header: Option<&str>) -> DateTime<Utc> {
    if let Some(millis) = message
        .text_field("internalDate")
        .and_then(|raw| raw.trim().parse::<i64>().ok())
    {
        if let Some(instant) = DateTime::from_timestamp_millis(millis) {
            return instant;
        }
    }
    if let Some(value) = date_header {
        if let Ok(when) = DateTime::parse_from_rfc2822(value) {
            return when.with_timezone(&Utc);
        }
    }
    DateTime::from_timestamp_millis(0).unwrap_or_else(|| Utc::now())
}

pub(crate) fn summary(account: &AccountId, message: &Json) -> Result<MessageSummary, MailError> {
    let id = message
        .text_field("id")
        .ok_or_else(|| MailError::Other("gmail message has no id".to_string()))?
        .to_string();
    let thread_id = message
        .text_field("threadId")
        .unwrap_or(id.as_str())
        .to_string();
    let labels = label_ids(message);
    let payload = message.field("payload").unwrap_or(&ABSENT);

    // A mailbox forwarded through SimpleLogin names the real sender on its own header.
    let sender = header(payload, "X-SimpleLogin-Original-From")
        .or_else(|| header(payload, "From"))
        .unwrap_or_default();
    let (from_name, from_email) = split_address(sender);
    let subject = header(payload, "Subject")
        .unwrap_or_default()
        .trim()
        .to_string();
    let preview = message
        .string("snippet")
        .unwrap_or_default()
        .trim()
        .to_string();

    Ok(MessageSummary {
        key: MessageKey {
            account: account.clone(),
            remote_id: id,
        },
        thread: ThreadKey {
            account: account.clone(),
            remote_id: thread_id,
        },
        from_name,
        from_email,
        subject: if subject.is_empty() {
            "(no subject)".to_string()
        } else {
            subject
        },
        preview,
        internal_date: internal_date(message, header(payload, "Date")),
        unread: labels.iter().any(|label| label == "UNREAD"),
        starred: labels.iter().any(|label| label == "STARRED"),
        has_attachment: has_attachment(payload),
        folder: folder_for_label_ids(&labels),
    })
}

/// A message as Gmail delivered it, before any sanitizer has seen the HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMessage {
    pub message: Message,
    /// The HTML part exactly as decoded from base64url. Untrusted: never mount this.
    pub raw_html: Option<String>,
    /// The RFC `In-Reply-To` and `References` values, so C05 can thread a reply without
    /// re-parsing the payload.
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
}

pub(crate) fn full_message(account: &AccountId, message: &Json) -> Result<RawMessage, MailError> {
    let summary = summary(account, message)?;
    let payload = message.field("payload").unwrap_or(&ABSENT);
    let plain = part_text(payload, "text/plain").unwrap_or_default();
    let html = part_text(payload, "text/html");
    let rfc_message_id = header(payload, "Message-ID")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let in_reply_to = header(payload, "In-Reply-To")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let references = headers_of(payload, "References")
        .iter()
        .flat_map(|value| value.split_whitespace().map(str::to_string))
        .collect();

    Ok(RawMessage {
        message: Message {
            summary,
            body: MessageBody {
                plain,
                sanitized_html: None,
                attachments: attachments(payload),
            },
            rfc_message_id,
            label_ids: label_ids(message),
        },
        raw_html: html,
        in_reply_to,
        references,
    })
}

/// A `threads.get` body, whose messages are the conversation in order.
pub(crate) fn thread_messages(thread: &Json) -> &[Json] {
    thread.array_of("messages")
}

/// The newest non-draft message in a thread, which is what a list row shows.
pub(crate) fn thread_lead(thread: &Json) -> Option<Json> {
    let messages = thread.array_of("messages");
    messages
        .iter()
        .rev()
        .find(|message| !label_ids(message).iter().any(|label| label == "DRAFT"))
        .cloned()
        .or_else(|| messages.last().cloned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::encode_base64url;
    use crate::json::Json;
    use mail_core::AccountId;

    fn account() -> AccountId {
        AccountId::new("acct-1")
    }

    fn fixture(body: &str) -> Json {
        Json::parse(body).expect("fixture parses")
    }

    #[test]
    fn the_seven_system_labels_map_onto_folder_kinds() {
        assert_eq!(folder_kind_for_label("INBOX"), Some(FolderKind::Inbox));
        assert_eq!(folder_kind_for_label("STARRED"), Some(FolderKind::Starred));
        assert_eq!(folder_kind_for_label("UNREAD"), Some(FolderKind::Inbox));
        assert_eq!(folder_kind_for_label("SENT"), Some(FolderKind::Sent));
        assert_eq!(folder_kind_for_label("DRAFT"), Some(FolderKind::Drafts));
        assert_eq!(folder_kind_for_label("TRASH"), Some(FolderKind::Trash));
        assert_eq!(folder_kind_for_label("SPAM"), Some(FolderKind::Spam));
        assert_eq!(folder_kind_for_label("work"), None);
        assert_eq!(folder_kind_for_label("CATEGORY_UPDATES"), None);
    }

    #[test]
    fn other_labels_stay_labels_rather_than_becoming_folders() {
        assert_eq!(label_id_for_kind(FolderKind::Label), None);
        assert_eq!(label_id_for_kind(FolderKind::Archive), None);
        assert_eq!(label_id_for_kind(FolderKind::Inbox), Some("INBOX"));
        assert!(is_system_label("MUTED"));
        assert!(!is_system_label("Work"));
    }

    #[test]
    fn a_message_folder_is_the_strongest_label_present() {
        let trash_and_unread = vec!["TRASH".to_string(), "UNREAD".to_string()];
        assert_eq!(folder_for_label_ids(&trash_and_unread), FolderKind::Trash);
        let inbox_unread = vec!["INBOX".to_string(), "UNREAD".to_string()];
        assert_eq!(folder_for_label_ids(&inbox_unread), FolderKind::Inbox);
        let starred_only = vec!["STARRED".to_string()];
        assert_eq!(folder_for_label_ids(&starred_only), FolderKind::Starred);
        assert_eq!(folder_for_label_ids(&[]), FolderKind::Archive);
        assert_eq!(folder_for_label_ids(&["UNREAD".to_string()]), FolderKind::Inbox);
    }

    #[test]
    fn a_summary_keeps_the_account_in_both_keys_and_reads_ids_as_strings() {
        let json = fixture(
            r#"{"id":"18f2a9","threadId":"18f2a0","internalDate":"1767225600000","snippet":"hi",
                "labelIds":["INBOX","UNREAD"],
                "payload":{"headers":[{"name":"From","value":"Ada Lovelace <ada@example.com>"},
                                      {"name":"Subject","value":" Re: Q3 "}]}}"#,
        );
        let summary = summary(&account(), &json).expect("summary");
        assert_eq!(summary.key.remote_id, "18f2a9");
        assert_eq!(summary.key.account.as_str(), "acct-1");
        assert_eq!(summary.thread.account.as_str(), "acct-1");
        assert_eq!(summary.thread.remote_id, "18f2a0");
        assert_eq!(summary.from_name, "Ada Lovelace");
        assert_eq!(summary.from_email, "ada@example.com");
        assert_eq!(summary.subject, "Re: Q3");
        assert!(summary.unread);
        assert_eq!(summary.internal_date.timestamp_millis(), 1_767_225_600_000);
    }

    #[test]
    fn a_missing_subject_reads_as_no_subject_and_a_missing_id_is_an_error() {
        let json = fixture(r#"{"id":"m1","payload":{}}"#);
        let summary = summary(&account(), &json).expect("summary");
        assert_eq!(summary.subject, "(no subject)");
        assert_eq!(summary.folder, FolderKind::Archive);
        assert!(summary.preview.is_empty());
        assert!(summary.from_email.is_empty());

        let broken = fixture(r#"{"threadId":"t1"}"#);
        assert!(summary(&account(), &broken).is_err());
    }

    #[test]
    fn the_simplelogin_header_wins_over_from_because_it_names_the_real_sender() {
        let json = fixture(
            r#"{"id":"m1","payload":{"headers":[
                {"name":"From","value":"noreply@simplelogin.test"},
                {"name":"X-SimpleLogin-Original-From","value":"shop@vendor.test"}]}}"#,
        );
        let summary = summary(&account(), &json).expect("summary");
        assert_eq!(summary.from_email, "shop@vendor.test");
    }

    #[test]
    fn bare_and_quoted_addresses_split_without_losing_the_email() {
        assert_eq!(
            split_address("  \"Grace Hopper\" <grace@navy.mil> "),
            ("Grace Hopper".to_string(), "grace@navy.mil".to_string())
        );
        assert_eq!(
            split_address("someone@example.org"),
            (String::new(), "someone@example.org".to_string())
        );
        assert_eq!(split_address(""), (String::new(), String::new()));
    }

    #[test]
    fn a_date_header_is_used_when_internaldate_is_absent() {
        let json = fixture(
            r#"{"id":"m1","payload":{"headers":[{"name":"Date","value":"Wed, 21 Oct 2015 07:28:00 GMT"}]}}"#,
        );
        let summary = summary(&account(), &json).expect("summary");
        assert_eq!(summary.internal_date.timestamp_millis(), 1_445_412_480_000);
    }

    #[test]
    fn bodies_decode_from_base64url_and_keep_attachment_metadata_only() {
        let plain = encode_base64url(b"hello plain");
        let html = encode_base64url(b"<p>hello <b>html</b></p>");
        let json = fixture(&format!(
            r#"{{"id":"m1","payload":{{"mimeType":"multipart/alternative","parts":[
                {{"mimeType":"text/plain","body":{{"data":"{plain}"}}}},
                {{"mimeType":"text/html","body":{{"data":"{html}"}}}},
                {{"mimeType":"application/pdf","filename":"invoice.pdf","body":{{"attachmentId":"att1","size":2048}}}},
                {{"mimeType":"image/png","filename":"logo.png","body":{{"attachmentId":"att2","size":10}},"headers":[
                    {{"name":"Content-Disposition","value":"inline"}},
                    {{"name":"Content-ID","value":"<cid-42>"}}]}}
            ]}}}}"#
        ));
        let raw = full_message(&account(), &json).expect("message");
        assert_eq!(raw.message.body.plain, "hello plain");
        assert_eq!(
            raw.raw_html.as_deref(),
            Some("<p>hello <b>html</b></p>"),
            "html is handed to C05 instead of being trusted here"
        );
        assert_eq!(raw.message.body.sanitized_html, None);
        assert_eq!(raw.message.body.attachments.len(), 2);
        assert_eq!(raw.message.body.attachments[0].filename, "invoice.pdf");
        assert_eq!(raw.message.body.attachments[0].id, "att1");
        assert_eq!(raw.message.body.attachments[0].size, 2048);
        assert_eq!(raw.message.body.attachments[0].inline_cid, None);
        assert_eq!(
            raw.message.body.attachments[1].inline_cid.as_deref(),
            Some("cid-42")
        );
        assert!(raw.message.summary.has_attachment);
    }

    #[test]
    fn a_single_part_message_reads_its_body_from_the_payload_itself() {
        let data = encode_base64url(b"only text");
        let json = fixture(&format!(
            r#"{{"id":"m1","payload":{{"mimeType":"text/plain","body":{{"data":"{data}"}}}}}}"#
        ));
        let raw = full_message(&account(), &json).expect("message");
        assert_eq!(raw.message.body.plain, "only text");
        assert!(raw.message.body.attachments.is_empty());
    }

    #[test]
    fn message_id_and_reply_headers_are_read_not_invented() {
        let json = fixture(
            r#"{"id":"m1","payload":{"headers":[
                {"name":"Message-ID","value":"<abc@mail.google.com>"},
                {"name":"In-Reply-To","value":"<parent@x.test>"},
                {"name":"References","value":"<root@x.test> <parent@x.test>"}]}}"#,
        );
        let raw = full_message(&account(), &json).expect("message");
        assert_eq!(raw.message.rfc_message_id.as_deref(), Some("<abc@mail.google.com>"));
        assert_eq!(raw.in_reply_to.as_deref(), Some("<parent@x.test>"));
        assert_eq!(
            raw.references,
            vec!["<root@x.test>".to_string(), "<parent@x.test>".to_string()]
        );
    }

    #[test]
    fn a_part_tree_nested_past_the_cap_yields_no_attachments() {
        let mut inner =
            r#"{"mimeType":"application/octet-stream","filename":"deep.bin","body":{"attachmentId":"a","size":1}}"#
                .to_string();
        for _ in 0..12 {
            inner = format!(r#"{{"mimeType":"multipart/mixed","parts":[{inner}]}}"#);
        }
        let payload = fixture(&format!(r#"{{"parts":[{inner}]}}"#));
        assert!(
            attachments(&payload).is_empty(),
            "recursion stops at the documented depth instead of running away"
        );
    }

    #[test]
    fn a_thread_leads_with_its_newest_non_draft_message() {
        let thread = fixture(
            r#"{"messages":[
                {"id":"m1","labelIds":["INBOX"]},
                {"id":"m2","labelIds":["INBOX"]},
                {"id":"m3","labelIds":["DRAFT"]}]}"#,
        );
        assert_eq!(thread_lead(&thread).and_then(|m| m.string("id")), Some("m2"));
        assert_eq!(thread_messages(&thread).len(), 3);
    }
}
