//! LucinaMail. One program for the inbox, one message, and sending.
//! It is part of the Lucina app, and it also installs on its own on Juno, macOS, Linux and Windows.

mod account;
mod dns;
mod net;
mod proto;

use std::fs;
use std::process::ExitCode;

use account::{load_all, load_named, mail_dir};
use chrono::{DateTime, Utc};
use mail_core::{AccountId, FolderKind, Message, MessageBody, MessageKey, MessageSummary, ThreadKey};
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
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        None | Some("status") => status(),
        Some("probe") => {
            println!("{}", net::probe()?);
            Ok(())
        }
        Some("list") => {
            let account = args.next();
            let count = args
                .next()
                .map(|n| n.parse::<usize>().map_err(|_| format!("bad count {n}")))
                .transpose()?
                .unwrap_or(15);
            list(account.as_deref(), count)
        }
        Some("read") => {
            let account = args.next().ok_or("read needs an account and a uid")?;
            let uid = args
                .next()
                .ok_or("read needs a uid")?
                .parse::<u64>()
                .map_err(|_| "the uid is a number".to_string())?;
            read(&account, uid)
        }
        Some("send") => send(&mut args),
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
     lucinamail list [account] [count]\n\
     lucinamail read <account> <uid>\n\
     lucinamail send <account> <to> <subject> <body words...> [--attach=file]\n\
     \n\
     An account is a <name>.account file. LUCINAMAIL_DIR overrides the folder.
     On Juno the folder is /data/lucina/mail. On Linux it is ~/.config/lucinamail.
     On macOS it is ~/Library/Application Support/LucinaMail. On Windows it is %APPDATA%\\LucinaMail.
     A password account has user and password. A Gmail sign-in has auth=xoauth2, refresh_token, client_id and client_secret. Outlook uses the same sign-in with token set to the Microsoft address, and client_secret may be empty."
}

fn status() -> Result<(), String> {
    let dir = mail_dir();
    println!("LucinaMail 0.1.0");
    let accounts = load_all(&dir)?;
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

fn list(name: Option<&str>, count: usize) -> Result<(), String> {
    let account = pick(name)?;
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

fn read(name: &str, uid: u64) -> Result<(), String> {
    let account = load_named(&mail_dir(), name)?;
    let text = net::read_message(&account, uid)?;
    let message = Message {
        summary: MessageSummary {
            key: MessageKey {
                account: AccountId::new(&account.name),
                remote_id: uid.to_string(),
            },
            thread: ThreadKey {
                account: AccountId::new(&account.name),
                remote_id: uid.to_string(),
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

fn send(args: &mut impl Iterator<Item = String>) -> Result<(), String> {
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
    let account = load_named(&mail_dir(), &account_name)?;
    let body = body.join(" ");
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

fn pick(name: Option<&str>) -> Result<account::Account, String> {
    match name {
        Some(name) => load_named(&mail_dir(), name),
        None => {
            let mut accounts = load_all(&mail_dir())?;
            if accounts.len() == 1 {
                Ok(accounts.remove(0))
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
