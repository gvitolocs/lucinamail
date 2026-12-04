//! One mailbox, from a file under the mail directory. The password stays in that file.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub user: String,
    pub password: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
}

pub fn mail_dir() -> PathBuf {
    std::env::var_os("LUCINAMAIL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/lucina/mail"))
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
            "imap" => imap = value,
            "smtp" => smtp = value,
            other => return Err(format!("line {}: unknown key {other}", n + 1)),
        }
    }
    let (imap_host, imap_port) = split_host(&imap, 993)?;
    let (smtp_host, smtp_port) = split_host(&smtp, 465)?;
    Ok(Account {
        name: name.to_string(),
        user: user.ok_or("missing user")?,
        password: password.ok_or("missing password")?,
        imap_host,
        imap_port,
        smtp_host,
        smtp_port,
    })
}

fn split_host(value: &str, default_port: u16) -> Result<(String, u16), String> {
    match value.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            let port: u16 = port
                .parse()
                .map_err(|_| format!("bad port in {value}"))?;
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
    }
}
