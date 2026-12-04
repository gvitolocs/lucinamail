//! The local grant: the only thing that turns a writer on.
//!
//! A [`Grant`] names write tools and the accounts they may touch, and it comes
//! from a file the user wrote themselves. Nothing in this crate creates one,
//! approves one, or reads one from a keyring or an environment file. Without a
//! grant every writer returns `Unsupported("permission required")`, and mail
//! content cannot change that: it is data, not an authorization.

use crate::tools::{permission_required, ToolName};
use mail_core::{AccountId, MailError, MailResult};
use std::path::Path;

/// How large a grant file may be. Bigger is not a grant, it is a mistake.
pub const MAX_GRANT_FILE_BYTES: u64 = 64 * 1024;

/// Which accounts a grant covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantAccounts {
    /// Every account on this machine. Only written on purpose, with `*`.
    All,
    /// Exactly these accounts.
    Only(Vec<AccountId>),
}

impl GrantAccounts {
    fn covers(&self, account: &AccountId) -> bool {
        match self {
            GrantAccounts::All => true,
            GrantAccounts::Only(list) => list.iter().any(|a| a == account),
        }
    }
}

/// An explicit local authorization for one or more write tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    tools: Vec<ToolName>,
    accounts: GrantAccounts,
    expires_at: Option<i64>,
}

impl Default for Grant {
    /// The default grants nothing.
    fn default() -> Self {
        Self::none()
    }
}

impl Grant {
    /// A grant that authorizes nothing. Pass this to see the denied path.
    pub fn none() -> Self {
        Self {
            tools: Vec::new(),
            accounts: GrantAccounts::Only(Vec::new()),
            expires_at: None,
        }
    }

    /// Build a grant in memory, which is what the desktop app does when the
    /// user clicks "allow" in a dialog. The crate never invents this itself.
    pub fn new(
        tools: impl IntoIterator<Item = ToolName>,
        accounts: GrantAccounts,
        expires_at: Option<i64>,
    ) -> Self {
        let mut list: Vec<ToolName> = tools
            .into_iter()
            .filter(|t| t.is_write())
            .collect::<Vec<_>>();
        list.sort_unstable();
        list.dedup();
        Self {
            tools: list,
            accounts,
            expires_at,
        }
    }

    /// A grant for one write tool on one account, with no expiry.
    pub fn one(tool: ToolName, account: AccountId) -> Self {
        Self::new([tool], GrantAccounts::Only(vec![account]), None)
    }

    /// The tools this grant names.
    pub fn tools(&self) -> impl Iterator<Item = ToolName> + '_ {
        self.tools.iter().copied()
    }

    /// The accounts this grant names.
    pub fn accounts(&self) -> &GrantAccounts {
        &self.accounts
    }

    /// Unix seconds after which the grant stops working, if it has one.
    pub fn expires_at(&self) -> Option<i64> {
        self.expires_at
    }

    /// Whether `tool` may run against `account` at `now`.
    ///
    /// Reads always pass; they need no authorization. A write passes only when
    /// the tool is named, the account is named and the grant has not expired.
    pub fn allows(&self, tool: ToolName, account: &AccountId, now: i64) -> bool {
        if !tool.is_write() {
            return true;
        }
        let expired = self.expires_at.is_some_and(|at| now >= at);
        !expired && self.tools.contains(&tool) && self.accounts.covers(account)
    }

    /// The gate every writer calls. Returns `Unsupported("permission
    /// required")` when the grant does not cover this tool and account.
    pub fn require(&self, tool: ToolName, account: &AccountId, now: i64) -> MailResult<()> {
        if self.allows(tool, account, now) {
            Ok(())
        } else {
            Err(permission_required())
        }
    }

    /// Read and parse the grant file the user created.
    ///
    /// Refuses anything that is not a private regular file: a symlink, a
    /// directory, a file any other user could write, or a file over
    /// [`MAX_GRANT_FILE_BYTES`].
    pub fn load(path: &Path) -> MailResult<Grant> {
        let meta = std::fs::symlink_metadata(path)
            .map_err(|e| MailError::Permanent(format!("grant file unreadable: {e}")))?;
        if !meta.is_file() {
            return Err(MailError::Permanent(
                "grant path is not a regular file".to_string(),
            ));
        }
        if meta.len() > MAX_GRANT_FILE_BYTES {
            return Err(MailError::Permanent("grant file is too large".to_string()));
        }
        check_not_shared(&meta)?;
        let text = std::fs::read_to_string(path)
            .map_err(|e| MailError::Permanent(format!("grant file unreadable: {e}")))?;
        Grant::parse(&text)
    }

    /// The grant file grammar.
    ///
    /// ```text
    /// # one line per rule, no wildcards beyond `account *`
    /// lucinamail-grant v1
    /// tool send_email
    /// account personal
    /// expires 1800000000
    /// ```
    ///
    /// Fails closed: an unknown tool, a read tool, a repeated `expires`, a
    /// mixed `account *` with account ids, or a missing header rejects the
    /// whole file.
    pub fn parse(text: &str) -> MailResult<Grant> {
        let mut tools: Vec<ToolName> = Vec::new();
        let mut accounts: Option<GrantAccounts> = None;
        let mut ids: Vec<AccountId> = Vec::new();
        let mut expires: Option<i64> = None;
        let mut header_seen = false;

        for (index, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if !header_seen {
                if line != "lucinamail-grant v1" {
                    return Err(MailError::Permanent(format!(
                        "grant file must start with `lucinamail-grant v1`, line {}: `{line}`",
                        index + 1
                    )));
                }
                header_seen = true;
                continue;
            }
            let (directive, value) = match line.split_once(char::is_whitespace) {
                Some((d, v)) => (d, v.trim()),
                None => (line, ""),
            };
            match directive {
                "tool" => {
                    let tool = ToolName::parse(value).ok_or_else(|| {
                        MailError::Permanent(format!("unknown tool in grant file: `{value}`"))
                    })?;
                    if !tool.is_write() {
                        return Err(MailError::Permanent(format!(
                            "`{value}` is a read tool and needs no grant"
                        )));
                    }
                    tools.push(tool);
                }
                "account" => {
                    if value == "*" {
                        if accounts.is_some() || !ids.is_empty() {
                            return Err(MailError::Permanent(
                                "grant file mixes `account *` with account ids".to_string(),
                            ));
                        }
                        accounts = Some(GrantAccounts::All);
                    } else if value.is_empty() {
                        return Err(MailError::Permanent(
                            "account line needs an account id or `*`".to_string(),
                        ));
                    } else {
                        if accounts.is_some() {
                            return Err(MailError::Permanent(
                                "grant file mixes `account *` with account ids".to_string(),
                            ));
                        }
                        if value.contains('/') || value.contains(char::is_whitespace) {
                            return Err(MailError::Permanent(format!(
                                "account id is not a plain token: `{value}`"
                            )));
                        }
                        ids.push(AccountId::new(value));
                    }
                }
                "expires" => {
                    if expires.is_some() {
                        return Err(MailError::Permanent(
                            "grant file has more than one expires line".to_string(),
                        ));
                    }
                    let at = value.parse::<i64>().map_err(|_| {
                        MailError::Permanent(format!("expires needs unix seconds: `{value}`"))
                    })?;
                    expires = Some(at);
                }
                other => {
                    return Err(MailError::Permanent(format!(
                        "unknown line in grant file: `{other}`"
                    )))
                }
            }
        }

        if !header_seen {
            return Err(MailError::Permanent(
                "grant file is empty or has no header line".to_string(),
            ));
        }
        tools.sort_unstable();
        tools.dedup();
        ids.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        ids.dedup();
        let accounts = match accounts {
            Some(GrantAccounts::All) => GrantAccounts::All,
            _ if ids.is_empty() => GrantAccounts::Only(Vec::new()),
            _ => GrantAccounts::Only(ids),
        };
        Ok(Grant {
            tools,
            accounts,
            expires_at: expires,
        })
    }
}

#[cfg(unix)]
fn check_not_shared(meta: &std::fs::Metadata) -> MailResult<()> {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(MailError::Permanent(
            "grant file is accessible to other users".to_string(),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_not_shared(_meta: &std::fs::Metadata) -> MailResult<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn account(name: &str) -> AccountId {
        AccountId::new(name)
    }

    #[test]
    fn a_default_grant_authorizes_no_writer() {
        let grant = Grant::default();
        assert!(grant
            .require(ToolName::SendEmail, &account("personal"), 1)
            .is_err());
        assert_eq!(grant.tools().count(), 0);
    }

    #[test]
    fn an_absent_grant_and_an_empty_grant_deny_the_same_way() {
        // There is no ambient approval: nothing in scope means nothing allowed.
        let denied = Grant::none()
            .require(ToolName::CreateLabel, &account("personal"), 1)
            .unwrap_err();
        assert_eq!(denied, permission_required());
        assert_eq!(
            denied.to_string(),
            "unsupported capability: permission required"
        );
    }

    #[test]
    fn a_grant_for_one_tool_does_not_open_the_other_writers() {
        let grant = Grant::one(ToolName::MarkThreadsRead, account("personal"));
        let me = account("personal");
        assert!(grant.allows(ToolName::MarkThreadsRead, &me, 10));
        for tool in [
            ToolName::SendEmail,
            ToolName::ModifyLabels,
            ToolName::CreateLabel,
            ToolName::ComposeEmail,
            ToolName::MarkThreadsUnread,
        ] {
            assert!(!grant.allows(tool, &me, 10), "{tool} leaked");
        }
    }

    #[test]
    fn a_grant_scoped_to_one_account_does_not_reach_another() {
        let grant = Grant::one(ToolName::SendEmail, account("personal"));
        assert!(!grant.allows(ToolName::SendEmail, &account("work"), 10));
        let all = Grant::new(
            [ToolName::SendEmail],
            GrantAccounts::All,
            None,
        );
        assert!(all.allows(ToolName::SendEmail, &account("work"), 10));
    }

    #[test]
    fn an_expired_grant_denies_again() {
        let grant = Grant::new(
            [ToolName::ModifyLabels],
            GrantAccounts::All,
            Some(1_000),
        );
        let me = account("personal");
        assert!(grant.allows(ToolName::ModifyLabels, &me, 999));
        assert!(!grant.allows(ToolName::ModifyLabels, &me, 1_000));
    }

    #[test]
    fn reads_need_no_grant_at_all() {
        let grant = Grant::none();
        for tool in [
            ToolName::GetConnections,
            ToolName::ListThreads,
            ToolName::GetThread,
            ToolName::GetThreadSummary,
            ToolName::GetActiveConnection,
            ToolName::GetCurrentDate,
            ToolName::GetUserLabels,
            ToolName::GetLabel,
        ] {
            assert!(grant.allows(tool, &account("personal"), 10), "{tool}");
        }
    }

    #[test]
    fn a_grant_file_parses_into_the_same_grant_as_code() {
        let text = "# my rules\nlucinamail-grant v1\ntool send_email\ntool send_email\naccount personal\n";
        let from_file = Grant::parse(text).unwrap();
        assert_eq!(from_file, Grant::one(ToolName::SendEmail, account("personal")));
    }

    #[test]
    fn a_grant_file_naming_an_unknown_tool_is_refused_whole() {
        for text in [
            "lucinamail-grant v1\ntool drop_everything\naccount personal\n",
            "lucinamail-grant v1\ntool list_threads\naccount personal\n",
            "lucinamail-grant v1\ntrust yes\n",
            "tool send_email\naccount personal\n",
            "lucinamail-grant v2\ntool send_email\n",
            "lucinamail-grant v1\ntool send_email\nexpires soon\n",
            "lucinamail-grant v1\ntool send_email\naccount *\naccount personal\n",
            "lucinamail-grant v1\ntool send_email\naccount personal\naccount *\n",
            "lucinamail-grant v1\ntool send_email\naccount\n",
            "lucinamail-grant v1\ntool send_email\naccount ../etc\n",
        ] {
            let err = Grant::parse(text).expect_err("must fail closed");
            assert!(matches!(err, MailError::Permanent(_)), "{text} -> {err}");
        }
    }

    #[test]
    fn a_grant_file_that_anyone_else_could_edit_is_refused() {
        let Some(dir) = temp_root() else {
            eprintln!("TMPDIR is not set; refusing to write a grant file elsewhere");
            return;
        };
        let path = dir.join("shared-grant");
        write_file(&path, "lucinamail-grant v1\ntool send_email\naccount *\n", 0o644);
        let err = Grant::load(&path).expect_err("world-readable grant is not a grant");
        assert!(
            matches!(&err, MailError::Permanent(text) if text.contains("other users")),
            "{err}"
        );
        let private = dir.join("private-grant");
        write_file(
            &private,
            "lucinamail-grant v1\ntool send_email\naccount *\n",
            0o600,
        );
        assert!(Grant::load(&private).is_ok());
    }

    #[test]
    fn a_grant_path_that_is_not_a_file_is_refused() {
        let Some(dir) = temp_root() else {
            eprintln!("TMPDIR is not set; refusing to write a grant file elsewhere");
            return;
        };
        let dir = dir.join("grant-is-a-dir");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let err = Grant::load(&dir).unwrap_err();
        assert!(matches!(&err, MailError::Permanent(text) if text.contains("regular file")), "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The lane scratch directory, which is `TMPDIR`. `None` means there is no
    /// scratch path, and a test that needs one does not write anywhere else.
    fn temp_root() -> Option<std::path::PathBuf> {
        let dir = std::path::PathBuf::from(std::env::var("TMPDIR").ok()?).join(format!(
            "mail-mcp-grant-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir)
    }

    fn write_file(path: &std::path::Path, text: &str, mode: u32) {
        let mut file = std::fs::File::create(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
        file.flush().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = mode;
    }
}
