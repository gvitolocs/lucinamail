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
        let user = proto::imap_quote(&account.user);
        let password = proto::imap_quote(&account.password);
        imap.command(&format!("LOGIN {user} {password}"))?;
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

fn parse_list(raw: &str) -> Vec<Listed> {
    let mut out = Vec::new();
    for block in raw.split("* ") {
        let uid = block
            .split_whitespace()
            .skip_while(|w| *w != "UID")
            .nth(1)
            .and_then(|w| w.trim_end_matches(')').parse().ok());
        let Some(uid) = uid else { continue };
        let (from_name, from_email) = proto::split_from(&proto::header_value(block, "From"));
        out.push(Listed {
            uid,
            from_name,
            from_email,
            subject: proto::header_value(block, "Subject"),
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
            return rest.trim_end_matches(")\r\n").trim_end_matches(')').to_string();
        }
    }
    raw.to_string()
}

pub fn send(account: &Account, message: &Outgoing<'_>) -> Result<(), String> {
    let mut reader = connect(&account.smtp_host, account.smtp_port)?;
    smtp_expect(&mut reader, 220)?;
    smtp_cmd(&mut reader, "EHLO juno", 250)?;
    smtp_cmd(&mut reader, "AUTH LOGIN", 334)?;
    smtp_cmd(&mut reader, &proto::b64_encode(account.user.as_bytes()), 334)?;
    smtp_cmd(
        &mut reader,
        &proto::b64_encode(account.password.as_bytes()),
        235,
    )?;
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
