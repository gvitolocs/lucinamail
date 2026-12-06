//! One mailbox, from a file under the mail directory. The password stays in that file.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub user: String,
    /// `password` or `xoauth2`.
    pub auth: String,
    pub password: String,
    pub refresh_token: String,
    pub client_id: String,
    pub client_secret: String,
    /// `imap` or `graph`. Graph is Outlook.
    pub protocol: String,
    /// Space-separated scopes sent when refreshing a Graph token.
    pub scope: String,
    /// Host and path of the OAuth token endpoint. Gmail is the default.
    pub token_host: String,
    pub token_path: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
}

/// Where account files live. `LUCIMAIL_DIR` wins. On Juno, where
/// `/data/lucina` exists, the folder is `/data/lucina/mail`. A desktop install
/// uses its own folder and does not look there.
pub fn mail_dir() -> PathBuf {
    let override_dir =
        std::env::var_os("LUCIMAIL_DIR").or_else(|| std::env::var_os("LUCINAMAIL_DIR"));
    let host = this_host();
    let chosen = choose_mail_dir(
        override_dir.as_deref(),
        std::env::var_os("APPDATA").as_deref(),
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .as_deref(),
        host,
    );
    if override_dir.is_some() {
        return chosen;
    }
    kept_folder(chosen, host)
}

/// Accounts signed in under the previous folder name stay there.
fn kept_folder(chosen: PathBuf, host: Host) -> PathBuf {
    let Some(name) = chosen.file_name().and_then(|n| n.to_str()) else {
        return chosen;
    };
    let old_name = match (host, name) {
        (Host::Linux, "lucimail") => "lucinamail",
        (Host::Mac | Host::Windows, "LuciMail") => "LucinaMail",
        _ => return chosen,
    };
    let old = chosen.with_file_name(old_name);
    if !chosen.exists() && old.exists() {
        old
    } else {
        chosen
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Host {
    Juno,
    Linux,
    Mac,
    Windows,
}

pub fn choose_mail_dir(
    override_dir: Option<&std::ffi::OsStr>,
    appdata: Option<&std::ffi::OsStr>,
    xdg: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    host: Host,
) -> PathBuf {
    if let Some(dir) = override_dir {
        return PathBuf::from(dir);
    }
    match host {
        Host::Juno => PathBuf::from("/data/lucina/mail"),
        Host::Windows => appdata
            .map(|dir| PathBuf::from(dir).join("LuciMail"))
            .unwrap_or_else(|| PathBuf::from("LuciMail")),
        Host::Mac => home
            .map(|dir| {
                PathBuf::from(dir)
                    .join("Library")
                    .join("Application Support")
                    .join("LuciMail")
            })
            .unwrap_or_else(|| PathBuf::from("LuciMail")),
        Host::Linux => {
            if let Some(dir) = xdg {
                PathBuf::from(dir).join("lucimail")
            } else if let Some(dir) = home {
                PathBuf::from(dir).join(".config").join("lucimail")
            } else {
                PathBuf::from("lucimail")
            }
        }
    }
}

fn this_host() -> Host {
    if Path::new("/data/lucina").is_dir() {
        return Host::Juno;
    }
    #[cfg(windows)]
    {
        return Host::Windows;
    }
    #[cfg(target_os = "macos")]
    {
        return Host::Mac;
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Host::Linux
    }
}

pub fn load_all(dir: &Path) -> Result<Vec<Account>, String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let mut accounts = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("account") {
            continue;
        }
        accounts.push(load_file(&path)?);
    }
    accounts.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(accounts)
}

pub fn load_named(dir: &Path, name: &str) -> Result<Account, String> {
    let accounts = load_all(dir)?;
    accounts
        .into_iter()
        .find(|a| a.name == name || a.user == name)
        .ok_or_else(|| format!("no account {name} in {}", dir.display()))
}

fn load_file(path: &Path) -> Result<Account, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("account")
        .to_string();
    parse_account(&name, &text).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn parse_account(name: &str, text: &str) -> Result<Account, String> {
    let mut user = None;
    let mut password = None;
    let mut auth = "password".to_string();
    let mut refresh_token = None;
    let mut client_id = None;
    let mut client_secret = None;
    let mut protocol = "imap".to_string();
    let mut scope = String::new();
    let mut token = "https://oauth2.googleapis.com/token".to_string();
    let mut imap = "imap.gmail.com:993".to_string();
    let mut smtp = "smtp.gmail.com:465".to_string();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("line {}: expected key=value", n + 1))?;
        let value = value.trim().to_string();
        match key.trim() {
            "user" => user = Some(value),
            "password" => password = Some(value),
            "auth" => auth = value,
            "refresh_token" => refresh_token = Some(value),
            "client_id" => client_id = Some(value),
            "client_secret" => client_secret = Some(value),
            "protocol" => protocol = value,
            "scope" => scope = value,
            "token" => token = value,
            "imap" => imap = value,
            "smtp" => smtp = value,
            other => return Err(format!("line {}: unknown key {other}", n + 1)),
        }
    }
    if protocol != "imap" && protocol != "graph" {
        return Err(format!("unknown protocol {protocol}"));
    }
    let (imap_host, imap_port) = split_host(&imap, 993)?;
    let (smtp_host, smtp_port) = split_host(&smtp, 465)?;
    if auth == "xoauth2" {
        refresh_token = refresh_token.or(password.clone());
        if client_id.as_deref().unwrap_or("").is_empty() {
            return Err("xoauth2 needs a client_id".into());
        }
    }
    let (token_host, token_path) = split_url(&token)?;
    Ok(Account {
        name: name.to_string(),
        user: user.ok_or("missing user")?,
        auth: auth.clone(),
        password: if auth == "password" {
            password.ok_or("missing password")?
        } else {
            String::new()
        },
        refresh_token: if auth == "xoauth2" {
            refresh_token.ok_or("missing refresh_token")?
        } else {
            String::new()
        },
        client_id: client_id.unwrap_or_default(),
        client_secret: client_secret.unwrap_or_default(),
        protocol,
        scope,
        token_host,
        token_path,
        imap_host,
        imap_port,
        smtp_host,
        smtp_port,
    })
}

fn split_url(value: &str) -> Result<(String, String), String> {
    let rest = value
        .strip_prefix("https://")
        .ok_or_else(|| format!("token address must be https: {value}"))?;
    let (host, path) = rest
        .split_once('/')
        .ok_or_else(|| format!("token address needs a path: {value}"))?;
    if host.is_empty() || path.is_empty() {
        return Err(format!("token address needs a host and a path: {value}"));
    }
    Ok((host.to_string(), format!("/{path}")))
}

fn split_host(value: &str, default_port: u16) -> Result<(String, u16), String> {
    match value.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            let port: u16 = port.parse().map_err(|_| format!("bad port in {value}"))?;
            Ok((host.to_string(), port))
        }
        _ => Ok((value.to_string(), default_port)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_file_names_the_mailbox() {
        let account = parse_account(
            "vitologiuseppe17",
            "user = vitologiuseppe17@gmail.com\npassword = secret\n# note\nimap = imap.gmail.com:993\n",
        )
        .unwrap();
        assert_eq!(account.user, "vitologiuseppe17@gmail.com");
        assert_eq!(account.password, "secret");
        assert_eq!(account.imap_port, 993);
        assert_eq!(account.smtp_host, "smtp.gmail.com");
        assert_eq!(account.smtp_port, 465);
        assert_eq!(account.auth, "password");
    }

    #[test]
    fn xoauth2_keeps_the_refresh_token_out_of_the_password() {
        let account = parse_account(
            "mylucina20",
            "user=mylucina20@gmail.com\nauth=xoauth2\nrefresh_token=rt\nclient_id=id\nclient_secret=sec\n",
        )
        .unwrap();
        assert_eq!(account.auth, "xoauth2");
        assert_eq!(account.password, "");
        assert_eq!(account.refresh_token, "rt");
        assert_eq!(account.client_id, "id");
        assert_eq!(account.token_host, "oauth2.googleapis.com");
        assert_eq!(account.token_path, "/token");
    }

    #[test]
    fn outlook_can_omit_the_client_secret() {
        let account = parse_account(
            "user",
            "user=user@example.com\nauth=xoauth2\nrefresh_token=rt\nclient_id=id\ntoken=https://login.microsoftonline.com/organizations/oauth2/v2.0/token\nimap=outlook.office365.com:993\nsmtp=smtp.office365.com:587\n",
        )
        .unwrap();
        assert_eq!(account.user, "user@example.com");
        assert_eq!(account.client_secret, "");
        assert_eq!(account.token_host, "login.microsoftonline.com");
        assert_eq!(account.token_path, "/organizations/oauth2/v2.0/token");
        assert_eq!(account.imap_host, "outlook.office365.com");
        assert_eq!(account.smtp_host, "smtp.office365.com");
        assert_eq!(account.smtp_port, 587);
        assert_eq!(account.protocol, "imap");
    }

    #[test]
    fn outlook_graph_keeps_its_scope() {
        let account = parse_account(
            "user",
            "user=user@example.com\nauth=xoauth2\nprotocol=graph\nrefresh_token=rt\nclient_id=id\nscope=offline_access https://graph.microsoft.com/Mail.ReadWrite\ntoken=https://login.microsoftonline.com/common/oauth2/v2.0/token\n",
        )
        .unwrap();
        assert_eq!(account.protocol, "graph");
        assert_eq!(account.user, "user@example.com");
        assert!(account.scope.contains("Mail.ReadWrite"));
        assert_eq!(account.token_host, "login.microsoftonline.com");
    }

    #[test]
    fn the_folder_follows_the_machine() {
        use std::ffi::OsStr;
        let over = OsStr::new("/tmp/box");
        assert_eq!(
            choose_mail_dir(Some(over), None, None, None, Host::Linux),
            PathBuf::from("/tmp/box")
        );
        assert_eq!(
            choose_mail_dir(None, None, None, None, Host::Juno),
            PathBuf::from("/data/lucina/mail")
        );
        assert_eq!(
            choose_mail_dir(
                None,
                None,
                Some(OsStr::new("/xdg")),
                Some(OsStr::new("/home/a")),
                Host::Linux
            ),
            PathBuf::from("/xdg/lucimail")
        );
        assert_eq!(
            choose_mail_dir(None, None, None, Some(OsStr::new("/home/a")), Host::Linux),
            PathBuf::from("/home/a/.config/lucimail")
        );
        assert_eq!(
            choose_mail_dir(None, None, None, Some(OsStr::new("/Users/a")), Host::Mac),
            PathBuf::from("/Users/a/Library/Application Support/LuciMail")
        );
        assert_eq!(
            choose_mail_dir(
                None,
                Some(OsStr::new("C:\\Users\\a\\AppData\\Roaming")),
                None,
                None,
                Host::Windows
            ),
            PathBuf::from("C:\\Users\\a\\AppData\\Roaming").join("LuciMail")
        );
    }
}
