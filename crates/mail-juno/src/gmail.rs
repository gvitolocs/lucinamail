//! Gmail signs in the way a desktop mail program does: IMAP and SMTP with XOAUTH2.
//!
//! Thunderbird and K-9 do not use an app that is still in Google's testing mode.
//! They send the browser to Google for `https://mail.google.com/`, with PKCE, and
//! take the code back on `http://127.0.0.1` with a port. The client values are the
//! public ones Thunderbird ships for that flow (`OAuth2Providers.sys.mjs`). An
//! environment variable can name a different client.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::net::{https_post, json_string, urlencode};
use crate::outlook::{parse_token, TokenWait, Tokens};

const TOKEN_HOST: &str = "www.googleapis.com";
const TOKEN_PATH: &str = "/oauth2/v3/token";
const TOKEN_URL: &str = "https://www.googleapis.com/oauth2/v3/token";
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/auth";
const SCOPE: &str = "https://mail.google.com/";
/// Public desktop client Thunderbird registers for Gmail IMAP.
const MAIL_CLIENT_ID: &str =
    "406964657835-aq8lmia8j95dhl1a2bvharmfk3t1hgqj.apps.googleusercontent.com";
const MAIL_CLIENT_SECRET: &str = "kSmqreRr0qwBWJgbf5Y-PjSU";

struct Client {
    id: String,
    secret: String,
}

fn client() -> Client {
    let id = std::env::var("LUCINAMAIL_GMAIL_CLIENT_ID").unwrap_or_default();
    if id.is_empty() {
        return Client {
            id: MAIL_CLIENT_ID.into(),
            secret: MAIL_CLIENT_SECRET.into(),
        };
    }
    Client {
        id,
        secret: std::env::var("LUCINAMAIL_GMAIL_CLIENT_SECRET").unwrap_or_default(),
    }
}

pub fn device_body(client_id: &str) -> String {
    format!(
        "client_id={}&scope={}",
        urlencode(client_id),
        urlencode(SCOPE)
    )
}

pub fn poll_body(client_id: &str, client_secret: &str, device_code: &str) -> String {
    let mut body = format!(
        "client_id={}&device_code={}&grant_type={}",
        urlencode(client_id),
        urlencode(device_code),
        urlencode("urn:ietf:params:oauth:grant-type:device_code")
    );
    if !client_secret.is_empty() {
        body.push_str(&format!("&client_secret={}", urlencode(client_secret)));
    }
    body
}

#[allow(dead_code)]
pub struct Prompt {
    pub user_code: String,
    pub device_code: String,
    pub verification_url: String,
    pub interval: u64,
    pub expires_in: u64,
}

pub fn parse_device(body: &str) -> Result<Prompt, String> {
    if let Some(err) = json_string(body, "error") {
        let detail = json_string(body, "error_description").unwrap_or(err);
        return Err(shorten(&detail));
    }
    Ok(Prompt {
        user_code: json_string(body, "user_code").ok_or("the sign-in did not return a code")?,
        device_code: json_string(body, "device_code")
            .ok_or("the sign-in did not return a device code")?,
        verification_url: json_string(body, "verification_url")
            .unwrap_or_else(|| "https://www.google.com/device".into()),
        interval: number(body, "interval").unwrap_or(5),
        expires_in: number(body, "expires_in").unwrap_or(1800),
    })
}

pub fn account_file(
    email: &str,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> String {
    let mut out = format!(
        "user={email}\nauth=xoauth2\nrefresh_token={refresh_token}\nclient_id={client_id}\n"
    );
    if !client_secret.is_empty() {
        out.push_str(&format!("client_secret={client_secret}\n"));
    }
    out.push_str(&format!(
        "scope={SCOPE}\ntoken={TOKEN_URL}\nimap=imap.gmail.com:993\nsmtp=smtp.gmail.com:465\n"
    ));
    out
}

fn account_name(email: &str) -> Result<String, String> {
    crate::outlook::account_name(email)
}

fn device_flow_refused(err: &str) -> bool {
    let err = err.to_ascii_lowercase();
    err.contains("invalid client")
        || err.contains("client type")
        || err.contains("unauthorized_client")
}

/// The browser on this machine approves the account. The code comes back to
/// `http://127.0.0.1` with a free port, which is what a desktop mail program registers.
fn loopback(client: &Client, email: &str, dir: &Path) -> Result<PathBuf, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("sign-in port: {e}"))?;
    listener.set_nonblocking(false).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    let (verifier, challenge) = pkce()?;
    let url = authorize_url(&client.id, &redirect, email, &challenge);
    println!("Sign in to {email} in the browser on this machine.");
    let _ = std::process::Command::new("open").arg(&url).status();
    let code = wait_for_code(&listener)?;
    let mut body = format!(
        "code={}&client_id={}&redirect_uri={}&grant_type=authorization_code&code_verifier={}",
        urlencode(&code),
        urlencode(&client.id),
        urlencode(&redirect),
        urlencode(&verifier)
    );
    if !client.secret.is_empty() {
        body.push_str(&format!("&client_secret={}", urlencode(&client.secret)));
    }
    let reply = https_post(
        TOKEN_HOST,
        TOKEN_PATH,
        "application/x-www-form-urlencoded",
        &body,
    )?;
    let tokens = match parse_token(&reply) {
        Ok(tokens) => tokens,
        Err(TokenWait::Failed(err)) => return Err(err),
        Err(TokenWait::Pending) => return Err("the sign-in is still waiting".into()),
    };
    if tokens.refresh_token.is_empty() {
        return Err("the sign-in did not return a refresh token".into());
    }
    let name = account_name(email)?;
    write_account(dir, &name, email, client, &tokens.refresh_token)
}

fn wait_for_code(listener: &TcpListener) -> Result<String, String> {
    let (mut stream, _) = listener
        .accept()
        .map_err(|e| format!("the browser did not return: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|e| e.to_string())?;
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).map_err(|e| e.to_string())?;
    let request = String::from_utf8_lossy(&buf[..n]);
    let page = "HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nSigned in. You can close this window.\n";
    let _ = stream.write_all(page.as_bytes());
    let path = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("");
    if let Some(err) = query(path, "error") {
        return Err(err);
    }
    query(path, "code").ok_or_else(|| "the browser returned no code".into())
}

fn query(path: &str, key: &str) -> Option<String> {
    let query = path.split_once('?')?.1;
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=')?;
        if name == key {
            return Some(value.replace('+', " "));
        }
    }
    None
}

/// Open the browser for this Gmail account and write the account file.
/// The refresh token is written to disk and is not returned.
pub fn login(email: &str, dir: &Path) -> Result<PathBuf, String> {
    account_name(email)?;
    loopback(&client(), email, dir)
}

/// The authorization URL a desktop mail program opens. `redirect` is `http://127.0.0.1` plus a port.
pub fn authorize_url(client_id: &str, redirect: &str, email: &str, challenge: &str) -> String {
    format!(
        "{AUTH_URL}?response_type=code&client_id={}&redirect_uri={}&scope={}&login_hint={}&code_challenge_method=S256&code_challenge={}&access_type=offline",
        urlencode(client_id),
        urlencode(redirect),
        urlencode(SCOPE),
        urlencode(email),
        urlencode(challenge)
    )
}

fn pkce() -> Result<(String, String), String> {
    let raw = random_bytes(48)?;
    let verifier = base64url(&raw);
    let challenge = base64url(&Sha256::digest(verifier.as_bytes()));
    Ok((verifier, challenge))
}

fn random_bytes(n: usize) -> Result<Vec<u8>, String> {
    let mut file = fs::File::open("/dev/urandom").map_err(|e| format!("random: {e}"))?;
    let mut buf = vec![0u8; n];
    file.read_exact(&mut buf)
        .map_err(|e| format!("random: {e}"))?;
    Ok(buf)
}

fn base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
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
        let mut n = (bytes[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        if i + 1 < bytes.len() {
            n |= (bytes[i + 1] as u32) << 8;
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
        }
    }
    out
}

fn write_account(
    dir: &Path,
    name: &str,
    email: &str,
    client: &Client,
    refresh_token: &str,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("{name}.account"));
    if path.exists() {
        let existing = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        if !existing.contains(&format!("user={email}"))
            && !existing.contains(&format!("user = {email}"))
        {
            return Err(format!(
                "{} already holds a different mailbox",
                path.display()
            ));
        }
    }
    fs::write(
        &path,
        account_file(email, &client.id, &client.secret, refresh_token),
    )
    .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    }
    Ok(path)
}

fn number(body: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\"");
    let at = body.find(&needle)?;
    let rest =
        body[at + needle.len()..].trim_start_matches(|c: char| c == ':' || c.is_whitespace());
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn shorten(text: &str) -> String {
    let mut text = text.replace('\n', " ");
    if text.len() > 180 {
        text.truncate(180);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_device_request_asks_for_mail() {
        let body = device_body("test-client");
        assert!(body.contains("test-client"));
        assert!(body.contains("mail.google.com"));
        let poll = poll_body("test-client", "sec", "dev");
        assert!(poll.contains("device_code"));
        assert!(poll.contains("sec"));
        assert!(!poll_body("test-client", "", "dev").contains("client_secret"));
    }

    #[test]
    fn a_device_prompt_keeps_the_code() {
        let raw = r#"{"device_code":"dev","user_code":"ABCD-EFGH","verification_url":"https://www.google.com/device","expires_in":1800,"interval":5}"#;
        let prompt = parse_device(raw).unwrap();
        assert_eq!(prompt.user_code, "ABCD-EFGH");
        assert_eq!(prompt.verification_url, "https://www.google.com/device");
        let file = account_file("user@example.com", "test-client", "", "rt");
        assert!(file.contains("auth=xoauth2"));
        assert!(file.contains("imap=imap.gmail.com:993"));
        assert!(file.contains("refresh_token=rt"));
        assert!(!file.contains("client_secret"));
    }

    #[test]
    fn a_desktop_client_goes_to_the_browser() {
        assert!(device_flow_refused("Invalid client type."));
        assert!(!device_flow_refused("the sign-in was not finished"));
        assert_eq!(
            query("/back?code=abc&scope=x", "code").as_deref(),
            Some("abc")
        );
    }

    #[test]
    fn the_browser_url_is_the_desktop_mail_flow() {
        let url = authorize_url("test-client", "http://127.0.0.1:1", "a@b.c", "challenge");
        assert!(url.starts_with("https://accounts.google.com/o/oauth2/auth?"));
        assert!(url.contains("scope=https%3A%2F%2Fmail.google.com%2F"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A1"));
        assert!(url.contains("login_hint=a%40b.c"));
        let (verifier, challenge) = pkce().unwrap();
        assert!(verifier.len() >= 43);
        assert!(!challenge.contains('+') && !challenge.contains('/') && !challenge.contains('='));
    }
}
