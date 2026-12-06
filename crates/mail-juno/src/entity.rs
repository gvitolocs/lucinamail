//! An entity is someone who may use a few of the mailboxes on this machine.
//!
//! The person at the computer, with no entity set, can use every account. An
//! entity is a `<name>.entity` file. Each line names one address and the
//! actions that entity may do with it. An address that is not listed is not
//! there for that entity, and an action that is not listed is refused.

use std::fs;
use std::path::Path;

use crate::account::{self, Account};

/// What an entity may do with one address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    List,
    Read,
    Send,
    Folders,
}

impl Action {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "list" => Some(Self::List),
            "read" => Some(Self::Read),
            "send" => Some(Self::Send),
            "folders" => Some(Self::Folders),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Read => "read",
            Self::Send => "send",
            Self::Folders => "folders",
        }
    }

    /// The Lucina tools this action unlocks. Reading a message also allows a
    /// pdf or a text file attached to it. The order is stable.
    pub fn tools(self) -> &'static [&'static str] {
        match self {
            Self::List => &["mail_list"],
            Self::Read => &["mail_read", "mail_attachment"],
            Self::Send => &["mail_send"],
            Self::Folders => &["mail_folders"],
        }
    }
}

/// Every action, in the order a grant file and a capability line use.
pub const ACTIONS: [Action; 4] = [Action::List, Action::Read, Action::Send, Action::Folders];

/// Lucina tool names for these actions, with duplicates removed, in [`ACTIONS`] order.
pub fn tool_names(actions: &[Action]) -> Vec<&'static str> {
    let mut names = Vec::new();
    for action in ACTIONS {
        if !actions.contains(&action) {
            continue;
        }
        for tool in action.tools() {
            if !names.contains(tool) {
                names.push(*tool);
            }
        }
    }
    names
}

/// One address, and the actions granted for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub address: String,
    pub actions: Vec<Action>,
}

/// A named principal and the addresses it may touch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entity {
    pub name: String,
    pub grants: Vec<Grant>,
}

impl Entity {
    pub fn parse(name: &str, text: &str) -> Result<Self, String> {
        let mut grants: Vec<Grant> = Vec::new();
        for (n, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut words = line.split_whitespace();
            let key = words.next().unwrap_or("");
            if key != "grant" {
                return Err(format!("line {}: expected grant", n + 1));
            }
            let address = words
                .next()
                .ok_or_else(|| format!("line {}: grant needs an address", n + 1))?;
            if address.contains('/') || address.contains('\\') {
                return Err(format!("line {}: bad address", n + 1));
            }
            let mut actions = Vec::new();
            for word in words {
                let action = Action::parse(word)
                    .ok_or_else(|| format!("line {}: unknown action {word}", n + 1))?;
                if !actions.contains(&action) {
                    actions.push(action);
                }
            }
            if actions.is_empty() {
                return Err(format!("line {}: grant needs an action", n + 1));
            }
            if let Some(existing) = grants.iter_mut().find(|g| same(&g.address, address)) {
                for action in actions {
                    if !existing.actions.contains(&action) {
                        existing.actions.push(action);
                    }
                }
            } else {
                grants.push(Grant {
                    address: address.to_string(),
                    actions,
                });
            }
        }
        Ok(Self {
            name: name.to_string(),
            grants,
        })
    }

    pub fn allows(&self, account: &Account, action: Action) -> bool {
        self.grants.iter().any(|grant| {
            (same(&grant.address, &account.user) || same(&grant.address, &account.name))
                && grant.actions.contains(&action)
        })
    }

    pub fn require(&self, account: &Account, action: Action) -> Result<(), String> {
        if self.allows(account, action) {
            Ok(())
        } else {
            Err(format!(
                "{} may not {} {}",
                self.name,
                action.name(),
                account.user
            ))
        }
    }
}

/// No entity: every account and every action. An entity: only its grants.
#[derive(Clone, Debug)]
pub struct Scope {
    pub entity: Option<Entity>,
}

impl Scope {
    pub fn owner() -> Self {
        Self { entity: None }
    }

    pub fn named(dir: &Path, name: &str) -> Result<Self, String> {
        Ok(Self {
            entity: Some(load_named(dir, name)?),
        })
    }

    pub fn require(&self, account: &Account, action: Action) -> Result<(), String> {
        match &self.entity {
            None => Ok(()),
            Some(entity) => entity.require(account, action),
        }
    }

    pub fn visible<'a>(&self, accounts: Vec<Account>) -> Vec<Account> {
        let Some(entity) = &self.entity else {
            return accounts;
        };
        accounts
            .into_iter()
            .filter(|account| entity.grants.iter().any(|grant| covers(grant, account)))
            .collect()
    }
}

fn covers(grant: &Grant, account: &Account) -> bool {
    same(&grant.address, &account.user) || same(&grant.address, &account.name)
}

fn same(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

pub fn render(entity: &Entity) -> String {
    let mut text = String::from("# LuciMail entity\n");
    for grant in &entity.grants {
        text.push_str("grant ");
        text.push_str(&grant.address);
        for action in ACTIONS {
            if grant.actions.contains(&action) {
                text.push(' ');
                text.push_str(action.name());
            }
        }
        text.push('\n');
    }
    text
}

pub fn save(dir: &Path, entity: &Entity) -> Result<std::path::PathBuf, String> {
    if !valid_name(&entity.name) {
        return Err(format!("bad entity name {}", entity.name));
    }
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("{}.entity", entity.name));
    fs::write(&path, render(entity)).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(path)
}

pub fn add_grant(
    dir: &Path,
    name: &str,
    address: &str,
    actions: &[Action],
) -> Result<Entity, String> {
    if !valid_name(name) {
        return Err(format!("bad entity name {name}"));
    }
    let mut entity = load_named(dir, name).unwrap_or(Entity {
        name: name.to_string(),
        grants: Vec::new(),
    });
    let line = format!(
        "grant {address} {}",
        actions
            .iter()
            .map(|a| a.name())
            .collect::<Vec<_>>()
            .join(" ")
    );
    let parsed = Entity::parse(name, &line)?;
    let grant = parsed
        .grants
        .into_iter()
        .next()
        .ok_or("grant needs an action")?;
    if let Some(existing) = entity
        .grants
        .iter_mut()
        .find(|g| same(&g.address, &grant.address))
    {
        for action in grant.actions {
            if !existing.actions.contains(&action) {
                existing.actions.push(action);
            }
        }
    } else {
        entity.grants.push(grant);
    }
    save(dir, &entity)?;
    Ok(entity)
}

/// Replace what an entity may do with one address. The actions named here are
/// the whole set: one that is left out is no longer granted.
pub fn set_grant(
    dir: &Path,
    name: &str,
    address: &str,
    actions: &[Action],
) -> Result<Entity, String> {
    if !valid_name(name) {
        return Err(format!("bad entity name {name}"));
    }
    let mut entity = load_named(dir, name)?;
    let line = format!(
        "grant {address} {}",
        actions
            .iter()
            .map(|a| a.name())
            .collect::<Vec<_>>()
            .join(" ")
    );
    let parsed = Entity::parse(name, &line)?;
    let grant = parsed
        .grants
        .into_iter()
        .next()
        .ok_or("grant needs an action")?;
    if let Some(existing) = entity
        .grants
        .iter_mut()
        .find(|g| same(&g.address, &grant.address))
    {
        existing.actions = grant.actions;
    } else {
        entity.grants.push(grant);
    }
    save(dir, &entity)?;
    Ok(entity)
}

/// Take an address off an entity. The mailbox file, if there is one, stays.
pub fn remove_grant(dir: &Path, name: &str, address: &str) -> Result<Entity, String> {
    if !valid_name(name) {
        return Err(format!("bad entity name {name}"));
    }
    if address.contains('/') || address.contains('\\') || address.trim().is_empty() {
        return Err("bad address".into());
    }
    let mut entity = load_named(dir, name)?;
    let before = entity.grants.len();
    entity.grants.retain(|grant| !same(&grant.address, address));
    if entity.grants.len() == before {
        return Err(format!("no address {address}"));
    }
    save(dir, &entity)?;
    Ok(entity)
}

/// One capability line: address, account file name, connected or missing, then
/// the Lucina tools that address unlocks.
pub fn capability_line(
    address: &str,
    account_name: &str,
    connected: bool,
    actions: &[Action],
) -> String {
    let state = if connected { "connected" } else { "missing" };
    format!(
        "{address}\t{account_name}\t{state}\t{}",
        tool_names(actions).join(" ")
    )
}

/// What the current scope may do. The owner may use every signed-in mailbox.
/// An entity may use only the addresses on its grants, including one that is
/// not signed in yet.
pub fn capability_lines(scope: &Scope, accounts: &[Account]) -> Vec<String> {
    match &scope.entity {
        None => accounts
            .iter()
            .map(|account| capability_line(&account.user, &account.name, true, &ACTIONS))
            .collect(),
        Some(entity) => entity
            .grants
            .iter()
            .map(|grant| {
                let account = accounts.iter().find(|account| covers(grant, account));
                capability_line(
                    &grant.address,
                    account.map(|account| account.name.as_str()).unwrap_or(""),
                    account.is_some(),
                    &grant.actions,
                )
            })
            .collect(),
    }
}

pub fn load_named(dir: &Path, name: &str) -> Result<Entity, String> {
    if !valid_name(name) {
        return Err(format!("bad entity name {name}"));
    }
    let path = dir.join(format!("{name}.entity"));
    let text = fs::read_to_string(&path).map_err(|_| format!("no entity {name}"))?;
    Entity::parse(name, &text).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn load_all(dir: &Path) -> Result<Vec<Entity>, String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let mut entities = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("entity") {
            continue;
        }
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("entity")
            .to_string();
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        entities.push(Entity::parse(&name, &text).map_err(|e| format!("{}: {e}", path.display()))?);
    }
    entities.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entities)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

/// Resolve the scope and the command words. `--entity` may lead the command.
pub fn command_words() -> Result<(Scope, Vec<String>), String> {
    let mut args = std::env::args().skip(1);
    let mut words = Vec::new();
    let mut from_flag = None;
    while let Some(arg) = args.next() {
        if arg == "--entity" {
            let name = args.next().ok_or("--entity needs a name")?;
            if from_flag.is_some() {
                return Err("--entity was given twice".into());
            }
            from_flag = Some(name);
            continue;
        }
        words.push(arg);
        words.extend(args);
        break;
    }
    let from_env = std::env::var("LUCIMAIL_ENTITY")
        .ok()
        .filter(|s| !s.is_empty());
    if let (Some(flag), Some(env)) = (&from_flag, &from_env) {
        if !same(flag, env) {
            return Err(format!("entity is already {env}"));
        }
    }
    let name = from_flag.or(from_env);
    let scope = match name {
        Some(name) => Scope::named(&account::mail_dir(), &name)?,
        None => Scope::owner(),
    };
    Ok((scope, words))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(name: &str, user: &str) -> Account {
        Account {
            name: name.into(),
            user: user.into(),
            auth: "password".into(),
            password: String::new(),
            refresh_token: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            protocol: "imap".into(),
            scope: String::new(),
            token_host: "example.com".into(),
            token_path: "/token".into(),
            imap_host: "imap.example.com".into(),
            imap_port: 993,
            smtp_host: "smtp.example.com".into(),
            smtp_port: 465,
        }
    }

    #[test]
    fn an_entity_sees_only_the_addresses_it_was_given() {
        let entity = Entity::parse(
            "shop",
            "grant contact@example.com list read\ngrant admin@example.com send\n",
        )
        .unwrap();
        let contact = account("contact", "contact@example.com");
        let admin = account("admin", "admin@example.com");
        let other = account("other", "other@example.com");
        assert!(entity.allows(&contact, Action::List));
        assert!(entity.allows(&contact, Action::Read));
        assert!(!entity.allows(&contact, Action::Send));
        assert!(entity.allows(&admin, Action::Send));
        assert!(!entity.allows(&admin, Action::Read));
        assert!(!entity.allows(&other, Action::List));
        let scope = Scope {
            entity: Some(entity),
        };
        let visible = scope.visible(vec![contact, admin, other]);
        assert_eq!(visible.len(), 2);
    }

    #[test]
    fn a_second_grant_for_the_same_address_adds_the_action() {
        let entity = Entity::parse(
            "desk",
            "grant Ada@Example.com list\ngrant ada@example.com read\n",
        )
        .unwrap();
        assert_eq!(entity.grants.len(), 1);
        let ada = account("ada", "ada@example.com");
        assert!(entity.allows(&ada, Action::List));
        assert!(entity.allows(&ada, Action::Read));
    }

    #[test]
    fn a_bad_line_is_refused() {
        assert!(Entity::parse("x", "allow all\n").is_err());
        assert!(Entity::parse("x", "grant user@example.com fly\n").is_err());
        assert!(Entity::parse("x", "grant user@example.com\n").is_err());
    }

    #[test]
    fn a_saved_entity_comes_back_with_the_same_grants() {
        let root = std::env::temp_dir().join(format!("lucimail-entity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert!(load_all(&root).unwrap().is_empty());
        add_grant(
            &root,
            "Desk",
            "ada@example.com",
            &[Action::List, Action::Read],
        )
        .unwrap();
        let loaded = load_named(&root, "Desk").unwrap();
        assert!(loaded.allows(&account("desk", "ada@example.com"), Action::Read));
        assert!(!loaded.allows(&account("desk", "ada@example.com"), Action::Send));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_owner_is_not_an_entity_and_sees_every_account() {
        let scope = Scope::owner();
        let accounts = vec![account("a", "a@example.com"), account("b", "b@example.com")];
        assert_eq!(scope.visible(accounts).len(), 2);
        assert!(scope
            .require(&account("a", "a@example.com"), Action::Send)
            .is_ok());
    }

    #[test]
    fn setting_capabilities_replaces_them_and_removing_an_address_drops_it() {
        let root = std::env::temp_dir().join(format!("lucimail-grant-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        save(
            &root,
            &Entity {
                name: "Desk".into(),
                grants: Vec::new(),
            },
        )
        .unwrap();
        set_grant(
            &root,
            "Desk",
            "ada@example.com",
            &[Action::List, Action::Read, Action::Send],
        )
        .unwrap();
        set_grant(&root, "Desk", "ada@example.com", &[Action::Send]).unwrap();
        let loaded = load_named(&root, "Desk").unwrap();
        let ada = account("ada", "ada@example.com");
        assert!(loaded.allows(&ada, Action::Send));
        assert!(!loaded.allows(&ada, Action::List));
        assert!(!loaded.allows(&ada, Action::Read));
        remove_grant(&root, "Desk", "Ada@Example.com").unwrap();
        assert!(load_named(&root, "Desk").unwrap().grants.is_empty());
        assert!(remove_grant(&root, "Desk", "ada@example.com").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_capability_line_names_the_lucina_tools_for_that_address() {
        let entity = Entity::parse("desk", "grant ada@example.com list read\n").unwrap();
        let scope = Scope {
            entity: Some(entity),
        };
        let signed_in = account("ada", "ada@example.com");
        let lines = capability_lines(&scope, &[signed_in]);
        assert_eq!(
            lines,
            vec![
                "ada@example.com\tada\tconnected\tmail_list mail_read mail_attachment".to_string()
            ]
        );
        let missing = capability_lines(
            &Scope {
                entity: Some(Entity::parse("desk", "grant bea@example.com send\n").unwrap()),
            },
            &[],
        );
        assert_eq!(
            missing,
            vec!["bea@example.com\t\tmissing\tmail_send".to_string()]
        );
        let owner = capability_lines(&Scope::owner(), &[account("ada", "ada@example.com")]);
        assert_eq!(
            owner,
            vec!["ada@example.com\tada\tconnected\tmail_list mail_read mail_attachment mail_send mail_folders"
                .to_string()]
        );
    }
}
