//! IMAP and SMTP words, and the text of a message. No sockets here.

/// An IMAP quoted string. `\` and `"` are escaped.
pub fn imap_quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        if c == '\\' || c == '"' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// `{n}` at the end of an IMAP line: the next n bytes are a literal.
pub fn literal_len(line: &str) -> Option<usize> {
    let line = line.trim_end_matches(['\r', '\n']);
    let start = line.rfind('{')?;
    if !line.ends_with('}') || start + 1 >= line.len() - 1 {
        return None;
    }
    line[start + 1..line.len() - 1].parse().ok()
}

pub fn search_uids(raw: &str) -> Vec<u64> {
    raw.lines()
        .find_map(|line| {
            let line = line.trim_end_matches('\r');
            let rest = line.strip_prefix("* SEARCH")?;
            Some(
                rest.split_whitespace()
                    .filter_map(|word| word.parse().ok())
                    .collect(),
            )
        })
        .unwrap_or_default()
}

pub fn header_value(headers: &str, name: &str) -> String {
    let mut value = String::new();
    let mut taking = false;
    for line in headers.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.split_once(':') {
            if rest.0.eq_ignore_ascii_case(name) && !line.starts_with([' ', '\t']) {
                value = rest.1.trim().to_string();
                taking = true;
                continue;
            }
        }
        if taking && line.starts_with([' ', '\t']) {
            value.push(' ');
            value.push_str(line.trim());
        } else if taking {
            break;
        }
    }
    value
}

/// `Name <a@b>` or a bare address.
pub fn split_from(from: &str) -> (String, String) {
    let from = from.trim();
    if let Some(start) = from.rfind('<') {
        if let Some(end) = from[start + 1..].find('>') {
            let email = from[start + 1..start + 1 + end].trim().to_string();
            let name = from[..start].trim().trim_matches('"').trim().to_string();
            return (name, email);
        }
    }
    (String::new(), from.to_string())
}

pub fn b64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8) | bytes[i + 2] as u32;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
        i += 3;
    }
    if i < bytes.len() {
        let left = bytes.len() - i;
        let mut n = (bytes[i] as u32) << 16;
        if left == 2 {
            n |= (bytes[i + 1] as u32) << 8;
        }
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if left == 2 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
            out.push('=');
        } else {
            out.push('=');
            out.push('=');
        }
    }
    out
}

pub fn b64_decode(text: &str) -> Result<Vec<u8>, String> {
    fn val(c: u8) -> Result<u8, String> {
        match c {
            b'A'..=b'Z' => Ok(c - b'A'),
            b'a'..=b'z' => Ok(c - b'a' + 26),
            b'0'..=b'9' => Ok(c - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("bad base64 byte {c}")),
        }
    }
    let bytes: Vec<u8> = text
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.len() % 4 != 0 {
        return Err("base64 length is not a multiple of 4".into());
    }
    let mut out = Vec::new();
    for chunk in bytes.chunks(4) {
        let pad = chunk.iter().filter(|b| **b == b'=').count();
        let mut n = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            if *b == b'=' {
                continue;
            }
            n |= u32::from(val(*b)?) << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

fn qp_decode(text: &str) -> String {
    let text = text.replace("=\r\n", "").replace("=\n", "");
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn decode_words(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("=?") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(q1) = after.find('?') else {
            out.push_str(rest);
            return out;
        };
        let after_charset = &after[q1 + 1..];
        let Some(q2) = after_charset.find('?') else {
            out.push_str(rest);
            return out;
        };
        let encoding = &after_charset[..q2];
        let payload_and_end = &after_charset[q2 + 1..];
        let Some(end) = payload_and_end.find("?=") else {
            out.push_str(rest);
            return out;
        };
        let payload = &payload_and_end[..end];
        let decoded = match encoding.to_ascii_uppercase().as_str() {
            "B" => b64_decode(payload)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .unwrap_or_else(|| payload.to_string()),
            "Q" => qp_decode(&payload.replace('_', " ")),
            _ => payload.to_string(),
        };
        out.push_str(&decoded);
        rest = &payload_and_end[end + 2..];
        let trimmed = rest.trim_start();
        if trimmed.starts_with("=?") {
            rest = trimmed;
        }
    }
    out.push_str(rest);
    out
}

fn decode_part(headers: &str, body: &str) -> String {
    let encoding = header_value(headers, "Content-Transfer-Encoding");
    match encoding.to_ascii_lowercase().as_str() {
        "base64" => b64_decode(body)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_else(|_| body.to_string()),
        "quoted-printable" => qp_decode(body),
        _ => body.to_string(),
    }
}

/// The readable text of one RFC 822 message: the text/plain part, or the whole body.
pub fn plain_text(raw: &str) -> String {
    let (headers, body) = split_headers(raw);
    let content = header_value(&headers, "Content-Type");
    let lower = content.to_ascii_lowercase();
    if let Some(boundary) = boundary_of(&content) {
        return multipart_plain(&lower, body, &boundary);
    }
    if lower.contains("text/html") && !lower.contains("text/plain") {
        return strip_tags(&decode_part(&headers, body));
    }
    decode_part(&headers, body).trim().to_string()
}

fn multipart_plain(content_type: &str, body: &str, boundary: &str) -> String {
    let mark = format!("--{boundary}");
    let mut plain = None;
    let mut html = None;
    for part in body.split(&mark).skip(1) {
        let part = part.trim_start_matches("\r\n").trim_start_matches('\n');
        if part.starts_with("--") {
            break;
        }
        let (headers, body) = split_headers(part);
        let kind = header_value(&headers, "Content-Type").to_ascii_lowercase();
        let text = decode_part(&headers, body);
        if kind.contains("text/plain") && plain.is_none() {
            plain = Some(text);
        } else if kind.contains("text/html") && html.is_none() {
            html = Some(strip_tags(&text));
        }
    }
    let _ = content_type;
    plain
        .or(html)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn boundary_of(content_type: &str) -> Option<String> {
    let lower = content_type.to_ascii_lowercase();
    let at = lower.find("boundary=")?;
    let rest = content_type[at + "boundary=".len()..].trim();
    let boundary = if let Some(rest) = rest.strip_prefix('"') {
        rest.split('"').next().unwrap_or("").to_string()
    } else {
        rest.split([';', ' ', '\r', '\n'])
            .next()
            .unwrap_or("")
            .to_string()
    };
    (!boundary.is_empty()).then_some(boundary)
}

fn split_headers(raw: &str) -> (String, &str) {
    if let Some(at) = raw.find("\r\n\r\n") {
        return (raw[..at].to_string(), &raw[at + 4..]);
    }
    if let Some(at) = raw.find("\n\n") {
        return (raw[..at].to_string(), &raw[at + 2..]);
    }
    (raw.to_string(), "")
}

fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            _ if !tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// Lines of an SMTP body. A line that starts with `.` gains one more, so the terminator stays `.`.
pub fn dot_stuff(body: &str) -> String {
    let mut out = String::new();
    for line in body.split_inclusive('\n') {
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push_str("\r\n");
        } else if !line.ends_with("\r\n") {
            out.pop();
            out.push_str("\r\n");
        }
    }
    out
}

pub struct Outgoing<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub subject: &'a str,
    pub body: &'a str,
    pub attachments: &'a [Attachment],
}

pub struct Attachment {
    pub filename: String,
    pub bytes: Vec<u8>,
}

pub fn rfc822(message: &Outgoing<'_>) -> String {
    if message.attachments.is_empty() {
        return format!(
            "From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{body}",
            from = message.from,
            to = message.to,
            subject = message.subject,
            body = dot_stuff(message.body),
        );
    }
    let boundary = "lucinamail-boundary";
    let mut out = format!(
        "From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary={boundary}\r\n\r\n",
        from = message.from,
        to = message.to,
        subject = message.subject,
    );
    out.push_str(&format!(
        "--{boundary}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{}\r\n",
        dot_stuff(message.body)
    ));
    for attachment in message.attachments {
        let name = attachment.filename.replace(['"', '\r', '\n'], "_");
        out.push_str(&format!(
            "--{boundary}\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
            wrap_b64(&b64_encode(&attachment.bytes))
        ));
    }
    out.push_str(&format!("--{boundary}--\r\n"));
    out
}

fn wrap_b64(text: &str) -> String {
    let mut out = String::new();
    for (i, c) in text.chars().enumerate() {
        if i > 0 && i % 76 == 0 {
            out.push_str("\r\n");
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_and_literals() {
        assert_eq!(imap_quote("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(literal_len("* 1 FETCH (BODY[] {4}\r\n"), Some(4));
        assert_eq!(literal_len("* SEARCH 1 2\r\n"), None);
        assert_eq!(search_uids("* SEARCH 10 11 12\r\n"), vec![10, 11, 12]);
        assert_eq!(
            decode_words("=?UTF-8?Q?Din_bestilling?="),
            "Din bestilling"
        );
        assert_eq!(
            decode_words("=?utf-8?b?TsOmc3RlbiBmw6ZyZGlnIQ==?= more"),
            "Næsten færdig! more"
        );
    }

    #[test]
    fn a_plain_part_is_the_message() {
        let raw = "From: A <a@b>\r\nSubject: Hi\r\nContent-Type: multipart/alternative; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nHello\r\n--x\r\nContent-Type: text/html\r\n\r\n<p>Hello</p>\r\n--x--\r\n";
        assert_eq!(plain_text(raw), "Hello");
        assert_eq!(header_value(raw, "Subject"), "Hi");
        assert_eq!(split_from("A <a@b>"), ("A".into(), "a@b".into()));
    }

    #[test]
    fn base64_round_trip_and_dot_stuffing() {
        assert_eq!(b64_decode(&b64_encode(b"hi")).unwrap(), b"hi");
        assert_eq!(b64_decode(&b64_encode(b"h")).unwrap(), b"h");
        assert!(dot_stuff(".secret\nline").starts_with("..secret\r\n"));
    }
}
