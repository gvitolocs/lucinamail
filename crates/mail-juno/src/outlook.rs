//! Outlook signs Microsoft 365 mail in with a device code for Microsoft Graph.
//! The client id is read from `LUCINAMAIL_OUTLOOK_CLIENT_ID`. Graph is how
//! LucinaMail lists folders, reads a message, and sends. The same family of
//! clients also names `https://outlook.office365.com/EWS/Exchange.asmx`; Graph
//! covers the mailbox commands this program already has.

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::account::Account;
use crate::net::{https, https_post, json_string, urlencode};

pub const TOKEN_URL: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/token";
pub const EWS_URL: &str = "https://outlook.office365.com/EWS/Exchange.asmx";
const DEVICE_PATH: &str = "/common/oauth2/v2.0/devicecode";
const TOKEN_PATH: &str = "/common/oauth2/v2.0/token";
const TOKEN_HOST: &str = "login.microsoftonline.com";
const GRAPH_HOST: &str = "graph.microsoft.com";
/// Read and send, plus a refresh token.
pub const GRAPH_SCOPE: &str = "offline_access https://graph.microsoft.com/Mail.ReadWrite https://graph.microsoft.com/Mail.Send";

/// Client id for the Outlook device-code sign-in. Empty and unset are both an error.
pub fn outlook_client_id() -> Result<String, String> {
    let id = std::env::var("LUCINAMAIL_OUTLOOK_CLIENT_ID").unwrap_or_default();
    if id.is_empty() {
        return Err("LUCINAMAIL_OUTLOOK_CLIENT_ID is empty".into());
    }
    Ok(id)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevicePrompt {
    pub user_code: String,
    pub device_code: String,
    pub verification_uri: String,
    pub interval: u64,
    pub expires_in: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenWait {
    Pending,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphMessage {
    pub id: String,
    pub from_name: String,
    pub from_email: String,
    pub subject: String,
    pub date: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphFolder {
    pub id: String,
    pub name: String,
    pub unread: String,
}

pub fn device_body(client_id: &str) -> String {
    format!(
        "client_id={}&scope={}",
        urlencode(client_id),
        urlencode(GRAPH_SCOPE)
    )
}

pub fn poll_body(client_id: &str, device_code: &str) -> String {
    format!(
        "grant_type={}&client_id={}&device_code={}",
        urlencode("urn:ietf:params:oauth:grant-type:device_code"),
        urlencode(client_id),
        urlencode(device_code)
    )
}

pub fn parse_device(body: &str) -> Result<DevicePrompt, String> {
    if let Some(err) = graph_error(body) {
        return Err(err);
    }
    Ok(DevicePrompt {
        user_code: json_string(body, "user_code").ok_or("the sign-in did not return a code")?,
        device_code: json_string(body, "device_code")
            .ok_or("the sign-in did not return a device code")?,
        verification_uri: json_string(body, "verification_uri")
            .unwrap_or_else(|| "https://microsoft.com/devicelogin".into()),
        interval: json_number(body, "interval").unwrap_or(5),
        expires_in: json_number(body, "expires_in").unwrap_or(900),
    })
}

pub fn parse_token(body: &str) -> Result<Tokens, TokenWait> {
    if let Some(err) = json_string(body, "error") {
        if err == "authorization_pending" || err == "slow_down" {
            return Err(TokenWait::Pending);
        }
        let detail = json_string(body, "error_description").unwrap_or(err);
        return Err(TokenWait::Failed(shorten(&detail)));
    }
    let access = json_string(body, "access_token")
        .ok_or_else(|| TokenWait::Failed("the sign-in did not return an access token".into()))?;
    let refresh = json_string(body, "refresh_token").unwrap_or_default();
    Ok(Tokens {
        access_token: access,
        refresh_token: refresh,
    })
}

pub fn well_known_folder(name: &str) -> &str {
    match name {
        "inbox" => "inbox",
        "sent" | "sentitems" => "sentitems",
        "drafts" => "drafts",
        "junk" | "junkemail" => "junkemail",
        "trash" | "deleted" | "deleteditems" => "deleteditems",
        other => other,
    }
}

pub fn parse_folders(body: &str) -> Result<Vec<GraphFolder>, String> {
    if let Some(err) = graph_error(body) {
        return Err(err);
    }
    let mut out = Vec::new();
    for object in json_objects(body, "value") {
        let Some(id) = json_string(&object, "id") else {
            continue;
        };
        out.push(GraphFolder {
            id,
            name: json_string(&object, "displayName").unwrap_or_default(),
            unread: json_number(&object, "unreadItemCount")
                .map(|n| n.to_string())
                .unwrap_or_default(),
        });
    }
    Ok(out)
}

pub fn parse_messages(body: &str) -> Result<Vec<GraphMessage>, String> {
    if let Some(err) = graph_error(body) {
        return Err(err);
    }
    let mut out = Vec::new();
    for object in json_objects(body, "value") {
        if let Some(message) = one_message(&object) {
            out.push(message);
        }
    }
    Ok(out)
}

pub fn parse_message(body: &str) -> Result<GraphMessage, String> {
    if let Some(err) = graph_error(body) {
        return Err(err);
    }
    one_message(body).ok_or_else(|| "the message had no id".into())
}

pub fn send_body(to: &str, subject: &str, text: &str) -> String {
    let mut out = String::from("{\"message\":{\"subject\":");
    out.push_str(&json_escape(subject));
    out.push_str(",\"body\":{\"contentType\":\"Text\",\"content\":");
    out.push_str(&json_escape(text));
    out.push_str("},\"toRecipients\":[{\"emailAddress\":{\"address\":");
    out.push_str(&json_escape(to));
    out.push_str("}}]},\"saveToSentItems\":true}");
    out
}

pub fn plain_text(content_type: &str, content: &str) -> String {
    if content_type.eq_ignore_ascii_case("html") {
        strip_tags(content)
    } else {
        content.to_string()
    }
}

pub fn account_file(email: &str, client_id: &str, refresh_token: &str) -> String {
    format!(
        "user={email}\nauth=xoauth2\nprotocol=graph\nrefresh_token={refresh_token}\nclient_id={client_id}\nscope={GRAPH_SCOPE}\ntoken={TOKEN_URL}\n"
    )
}

pub fn account_name(email: &str) -> Result<String, String> {
    let (local, domain) = email
        .split_once('@')
        .ok_or_else(|| format!("{email} is not an email address"))?;
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return Err(format!("{email} is not an email address"));
    }
    let name: String = local
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() {
        return Err(format!("{email} is not an email address"));
    }
    Ok(name)
}

/// Ask Microsoft for a device code, wait until it is approved, and write the
/// account file. The refresh token is written to disk and is not returned.
pub fn begin(client_id: &str) -> Result<DevicePrompt, String> {
    let started = https_post(
        TOKEN_HOST,
        DEVICE_PATH,
        "application/x-www-form-urlencoded",
        &device_body(client_id),
    )?;
    parse_device(&started)
}

pub fn poll_once(client_id: &str, device_code: &str) -> Result<Tokens, TokenWait> {
    let body = https_post(
        TOKEN_HOST,
        TOKEN_PATH,
        "application/x-www-form-urlencoded",
        &poll_body(client_id, device_code),
    )
    .map_err(TokenWait::Failed)?;
    parse_token(&body)
}

pub fn login(email: &str, dir: &Path) -> Result<PathBuf, String> {
    let client_id = outlook_client_id()?;
    let name = account_name(email)?;
    let started = https_post(
        TOKEN_HOST,
        DEVICE_PATH,
        "application/x-www-form-urlencoded",
        &device_body(&client_id),
    )?;
    let prompt = parse_device(&started)?;
    println!(
        "Open {} and enter {}",
        prompt.verification_uri, prompt.user_code
    );
    let wait = Duration::from_secs(prompt.interval.max(1));
    let rounds = (prompt.expires_in / prompt.interval.max(1)).clamp(1, 180);
    let mut tokens = None;
    for _ in 0..rounds {
        thread::sleep(wait);
        let body = https_post(
            TOKEN_HOST,
            TOKEN_PATH,
            "application/x-www-form-urlencoded",
            &poll_body(&client_id, &prompt.device_code),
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
        account_file(email, &client_id, &tokens.refresh_token),
    )
    .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    }
    Ok(path)
}

pub fn list_folder(
    account: &Account,
    folder: &str,
    count: usize,
) -> Result<Vec<GraphMessage>, String> {
    let token = access(account)?;
    let folder = well_known_folder(folder);
    let path = format!(
        "/v1.0/me/mailFolders/{}/messages?$top={}&$select=id,subject,from,receivedDateTime,bodyPreview&$orderby=receivedDateTime%20desc",
        urlencode(folder),
        count.max(1)
    );
    let body = https("GET", GRAPH_HOST, &path, None, Some(&token))?;
    parse_messages(&body)
}

pub fn read_message(account: &Account, id: &str) -> Result<String, String> {
    let token = access(account)?;
    let path = format!(
        "/v1.0/me/messages/{}?$select=id,subject,from,receivedDateTime,bodyPreview,body",
        urlencode(id)
    );
    let body = https("GET", GRAPH_HOST, &path, None, Some(&token))?;
    let message = parse_message(&body)?;
    if message.subject.is_empty() && message.body.trim().is_empty() && message.from_email.is_empty()
    {
        return Err(format!("no message {id}"));
    }
    let who = if message.from_name.is_empty() {
        message.from_email.clone()
    } else if message.from_email.is_empty() {
        message.from_name.clone()
    } else {
        format!("{} <{}>", message.from_name, message.from_email)
    };
    Ok(format!(
        "From: {who}\nDate: {}\nSubject: {}\n\n{}",
        message.date, message.subject, message.body
    ))
}

/// Names on one message. A Junk or Deleted message is marked closed and is not downloaded.
pub fn attachment_lines(account: &Account, id: &str) -> Result<String, String> {
    let token = access(account)?;
    let blocked = folder_blocks_attachments(&token, id)?;
    let files = attachment_files(&token, id)?;
    if files.is_empty() {
        return Ok("no attachments".into());
    }
    let mut lines = Vec::new();
    if blocked {
        lines
            .push("this message is in Junk or Deleted, so its attachments stay closed".to_string());
    }
    for file in &files {
        lines.push(crate::attach::list_line(file));
    }
    Ok(lines.join("\n"))
}

/// The text of one pdf or text file. Other files, and files on Junk or Deleted mail, are refused.
pub fn attachment_text(account: &Account, id: &str, name: &str) -> Result<String, String> {
    let token = access(account)?;
    let blocked = folder_blocks_attachments(&token, id)?;
    let files = attachment_files(&token, id)?;
    let file = crate::attach::pick(&files, name)?;
    if let Some(why) = crate::attach::refuse(file, blocked) {
        return Err(format!("{}: {why}", file.name));
    }
    if file.id.is_empty() {
        return Err(format!("{} has no id", file.name));
    }
    let bytes = attachment_bytes(&token, id, &file.id)?;
    let text = crate::attach::text_of(&file.name, &file.mime, &bytes)?;
    Ok(format!("{}\n\n{text}", file.name))
}

fn attachment_files(token: &str, id: &str) -> Result<Vec<crate::attach::File>, String> {
    let path = format!(
        "/v1.0/me/messages/{}/attachments?$select=id,name,contentType,size,isInline",
        urlencode(id)
    );
    let body = https("GET", GRAPH_HOST, &path, None, Some(token))?;
    if let Some(err) = graph_error(&body) {
        return Err(err);
    }
    Ok(crate::attach::parse_list(&body))
}

fn folder_blocks_attachments(token: &str, id: &str) -> Result<bool, String> {
    let path = format!("/v1.0/me/messages/{}?$select=parentFolderId", urlencode(id));
    let body = https("GET", GRAPH_HOST, &path, None, Some(token))?;
    if let Some(err) = graph_error(&body) {
        return Err(err);
    }
    let parent = json_string(&body, "parentFolderId").unwrap_or_default();
    let junk = well_known_folder_id(token, "junkemail");
    let deleted = well_known_folder_id(token, "deleteditems");
    Ok(crate::attach::blocked_folder(
        &parent,
        junk.as_deref(),
        deleted.as_deref(),
    ))
}

fn well_known_folder_id(token: &str, name: &str) -> Option<String> {
    let path = format!("/v1.0/me/mailFolders/{name}?$select=id");
    let body = https("GET", GRAPH_HOST, &path, None, Some(token)).ok()?;
    json_string(&body, "id")
}

fn attachment_bytes(token: &str, message: &str, file: &str) -> Result<Vec<u8>, String> {
    let path = format!(
        "/v1.0/me/messages/{}/attachments/{}",
        urlencode(message),
        urlencode(file)
    );
    let body = https("GET", GRAPH_HOST, &path, None, Some(token))?;
    if let Some(err) = graph_error(&body) {
        return Err(err);
    }
    let encoded = json_string(&body, "contentBytes").ok_or("the attachment has no bytes")?;
    crate::proto::b64_decode(&encoded)
}

pub fn list_folders(account: &Account) -> Result<Vec<GraphFolder>, String> {
    let token = access(account)?;
    let body = https(
        "GET",
        GRAPH_HOST,
        "/v1.0/me/mailFolders?$top=50&$select=id,displayName,unreadItemCount",
        None,
        Some(&token),
    )?;
    parse_folders(&body)
}

pub fn send(account: &Account, to: &str, subject: &str, text: &str) -> Result<(), String> {
    let token = access(account)?;
    let payload = send_body(to, subject, text);
    let body = https(
        "POST",
        GRAPH_HOST,
        "/v1.0/me/sendMail",
        Some(("application/json", &payload)),
        Some(&token),
    )?;
    if let Some(err) = graph_error(&body) {
        return Err(err);
    }
    Ok(())
}

fn access(account: &Account) -> Result<String, String> {
    let mut body = format!(
        "client_id={}&refresh_token={}&grant_type=refresh_token",
        urlencode(&account.client_id),
        urlencode(&account.refresh_token)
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
    match parse_token(&reply) {
        Ok(tokens) => Ok(tokens.access_token),
        Err(TokenWait::Failed(err)) => Err(format!("the mail sign-in failed: {err}")),
        Err(TokenWait::Pending) => Err("the mail sign-in is still waiting".into()),
    }
}

fn one_message(object: &str) -> Option<GraphMessage> {
    let id = json_string(object, "id")?;
    let mail = object
        .find("\"emailAddress\"")
        .map(|at| &object[at..])
        .unwrap_or(object);
    let content_type = json_string(object, "contentType").unwrap_or_default();
    let content = json_string(object, "content").unwrap_or_default();
    let preview = json_string(object, "bodyPreview").unwrap_or_default();
    let from_html = plain_text(&content_type, &content);
    // A quoted attribute used to end the string early, so a long HTML body could come back empty.
    // The preview is the text when that happens, and also when the HTML has not arrived.
    let body = if !from_html.trim().is_empty()
        && from_html.split_whitespace().count() >= preview.split_whitespace().count()
    {
        from_html
    } else {
        preview
    };
    Some(GraphMessage {
        id,
        from_name: json_string(mail, "name").unwrap_or_default(),
        from_email: json_string(mail, "address").unwrap_or_default(),
        subject: json_string(object, "subject").unwrap_or_default(),
        date: json_string(object, "receivedDateTime").unwrap_or_default(),
        body,
    })
}

fn graph_error(body: &str) -> Option<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.contains("\"value\"") || !trimmed.contains("\"error\"") {
        return None;
    }
    if matches!(
        json_string(trimmed, "error").as_deref(),
        Some("authorization_pending" | "slow_down")
    ) {
        return None;
    }
    let message = json_string(trimmed, "message")
        .or_else(|| json_string(trimmed, "error_description"))
        .or_else(|| json_string(trimmed, "code"))
        .unwrap_or_else(|| "the mail server refused the request".into());
    Some(shorten(&message))
}

fn json_objects(body: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\"");
    let Some(at) = body.find(&needle) else {
        return Vec::new();
    };
    let Some(start) = body[at..].find('[') else {
        return Vec::new();
    };
    let mut rest = &body[at + start + 1..];
    let mut out = Vec::new();
    while let Some(open) = rest.find('{') {
        let mut depth = 0;
        let mut end = None;
        for (i, c) in rest[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(open + i + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        out.push(rest[open..end].to_string());
        rest = &rest[end..];
    }
    out
}

fn json_number(body: &str, key: &str) -> Option<u64> {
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

fn json_escape(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => tag = true,
            '>' => {
                tag = false;
                out.push(' ');
            }
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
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
    fn the_device_request_uses_the_office_client() {
        let body = device_body("test-client");
        assert!(body.contains("test-client"));
        assert!(body.contains("Mail.ReadWrite"));
        assert!(body.contains("Mail.Send"));
        assert!(body.contains("offline_access"));
        assert_eq!(EWS_URL, "https://outlook.office365.com/EWS/Exchange.asmx");
    }

    #[test]
    fn a_device_prompt_keeps_the_code_the_owner_types() {
        let raw = r#"{"user_code":"ABCD-EFGH","device_code":"secret-device","verification_uri":"https://microsoft.com/devicelogin","expires_in":900,"interval":5}"#;
        let prompt = parse_device(raw).unwrap();
        assert_eq!(prompt.user_code, "ABCD-EFGH");
        assert_eq!(prompt.device_code, "secret-device");
        assert_eq!(prompt.interval, 5);
    }

    #[test]
    fn a_pending_poll_is_not_a_failure() {
        let raw = r#"{"error":"authorization_pending","error_description":"wait"}"#;
        assert_eq!(parse_token(raw).unwrap_err(), TokenWait::Pending);
        let ready = r#"{"access_token":"at","refresh_token":"rt","token_type":"Bearer"}"#;
        let tokens = parse_token(ready).unwrap();
        assert_eq!(tokens.access_token, "at");
        assert_eq!(tokens.refresh_token, "rt");
    }

    #[test]
    fn a_message_list_keeps_the_graph_id() {
        let raw = r#"{"value":[{"id":"AAMk","subject":"Hello","receivedDateTime":"2026-12-05T08:00:00Z","from":{"emailAddress":{"name":"Ada","address":"ada@example.com"}},"bodyPreview":"hi"}]}"#;
        let rows = parse_messages(raw).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "AAMk");
        assert_eq!(rows[0].subject, "Hello");
        assert_eq!(rows[0].from_email, "ada@example.com");
        assert_eq!(rows[0].from_name, "Ada");
        assert_eq!(rows[0].body, "hi");
    }

    #[test]
    fn html_mail_becomes_text() {
        let raw = r#"{"id":"1","subject":"Hi","body":{"contentType":"html","content":"<p>Hello <b>there</b></p>"},"from":{"emailAddress":{"name":"Ada","address":"ada@example.com"}}}"#;
        let message = parse_message(raw).unwrap();
        assert_eq!(message.body, "Hello there");
        let quoted = r#"{"id":"1","subject":"Hi","bodyPreview":"Hello there","body":{"contentType":"html","content":"<p>Hello <a href=\"https://example.com\">there</a></p>"}}"#;
        let message = parse_message(quoted).unwrap();
        assert_eq!(message.body, "Hello there");
    }

    #[test]
    fn a_send_body_quotes_the_text() {
        let body = send_body("a@b.c", "Re: \"hi\"", "line\n2");
        assert!(body.contains(r#""subject":"Re: \"hi\"""#));
        assert!(body.contains(r#""content":"line\n2""#));
        assert!(body.contains(r#""address":"a@b.c""#));
        assert!(!body.contains("access_token"));
    }

    #[test]
    fn a_graph_error_object_is_the_message() {
        let raw = r#"{"error":{"code":"ErrorAccessDenied","message":"Access is denied."}}"#;
        assert_eq!(parse_messages(raw).unwrap_err(), "Access is denied.");
    }

    #[test]
    fn folders_and_the_account_file() {
        let raw = r#"{"value":[{"id":"inbox-id","displayName":"Inbox","unreadItemCount":3}]}"#;
        let folders = parse_folders(raw).unwrap();
        assert_eq!(folders[0].name, "Inbox");
        assert_eq!(folders[0].unread, "3");
        assert_eq!(well_known_folder("trash"), "deleteditems");
        let file = account_file("user@example.com", "test-client", "rt");
        assert!(file.contains("protocol=graph"));
        assert!(file.contains("client_id=test-client"));
        assert!(file.contains("refresh_token=rt"));
        assert_eq!(account_name("user@example.com").unwrap(), "user");
    }
}
