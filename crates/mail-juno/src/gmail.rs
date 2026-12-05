//! Gmail signs in with a device code and IMAP XOAUTH2.
//! The client id is read from `LUCINAMAIL_GMAIL_CLIENT_ID`. A client secret, when the
//! Google client has one, is read from `LUCINAMAIL_GMAIL_CLIENT_SECRET`.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::net::{https_post, json_string, urlencode};
use crate::outlook::{parse_token, TokenWait, Tokens};

const HOST: &str = "oauth2.googleapis.com";
const DEVICE_PATH: &str = "/device/code";
const TOKEN_PATH: &str = "/token";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const SCOPE: &str = "https://mail.google.com/";

struct Client {
    id: String,
    secret: String,
}

fn client() -> Result<Client, String> {
    let id = std::env::var("LUCINAMAIL_GMAIL_CLIENT_ID").unwrap_or_default();
    if id.is_empty() {
        return Err("LUCINAMAIL_GMAIL_CLIENT_ID is empty".into());
    }
    Ok(Client {
        id,
        secret: std::env::var("LUCINAMAIL_GMAIL_CLIENT_SECRET").unwrap_or_default(),
    })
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

/// A desktop Google client cannot use the device flow. The browser on this machine
/// approves the account, and the code comes back to 127.0.0.1.
fn loopback(client: &Client, email: &str, dir: &Path) -> Result<PathBuf, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("sign-in port: {e}"))?;
    listener.set_nonblocking(false).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    let url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&login_hint={}",
        urlencode(&client.id),
        urlencode(&redirect),
        urlencode(SCOPE),
        urlencode(email)
    );
    println!("Sign in to {email} in the browser on this machine.");
    let _ = std::process::Command::new("open").arg(&url).status();
    let code = wait_for_code(&listener)?;
    let mut body = format!(
        "code={}&client_id={}&redirect_uri={}&grant_type=authorization_code",
        urlencode(&code),
        urlencode(&client.id),
        urlencode(&redirect)
    );
    if !client.secret.is_empty() {
        body.push_str(&format!("&client_secret={}", urlencode(&client.secret)));
    }
    let reply = https_post(HOST, TOKEN_PATH, "application/x-www-form-urlencoded", &body)?;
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

/// Ask Google for a device code, wait until that Gmail account approves it, and write the
/// account file. The refresh token is written to disk and is not returned.
pub fn login(email: &str, dir: &Path) -> Result<PathBuf, String> {
    let client = client()?;
    let name = account_name(email)?;
    let started = https_post(
        HOST,
        DEVICE_PATH,
        "application/x-www-form-urlencoded",
        &device_body(&client.id),
    )?;
    let prompt = match parse_device(&started) {
        Ok(prompt) => prompt,
        Err(err) if device_flow_refused(&err) => return loopback(&client, email, dir),
        Err(err) => return Err(err),
    };
    println!(
        "Open {} and enter {} for {email}",
        prompt.verification_url, prompt.user_code
    );
    let wait = Duration::from_secs(prompt.interval.max(1));
    let rounds = (prompt.expires_in / prompt.interval.max(1)).clamp(1, 360);
    let mut tokens: Option<Tokens> = None;
    for _ in 0..rounds {
        thread::sleep(wait);
        let body = https_post(
            HOST,
            TOKEN_PATH,
            "application/x-www-form-urlencoded",
            &poll_body(&client.id, &client.secret, &prompt.device_code),
        )?;
        match parse_token(&body) {
            Ok(got) => {
                tokens = Some(got);
                break;
            }
            Err(TokenWait::Pending) => continue,
            Err(TokenWait::Failed(err)) => return Err(err),
        }
    }
    let tokens = tokens.ok_or("the sign-in was not finished in time")?;
    if tokens.refresh_token.is_empty() {
        return Err("the sign-in did not return a refresh token".into());
    }
    write_account(dir, &name, email, &client, &tokens.refresh_token)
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
}
