//! LucinaMail. One program for the inbox, one message, and sending.
//! It is part of the Lucina app, and it also installs on its own on Juno, macOS, Linux and Windows.

mod account;
mod attach;
mod desk;
mod dns;
mod entity;
mod gmail;
mod net;
mod outlook;
mod proto;

use std::fs;
use std::process::ExitCode;

use account::{load_all, load_named, mail_dir};
use chrono::{DateTime, Utc};
use entity::{command_words, Action, Scope};
use mail_core::{
    AccountId, FolderKind, Message, MessageBody, MessageKey, MessageSummary, ThreadKey,
};
use proto::Attachment;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lucinamail: {e}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<(), String> {
    let (scope, words) = command_words()?;
    let mut args = words.into_iter();
    match args.next().as_deref() {
        None | Some("status") => status(&scope),
        Some("probe") => {
            println!("{}", net::probe()?);
            Ok(())
        }
        Some("open") => {
            if scope.entity.is_some() {
                return Err("an entity cannot open the desk".into());
            }
            desk::serve(&mail_dir())
        }
        Some("entities") => entities(&scope),
        Some("capabilities") => capabilities(&scope),
        Some("entity") => {
            let name = args.next().ok_or("entity needs a name")?;
            show_entity(&scope, &name)
        }
        Some("list") => {
            let account = args.next();
            let second = args.next();
            let third = args.next();
            let (count, folder) = match second.as_deref() {
                None => (15, None),
                Some(word) if word.chars().all(|c| c.is_ascii_digit()) => (
                    word.parse::<usize>()
                        .map_err(|_| format!("bad count {word}"))?,
                    third,
                ),
                Some(_) => (15, second),
            };
            list(&scope, account.as_deref(), count, folder.as_deref())
        }
        Some("read") => {
            let account = args.next().ok_or("read needs an account and a message")?;
            let id = args.next().ok_or("read needs a message id")?;
            read(&scope, &account, &id)
        }
        Some("attachments") => {
            let account = args
                .next()
                .ok_or("attachments needs an account and a message")?;
            let id = args.next().ok_or("attachments needs a message id")?;
            attachments(&scope, &account, &id)
        }
        Some("attachment") => {
            let account = args
                .next()
                .ok_or("attachment needs an account, a message and a file")?;
            let id = args.next().ok_or("attachment needs a message id")?;
            let name = args.collect::<Vec<_>>().join(" ");
            attachment(&scope, &account, &id, &name)
        }
        Some("folders") => {
            let account = args.next();
            folders(&scope, account.as_deref())
        }
        Some("login") => login(&scope, &mut args),
        Some("send") => send(&scope, &mut args),
        Some("help") | Some("-h") | Some("--help") => {
            println!("{}", help());
            Ok(())
        }
        Some(other) => Err(format!("unknown command {other}\n{}", help())),
    }
}

fn help() -> &'static str {
    "LucinaMail\n\
     \n\
     lucinamail                 accounts on this machine\n\
     lucinamail probe           speak TLS to Gmail and print the greeting\n\
     lucinamail open\n\
     lucinamail --entity <name> list [account]\n\
     lucinamail entities\n\
     lucinamail entity <name>\n\
     lucinamail capabilities\n\
     lucinamail login outlook <email>\n\
     lucinamail login gmail <email>\n\
     lucinamail folders [account]\n\
     lucinamail list [account] [count] [folder]\n\
     lucinamail read <account> <id>\n\
     lucinamail attachments <account> <id>\n\
     lucinamail attachment <account> <id> <file>\n\
     lucinamail send <account> <to> <subject> <body words...> [--attach=file]\n\
     \n\
     An account is a <name>.account file. An entity is a <name>.entity file.
     Each grant line names one address and what Lucina may do with it.
     list is mail_list. read is mail_read and mail_attachment, a pdf or a text file.
     send is mail_send. folders is mail_folders.
     Adding an address grants those tools. Removing it takes them away. The mailbox file stays.
     `capabilities` prints address, account name, connected or missing, then the tools.
     With no entity, this program can use every account. It ships with no entities.
     LUCINAMAIL_ENTITY or --entity limits the run to that entity's addresses and actions.
     `lucinamail open` is the desk: create an entity, then add or remove an address and its tools.
     LUCINAMAIL_DIR overrides the folder.
     On Juno the folder is /data/lucina/mail. On Linux it is ~/.config/lucinamail.
     On macOS it is ~/Library/Application Support/LucinaMail. On Windows it is %APPDATA%\\LucinaMail.
     A password account has user and password. A Gmail sign-in has auth=xoauth2, refresh_token, client_id and client_secret.
     Outlook is `lucinamail login outlook <email>`. That writes protocol=graph. The client id is read from LUCINAMAIL_OUTLOOK_CLIENT_ID. client_secret may be empty.
     Gmail is `lucinamail login gmail <email>`. That is IMAP XOAUTH2: the browser signs in, and the code returns to this machine. LUCINAMAIL_GMAIL_CLIENT_ID overrides the built-in mail client.
     A folder is inbox, sent, drafts, junk, or trash.
     `attachments` names the files on one message. `attachment` reads one pdf or text file.
     Files on a message in Junk or Deleted stay closed, and so does anything that is not a pdf or a text file."
}

fn entities(scope: &Scope) -> Result<(), String> {
    if let Some(entity) = &scope.entity {
        println!("{}  {}", entity.name, entity.grants.len());
        return Ok(());
    }
    let found = entity::load_all(&mail_dir())?;
    if found.is_empty() {
        println!("No entity in {}.", mail_dir().display());
        return Ok(());
    }
    for entity in found {
        println!("{}  {}", entity.name, entity.grants.len());
    }
    Ok(())
}

fn capabilities(scope: &Scope) -> Result<(), String> {
    let accounts = load_all(&mail_dir()).unwrap_or_default();
    for line in entity::capability_lines(scope, &accounts) {
        println!("{line}");
    }
    Ok(())
}

fn show_entity(scope: &Scope, name: &str) -> Result<(), String> {
    if let Some(entity) = &scope.entity {
        if !entity.name.eq_ignore_ascii_case(name) {
            return Err(format!("{} may not see {name}", entity.name));
        }
    }
    let entity = entity::load_named(&mail_dir(), name)?;
    for grant in &entity.grants {
        let actions = grant
            .actions
            .iter()
            .map(|action| match action {
                Action::List => "list",
                Action::Read => "read",
                Action::Send => "send",
                Action::Folders => "folders",
            })
            .collect::<Vec<_>>()
            .join(" ");
        println!("{}\t{actions}", grant.address);
    }
    Ok(())
}

fn status(scope: &Scope) -> Result<(), String> {
    let dir = mail_dir();
    println!("LucinaMail 0.1.0");
    let accounts = scope.visible(load_all(&dir)?);
    if accounts.is_empty() {
        println!("No account in {}.", dir.display());
        println!("A file named <name>.account holds the mailbox. Gmail uses auth=xoauth2.");
        println!("Gmail's servers are imap.gmail.com:993 and smtp.gmail.com:465.");
        return Ok(());
    }
    for account in accounts {
        println!("{}  {}", account.name, account.user);
    }
    Ok(())
}

fn field(value: &str) -> String {
    value.replace(['\t', '\r', '\n'], " ")
}

fn login(scope: &Scope, args: &mut impl Iterator<Item = String>) -> Result<(), String> {
    if scope.entity.is_some() {
        return Err("an entity cannot sign a mailbox in".into());
    }
    let kind = args
        .next()
        .ok_or("login needs outlook or gmail, and an email address")?;
    let email = args
        .next()
        .ok_or(format!("login {kind} needs an email address"))?;
    let path = match kind.as_str() {
        "outlook" => outlook::login(&email, &mail_dir())?,
        "gmail" => gmail::login(&email, &mail_dir())?,
        _ => return Err(format!("login {kind} is not supported\n{}", help())),
    };
    println!("signed in {email}");
    println!("{}", path.display());
    Ok(())
}

fn folders(scope: &Scope, name: Option<&str>) -> Result<(), String> {
    let account = pick(scope, name, Action::Folders)?;
    if account.protocol != "graph" {
        return Err(format!("{} is not an Outlook mailbox", account.user));
    }
    for folder in outlook::list_folders(&account)? {
        println!(
            "{}\t{}\t{}",
            field(&folder.id),
            field(&folder.unread),
            field(&folder.name)
        );
    }
    Ok(())
}

fn list(
    scope: &Scope,
    name: Option<&str>,
    count: usize,
    folder: Option<&str>,
) -> Result<(), String> {
    let account = pick(scope, name, Action::List)?;
    if account.protocol == "graph" {
        let folder = folder.unwrap_or("inbox");
        let rows = outlook::list_folder(&account, folder, count)?;
        if rows.is_empty() {
            if folder == "inbox" {
                println!("{}: the inbox is empty", account.user);
            } else {
                println!("{}: {folder} is empty", account.user);
            }
            return Ok(());
        }
        for row in rows {
            let who = if row.from_name.is_empty() {
                row.from_email.clone()
            } else {
                row.from_name.clone()
            };
            println!(
                "{}\t{}\t{}\t{}",
                field(&row.id),
                field(&row.date),
                field(&who),
                field(&row.subject)
            );
        }
        return Ok(());
    }
    if folder.is_some() {
        return Err("a folder needs an Outlook mailbox".into());
    }
    let rows = net::list_inbox(&account, count)?;
    if rows.is_empty() {
        println!("{}: the inbox is empty", account.user);
        return Ok(());
    }
    for row in rows {
        let id = AccountId::new(&account.name);
        let summary = MessageSummary {
            key: MessageKey {
                account: id.clone(),
                remote_id: row.uid.to_string(),
            },
            thread: ThreadKey {
                account: id,
                remote_id: row.uid.to_string(),
            },
            from_name: row.from_name.clone(),
            from_email: row.from_email.clone(),
            subject: row.subject.clone(),
            preview: String::new(),
            internal_date: parse_date(&row.date),
            unread: false,
            starred: false,
            has_attachment: false,
            folder: FolderKind::Inbox,
        };
        let who = if summary.from_name.is_empty() {
            summary.from_email.clone()
        } else {
            summary.from_name.clone()
        };
        println!(
            "{}\t{}\t{}\t{}",
            field(&summary.key.remote_id),
            field(&row.date),
            field(&who),
            field(&summary.subject)
        );
    }
    Ok(())
}

fn read(scope: &Scope, name: &str, id: &str) -> Result<(), String> {
    let account = open(scope, name, Action::Read)?;
    if account.protocol == "graph" {
        println!("{}", outlook::read_message(&account, id)?);
        return Ok(());
    }
    let uid = id
        .parse::<u64>()
        .map_err(|_| "the uid is a number".to_string())?;
    let text = net::read_message(&account, uid)?;
    let message = Message {
        summary: MessageSummary {
            key: MessageKey {
                account: AccountId::new(&account.name),
                remote_id: id.to_string(),
            },
            thread: ThreadKey {
                account: AccountId::new(&account.name),
                remote_id: id.to_string(),
            },
            from_name: String::new(),
            from_email: account.user.clone(),
            subject: String::new(),
            preview: text.chars().take(120).collect(),
            internal_date: Utc::now(),
            unread: false,
            starred: false,
            has_attachment: false,
            folder: FolderKind::Inbox,
        },
        body: MessageBody {
            plain: text.clone(),
            sanitized_html: None,
            attachments: Vec::new(),
        },
        rfc_message_id: None,
        label_ids: Vec::new(),
    };
    println!("{}", message.body.plain);
    Ok(())
}

fn attachments(scope: &Scope, name: &str, id: &str) -> Result<(), String> {
    let account = open(scope, name, Action::Read)?;
    if account.protocol != "graph" {
        return Err(format!("{} is not an Outlook mailbox", account.user));
    }
    println!("{}", outlook::attachment_lines(&account, id)?);
    Ok(())
}

fn attachment(scope: &Scope, name: &str, id: &str, file: &str) -> Result<(), String> {
    let account = open(scope, name, Action::Read)?;
    if account.protocol != "graph" {
        return Err(format!("{} is not an Outlook mailbox", account.user));
    }
    println!("{}", outlook::attachment_text(&account, id, file)?);
    Ok(())
}

fn send(scope: &Scope, args: &mut impl Iterator<Item = String>) -> Result<(), String> {
    let account_name = args.next().ok_or("send needs an account")?;
    let to = args.next().ok_or("send needs a recipient")?;
    let subject = args.next().ok_or("send needs a subject")?;
    let mut body = Vec::new();
    let mut attachments = Vec::new();
    for arg in args {
        if let Some(path) = arg.strip_prefix("--attach=") {
            let bytes = fs::read(path).map_err(|e| format!("{path}: {e}"))?;
            let filename = std::path::Path::new(path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("attachment")
                .to_string();
            attachments.push(Attachment { filename, bytes });
        } else {
            body.push(arg);
        }
    }
    if body.is_empty() {
        return Err("send needs the message text".into());
    }
    let account = open(scope, &account_name, Action::Send)?;
    let body = body.join(" ");
    if account.protocol == "graph" {
        if !attachments.is_empty() {
            return Err("Outlook send does not attach files yet".into());
        }
        outlook::send(&account, &to, &subject, &body)?;
        println!("sent to {to}");
        return Ok(());
    }
    net::send(
        &account,
        &proto::Outgoing {
            from: &account.user,
            to: &to,
            subject: &subject,
            body: &body,
            attachments: &attachments,
        },
    )?;
    println!("sent to {to}");
    Ok(())
}

fn open(scope: &Scope, name: &str, action: Action) -> Result<account::Account, String> {
    let account = load_named(&mail_dir(), name)?;
    scope.require(&account, action)?;
    Ok(account)
}

fn pick(scope: &Scope, name: Option<&str>, action: Action) -> Result<account::Account, String> {
    match name {
        Some(name) => open(scope, name, action),
        None => {
            let mut accounts = scope.visible(load_all(&mail_dir())?);
            if accounts.len() == 1 {
                let account = accounts.remove(0);
                scope.require(&account, action)?;
                Ok(account)
            } else if accounts.is_empty() {
                Err(format!("no account in {}", mail_dir().display()))
            } else {
                Err("name the account".into())
            }
        }
    }
}

fn parse_date(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc2822(raw)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| DateTime::from_timestamp(0, 0).expect("epoch"))
}
