//! Building the RFC 822 bytes Gmail uploads.
//!
//! C05 owns rich MIME — HTML parts, attachments, sanitizing. This crate only needs enough of
//! a message to satisfy [`MailProvider::send_message`] and `save_draft`, so it writes a
//! single-part `text/plain` message with the headers the domain carries. Every header value
//! is put through [`sanitize_header`] first: a subject is attacker-controlled text, and an
//! embedded CRLF would add a header the user never wrote.

use mail_core::Draft;

use crate::codec::{encode_base64_std_lines, encode_base64url};

/// Longest body line MIME asks for.
const BODY_LINE_LEN: usize = 76;

/// Longest encoded word RFC 2047 allows.
const ENCODED_WORD_MAX: usize = 75;

/// A header value with any line break removed, so text cannot start a new header.
pub fn sanitize_header(value: &str) -> String {
    value
        .chars()
        .filter(|ch| *ch != '\r' && *ch != '\n' && *ch != '\0')
        .collect::<String>()
        .trim()
        .to_string()
}

/// Wraps a bare message id in angle brackets, leaving an already-wrapped one alone.
pub fn as_message_id(value: &str) -> String {
    let value = sanitize_header(value);
    if value.is_empty() {
        return String::new();
    }
    if value.starts_with('<') && value.ends_with('>') {
        value
    } else {
        format!("<{}>", value.replace(['<', '>'], ""))
    }
}

/// A whitespace-separated list of message ids, normalized to `<a> <b>`.
pub fn as_message_id_list(value: &str) -> String {
    value
        .split_whitespace()
        .map(as_message_id)
        .filter(|value| !value.is_empty())
        .collect::<Vec<String>>()
        .join(" ")
}

/// Addresses joined for a header, each one cleaned of line breaks.
pub fn address_list(addresses: &[String]) -> String {
    addresses
        .iter()
        .map(|value| sanitize_header(value))
        .filter(|value| !value.is_empty())
        .collect::<Vec<String>>()
        .join(", ")
}

/// A subject, word-encoded as `=?UTF-8?B?...?=` when it is not plain ASCII.
pub fn encode_subject(value: &str) -> String {
    let value = sanitize_header(value);
    if value.is_empty() {
        return String::new();
    }
    if value.is_ascii() {
        return value;
    }
    let mut words: Vec<String> = Vec::new();
    for word in value.split_whitespace() {
        if word.is_ascii() {
            words.push(word.to_string());
            continue;
        }
        for chunk in split_within_budget(word) {
            words.push(format!("=?UTF-8?B?{}?=", encode_base64_std_lines(chunk.as_bytes(), 0)));
        }
    }
    words.join(" ")
}

/// Cuts a word so that each encoded word stays inside the RFC 2047 length limit, at a
/// character boundary rather than in the middle of a code point.
fn split_within_budget(word: &str) -> Vec<&str> {
    // 4 source bytes become 56 base64 characters, and the wrapper costs 15, so a chunk of
    // 44 bytes stays comfortably under 75 characters.
    const BUDGET: usize = 44;
    let mut chunks: Vec<&str> = Vec::new();
    let mut start = 0usize;
    for (offset, ch) in word.char_indices() {
        let width = ch.len_utf8();
        if offset - start + width > BUDGET {
            chunks.push(&word[start..offset]);
            start = offset;
        }
    }
    if start < word.len() {
        chunks.push(&word[start..]);
    }
    if chunks.is_empty() {
        chunks.push(word);
    }
    chunks
}

/// The literal RFC 822 message, CRLF terminated, ready to upload.
pub fn rfc822(input: &Rfc822) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("Date: {}", sanitize_header(&input.date)));
    if input.sender_name.trim().is_empty() {
        lines.push(format!("From: {}", sanitize_header(&input.from)));
    } else {
        lines.push(format!(
            "From: {} <{}>",
            encode_subject(input.sender_name.trim()),
            sanitize_header(&input.from)
        ));
    }
    lines.push(format!("To: {}", address_list(&input.draft.to)));
    if !input.draft.cc.is_empty() {
        lines.push(format!("Cc: {}", address_list(&input.draft.cc)));
    }
    if !input.draft.bcc.is_empty() {
        lines.push(format!("Bcc: {}", address_list(&input.draft.bcc)));
    }
    lines.push(format!("Subject: {}", encode_subject(&input.draft.subject)));
    let message_id = as_message_id(&input.message_id);
    if !message_id.is_empty() {
        lines.push(format!("Message-ID: {message_id}"));
    }
    if let Some(value) = input.draft.in_reply_to.as_deref() {
        let value = as_message_id(value);
        if !value.is_empty() {
            lines.push(format!("In-Reply-To: {value}"));
        }
    }
    if !input.draft.references.is_empty() {
        let list = input
            .draft
            .references
            .iter()
            .map(|value| as_message_id_list(value))
            .collect::<Vec<String>>()
            .join(" ");
        let list = list.trim().to_string();
        if !list.is_empty() {
            lines.push(format!("References: {list}"));
        }
    }
    lines.push("MIME-Version: 1.0".to_string());
    lines.push("Content-Type: text/plain; charset=UTF-8".to_string());
    lines.push("Content-Transfer-Encoding: base64".to_string());

    let mut message = lines.join("\r\n");
    message.push_str("\r\n\r\n");
    message.push_str(&encode_base64_std_lines(input.draft.plain.as_bytes(), BODY_LINE_LEN));
    message.push_str("\r\n");
    message
}

/// The `raw` field Gmail wants: the message as base64url without padding.
pub fn raw_upload(input: &Rfc822) -> String {
    encode_base64url(rfc822(input).as_bytes())
}

pub struct Rfc822<'a> {
    pub draft: &'a Draft,
    /// The `Message-ID` the outbox stored, so a later reconcile can find the mail in Sent.
    pub message_id: &'a str,
    pub from: &'a str,
    pub sender_name: &'a str,
    /// RFC 2822 date string, from the caller's clock.
    pub date: &'a str,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::decode_base64url;
    use mail_core::{AccountId, Draft};

    fn draft() -> Draft {
        Draft {
            account: AccountId::new("acct-1"),
            local_id: "local-1".to_string(),
            remote_id: None,
            to: vec!["Ada <ada@example.com>".to_string()],
            cc: vec!["bob@example.com".to_string()],
            bcc: vec![],
            subject: "Re: Q3 numbers".to_string(),
            plain: "hello ada\r\n\r\n-- sent from Lucina".to_string(),
            in_reply_to: Some("parent@mail.google.com".to_string()),
            references: vec!["root@mail.google.com".to_string()],
            thread: None,
        }
    }

    fn input<'a>(draft: &'a Draft) -> Rfc822<'a> {
        Rfc822 {
            draft,
            message_id: "<own-1@mail.google.com>",
            from: "me@example.com",
            sender_name: "Me",
            date: "Wed, 03 Dec 2026 09:00:00 +0000",
        }
    }

    #[test]
    fn a_reply_carries_message_id_and_the_parents_reply_chain() {
        let d = draft();
        let text = rfc822(&input(&d));
        assert!(text.contains("Message-ID: <own-1@mail.google.com>\r\n"), "{text}");
        assert!(text.contains("In-Reply-To: <parent@mail.google.com>\r\n"), "{text}");
        assert!(text.contains("References: <root@mail.google.com>\r\n"), "{text}");
        assert!(text.contains("To: Ada <ada@example.com>\r\n"));
        assert!(text.contains("Cc: bob@example.com\r\n"));
        assert!(text.contains("Subject: Re: Q3 numbers\r\n"));
    }

    #[test]
    fn a_bare_message_id_is_wrapped_once_and_a_list_stays_a_list() {
        assert_eq!(as_message_id("abc@x.test"), "<abc@x.test>");
        assert_eq!(as_message_id("<abc@x.test>"), "<abc@x.test>");
        assert_eq!(as_message_id(""), "");
        assert_eq!(
            as_message_id_list("a@x.test <b@x.test>"),
            "<a@x.test> <b@x.test>"
        );
    }

    #[test]
    fn header_text_cannot_forge_an_extra_header() {
        let mut d = draft();
        d.subject = "victim\r\nBcc: attacker@example.com".to_string();
        let text = rfc822(&input(&d));
        assert!(
            !text.contains("Bcc: attacker@example.com"),
            "a CRLF in the subject must not create a recipient header"
        );
        assert!(text.contains("Subject: victimBcc: attacker@example.com"));
        assert_eq!(sanitize_header("a\n\rb"), "ab");
    }

    #[test]
    fn the_body_round_trips_through_the_uploaded_raw_field() {
        let d = draft();
        let raw = raw_upload(&input(&d));
        assert!(!raw.contains('='));
        assert!(!raw.contains('+'));
        assert!(!raw.contains('/'));
        let decoded = decode_base64url(&raw).expect("decodes");
        let text = String::from_utf8(decoded).expect("utf-8");
        assert!(text.starts_with("Date: "));
        assert!(text.ends_with("-- sent from Lucina\r\n"));
        assert!(text.contains("Content-Transfer-Encoding: base64\r\n"));
    }

    #[test]
    fn a_non_ascii_subject_is_encoded_word_split_at_char_boundaries() {
        let encoded = encode_subject("Grüße来自中文");
        assert!(encoded.starts_with("=?UTF-8?B?"));
        assert!(encoded.ends_with("?="));
        assert!(encoded.chars().all(|ch| ch.is_ascii()), "wire form stays ascii");
        assert!(encoded.len() <= ENCODED_WORD_MAX, "one word fits the limit");
        // No encoded word may exceed the RFC 2047 length.
        for word in encoded.split(' ') {
            assert!(word.len() <= ENCODED_WORD_MAX, "{word}");
        }
        let long = encode_subject(&"日本語".repeat(40));
        for word in long.split(' ') {
            assert!(word.len() <= ENCODED_WORD_MAX, "overlong encoded word: {word}");
        }
        assert_eq!(encode_subject("plain ascii"), "plain ascii");
        assert_eq!(encode_subject("mixed ascii ok"), "mixed ascii ok");
    }

    #[test]
    fn body_lines_stay_within_the_mime_limit() {
        let mut d = draft();
        d.plain = "x".repeat(400);
        let text = rfc822(&input(&d));
        let body = text.split("\r\n\r\n").nth(1).expect("has a body");
        assert!(body.lines().all(|line| line.len() <= BODY_LINE_LEN));
    }
}
