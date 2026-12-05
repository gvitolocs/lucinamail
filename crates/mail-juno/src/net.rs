//! A TLS session to an IMAP or SMTP server.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use crate::dns;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use crate::account::Account;
use crate::proto::{self, Outgoing};

type Tls = StreamOwned<ClientConnection, TcpStream>;

fn connect(host: &str, port: u16) -> Result<BufReader<Tls>, String> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = ServerName::try_from(host.to_string()).map_err(|e| e.to_string())?;
    let conn = ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?;
    let ip = dns::lookup(host)?;
    let sock = TcpStream::connect(SocketAddr::new(ip, port))
        .map_err(|e| format!("{host}:{port} ({ip}): {e}"))?;
    sock.set_read_timeout(Some(Duration::from_secs(25)))
        .map_err(|e| e.to_string())?;
    sock.set_write_timeout(Some(Duration::from_secs(25)))
        .map_err(|e| e.to_string())?;
    Ok(BufReader::new(StreamOwned::new(conn, sock)))
}

fn read_line(reader: &mut BufReader<Tls>) -> Result<String, String> {
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| format!("reading the server: {e}"))?;
    if n == 0 {
        return Err("the server closed the connection".into());
    }
    Ok(line)
}

struct Imap {
    reader: BufReader<Tls>,
    tag: u32,
}

impl Imap {
    fn open(account: &Account) -> Result<Self, String> {
        let mut reader = connect(&account.imap_host, account.imap_port)?;
        let greet = read_line(&mut reader)?;
        if !greet.starts_with("* OK") && !greet.starts_with("* PREAUTH") {
            return Err(greet.trim().to_string());
        }
        let mut imap = Self { reader, tag: 0 };
        if account.auth == "xoauth2" {
            let token = access_token(account)?;
            let sasl = xoauth2(&account.user, &token);
            imap.command(&format!("AUTHENTICATE XOAUTH2 {sasl}"))?;
        } else {
            let user = proto::imap_quote(&account.user);
            let password = proto::imap_quote(&account.password);
            imap.command(&format!("LOGIN {user} {password}"))?;
        }
        imap.command("SELECT INBOX")?;
        Ok(imap)
    }

    fn command(&mut self, command: &str) -> Result<String, String> {
        self.tag += 1;
        let tag = format!("a{}", self.tag);
        write!(self.reader.get_mut(), "{tag} {command}\r\n").map_err(|e| e.to_string())?;
        self.reader.get_mut().flush().map_err(|e| e.to_string())?;
        let mut raw = String::new();
        loop {
            let line = read_line(&mut self.reader)?;
            if let Some(n) = proto::literal_len(&line) {
                raw.push_str(&line);
                let mut literal = vec![0u8; n];
                self.reader
                    .read_exact(&mut literal)
                    .map_err(|e| format!("reading a message: {e}"))?;
                raw.push_str(&String::from_utf8_lossy(&literal));
                continue;
            }
            if line.starts_with('+') {
                write!(self.reader.get_mut(), "\r\n").map_err(|e| e.to_string())?;
                self.reader.get_mut().flush().map_err(|e| e.to_string())?;
                continue;
            }
            if let Some(rest) = line.strip_prefix(&tag) {
                let rest = rest.trim_start();
                if rest.starts_with("OK") {
                    return Ok(raw);
                }
                return Err(format!("{tag} {}", rest.trim()));
            }
            raw.push_str(&line);
        }
    }
}

#[derive(Clone, Debug)]
pub struct Listed {
    pub uid: u64,
    pub from_name: String,
    pub from_email: String,
    pub subject: String,
    pub date: String,
}

fn xoauth2(user: &str, token: &str) -> String {
    let raw = format!("user={user}\x01auth=Bearer {token}\x01\x01");
    proto::b64_encode(raw.as_bytes())
}

fn access_token(account: &Account) -> Result<String, String> {
    let mut body = format!(
        "client_id={}&refresh_token={}&grant_type=refresh_token",
        urlencode(&account.client_id),
        urlencode(&account.refresh_token),
    );
    if !account.client_secret.is_empty() {
        body.push_str(&format!(
            "&client_secret={}",
            urlencode(&account.client_secret)
        ));
    }
    if !account.scope.is_empty() {
        body.push_str(&format!("&scope={}", urlencode(&account.scope)));
    }
    let reply = https_post(
        &account.token_host,
        &account.token_path,
        "application/x-www-form-urlencoded",
        &body,
    )?;
    json_string(&reply, "access_token").ok_or_else(|| {
        let err = json_string(&reply, "error_description")
            .or_else(|| json_string(&reply, "error"))
            .unwrap_or_else(|| "no access token".to_string());
        format!("the mail sign-in failed: {err}")
    })
}

pub(crate) fn json_string(body: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut rest = body;
    while let Some(at) = rest.find(&needle) {
        let after = &rest[at + needle.len()..];
        // `"content"` is not the key `"contentType"`.
        let next = after.chars().next().unwrap_or('x');
        if next != ':' && !next.is_whitespace() {
            if after.is_empty() {
                break;
            }
            rest = &after[1..];
            continue;
        }
        let value = after.trim_start_matches(|c: char| c == ':' || c.is_whitespace());
        let value = value.strip_prefix('"')?;
        return Some(decode_json_string(value));
    }
    None
}

/// The characters of a JSON string, up to its closing quote. `\"` stays inside the string.
fn decode_json_string(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            break;
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('/') => out.push('/'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                }
            }
            Some(other) => out.push(other),
            None => break,
        }
    }
    out
}

pub(crate) fn urlencode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn https_post(
    host: &str,
    path: &str,
    content_type: &str,
    body: &str,
) -> Result<String, String> {
    https("POST", host, path, Some((content_type, body)), None)
}

pub fn https(
    method: &str,
    host: &str,
    path: &str,
    body: Option<(&str, &str)>,
    bearer: Option<&str>,
) -> Result<String, String> {
    let mut reader = connect(host, 443)?;
    let (content_type, payload) = body.unwrap_or(("application/octet-stream", ""));
    let mut headers = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    if bearer.is_some() || body.is_some() {
        if body.is_some() {
            headers.push_str(&format!(
                "Content-Type: {content_type}\r\nContent-Length: {}\r\n",
                payload.len()
            ));
        }
        if let Some(token) = bearer {
            headers.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
    }
    write!(reader.get_mut(), "{headers}\r\n{payload}").map_err(|e| e.to_string())?;
    reader.get_mut().flush().map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(e)
                if e.kind() == std::io::ErrorKind::UnexpectedEof
                    || e.to_string().contains("close_notify") =>
            {
                break;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let text = String::from_utf8_lossy(&raw);
    let (headers, raw_body) = text.split_once("\r\n\r\n").unwrap_or(("", &text));
    let body = if headers
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        decode_chunks(raw_body)
    } else {
        raw_body.to_string()
    };
    let status: u16 = headers
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(200);
    if !(200..300).contains(&status) && body.trim().is_empty() {
        return Err(format!("the mail server returned {status}"));
    }
    Ok(body)
}

fn decode_chunks(body: &str) -> String {
    let mut rest = body;
    let mut out = String::new();
    loop {
        let Some((size, after)) = rest.split_once("\r\n") else {
            break;
        };
        let size = size.split(';').next().unwrap_or(size).trim();
        let Ok(n) = usize::from_str_radix(size, 16) else {
            break;
        };
        if n == 0 {
            break;
        }
        if after.len() < n {
            break;
        }
        out.push_str(&after[..n]);
        rest = &after[n..];
        if let Some(stripped) = rest.strip_prefix("\r\n") {
            rest = stripped;
        }
    }
    if out.is_empty() {
        body.to_string()
    } else {
        out
    }
}

pub fn probe() -> Result<String, String> {
    let mut reader = connect("imap.gmail.com", 993)?;
    let greet = read_line(&mut reader)?;
    Ok(greet.trim().to_string())
}

pub fn list_inbox(account: &Account, count: usize) -> Result<Vec<Listed>, String> {
    let mut imap = Imap::open(account)?;
    let raw = imap.command("UID SEARCH ALL")?;
    let mut uids = proto::search_uids(&raw);
    if uids.len() > count {
        uids = uids.split_off(uids.len() - count);
    }
    if uids.is_empty() {
        return Ok(Vec::new());
    }
    let set = uids
        .iter()
        .map(|uid| uid.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let raw = imap.command(&format!(
        "UID FETCH {set} (UID BODY.PEEK[HEADER.FIELDS (FROM SUBJECT DATE)])"
    ))?;
    Ok(parse_list(&raw))
}

#[cfg(test)]
mod tests {
    use super::parse_list;

    #[test]
    fn a_gmail_fetch_line_keeps_the_uid() {
        let raw = "* 32 FETCH (UID 32 BODY[HEADER.FIELDS (FROM SUBJECT DATE)] {40}\r\nFrom: Ada <ada@example.com>\r\nSubject: Hello\r\n\r\n)\r\n";
        let rows = parse_list(raw);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].uid, 32);
        assert_eq!(rows[0].subject, "Hello");
        assert_eq!(rows[0].from_email, "ada@example.com");
    }
}

fn parse_list(raw: &str) -> Vec<Listed> {
    let mut out = Vec::new();
    for block in raw.split("* ") {
        let uid = block
            .split_whitespace()
            .skip_while(|w| w.trim_start_matches('(') != "UID")
            .nth(1)
            .and_then(|w| w.trim_matches(|c| c == '(' || c == ')').parse().ok());
        let Some(uid) = uid else { continue };
        let (from_name, from_email) = proto::split_from(&proto::header_value(block, "From"));
        out.push(Listed {
            uid,
            from_name: proto::decode_words(&from_name),
            from_email,
            subject: proto::decode_words(&proto::header_value(block, "Subject")),
            date: proto::header_value(block, "Date"),
        });
    }
    out
}

pub fn read_message(account: &Account, uid: u64) -> Result<String, String> {
    let mut imap = Imap::open(account)?;
    let raw = imap.command(&format!("UID FETCH {uid} (BODY.PEEK[])"))?;
    if !raw.contains("FETCH") {
        return Err(format!("no message {uid}"));
    }
    Ok(proto::plain_text(&extract_rfc822(&raw)))
}

/// The RFC 822 bytes of a FETCH, which arrived as a literal inside the response.
fn extract_rfc822(raw: &str) -> String {
    if let Some(at) = raw.find("\r\n") {
        // The FETCH line is first when there was no literal marker left in `raw`
        // (literals are appended without their protocol wrapper). Prefer the first
        // header block.
        let rest = &raw[at + 2..];
        if rest.contains("From:") || rest.contains("Subject:") {
            return rest
                .trim_end_matches(")\r\n")
                .trim_end_matches(')')
                .to_string();
        }
    }
    raw.to_string()
}

pub fn send(account: &Account, message: &Outgoing<'_>) -> Result<(), String> {
    let mut reader = connect(&account.smtp_host, account.smtp_port)?;
    smtp_expect(&mut reader, 220)?;
    smtp_cmd(&mut reader, "EHLO juno", 250)?;
    if account.auth == "xoauth2" {
        let token = access_token(account)?;
        let sasl = xoauth2(&account.user, &token);
        smtp_cmd(&mut reader, &format!("AUTH XOAUTH2 {sasl}"), 235)?;
    } else {
        smtp_cmd(&mut reader, "AUTH LOGIN", 334)?;
        smtp_cmd(
            &mut reader,
            &proto::b64_encode(account.user.as_bytes()),
            334,
        )?;
        smtp_cmd(
            &mut reader,
            &proto::b64_encode(account.password.as_bytes()),
            235,
        )?;
    }
    smtp_cmd(&mut reader, &format!("MAIL FROM:<{}>", account.user), 250)?;
    smtp_cmd(&mut reader, &format!("RCPT TO:<{}>", message.to), 250)?;
    smtp_cmd(&mut reader, "DATA", 354)?;
    let data = proto::rfc822(message);
    write!(reader.get_mut(), "{data}\r\n.\r\n").map_err(|e| e.to_string())?;
    reader.get_mut().flush().map_err(|e| e.to_string())?;
    smtp_expect(&mut reader, 250)?;
    let _ = smtp_cmd(&mut reader, "QUIT", 221);
    Ok(())
}

fn smtp_cmd(reader: &mut BufReader<Tls>, command: &str, expect: u16) -> Result<(), String> {
    write!(reader.get_mut(), "{command}\r\n").map_err(|e| e.to_string())?;
    reader.get_mut().flush().map_err(|e| e.to_string())?;
    smtp_expect(reader, expect)
}

fn smtp_expect(reader: &mut BufReader<Tls>, expect: u16) -> Result<(), String> {
    loop {
        let line = read_line(reader)?;
        let code: u16 = line
            .get(..3)
            .and_then(|c| c.parse().ok())
            .ok_or_else(|| format!("bad SMTP reply: {}", line.trim()))?;
        let more = line.as_bytes().get(3) == Some(&b'-');
        if code != expect {
            return Err(line.trim().to_string());
        }
        if !more {
            return Ok(());
        }
    }
}
