//! The LuciMail desk. It ships with no entities. You create one, then connect
//! an address to it and choose what that entity may do with that address.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use crate::account::{self, Account};
use crate::entity::{self, Action, Entity};
use crate::outlook::{self, TokenWait};

const PORT: u16 = 4179;

struct SignIn {
    address: String,
    code: String,
    url: String,
    state: String,
}

fn sign_in() -> &'static Mutex<Option<SignIn>> {
    static CELL: OnceLock<Mutex<Option<SignIn>>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(None))
}

pub fn serve(dir: &Path) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", PORT)).map_err(|e| format!("the desk: {e}"))?;
    println!("LuciMail  http://127.0.0.1:{PORT}");
    for conn in listener.incoming() {
        let mut conn = match conn {
            Ok(conn) => conn,
            Err(_) => continue,
        };
        let _ = conn.set_read_timeout(Some(Duration::from_secs(8)));
        if let Err(err) = handle(dir, &mut conn) {
            let _ = write_response(&mut conn, 400, "text/plain; charset=utf-8", &err);
        }
    }
    Ok(())
}

fn handle(dir: &Path, conn: &mut TcpStream) -> Result<(), String> {
    let mut buf = [0u8; 65536];
    let n = conn.read(&mut buf).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&buf[..n]);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_ref(), ""));
    let mut lines = head.lines();
    let request = lines.next().unwrap_or("");
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");
    let form = if method == "POST" {
        parse_form(body)
    } else {
        Vec::new()
    };
    let (status, kind, payload) = route(dir, method, path, &form)?;
    write_response(conn, status, kind, &payload)
}

fn route(
    dir: &Path,
    method: &str,
    path: &str,
    form: &[(String, String)],
) -> Result<(u16, &'static str, String), String> {
    match (method, path) {
        ("GET", "/") => Ok((200, "text/html; charset=utf-8", page().to_string())),
        ("GET", "/api/home") => Ok((200, "application/json", home_json(dir)?)),
        ("POST", "/api/entity") => {
            let name = field(form, "name")?;
            entity::save(
                dir,
                &Entity {
                    name: name.clone(),
                    grants: Vec::new(),
                },
            )?;
            Ok((200, "application/json", "{\"ok\":true}".into()))
        }
        ("POST", "/api/connect") => {
            connect(dir, form)?;
            Ok((200, "application/json", "{\"ok\":true}".into()))
        }
        ("POST", "/api/grant") => {
            let name = field(form, "entity")?;
            let address = address_of(form)?;
            entity::set_grant(dir, &name, &address, &actions_of(form)?)?;
            Ok((200, "application/json", "{\"ok\":true}".into()))
        }
        ("POST", "/api/remove") => {
            let name = field(form, "entity")?;
            let address = address_of(form)?;
            entity::remove_grant(dir, &name, &address)?;
            Ok((200, "application/json", "{\"ok\":true}".into()))
        }
        ("GET", "/api/signin") => Ok((200, "application/json", signin_json())),
        _ => Err("not found".into()),
    }
}

fn address_of(form: &[(String, String)]) -> Result<String, String> {
    let address = field(form, "address")?;
    if !address.contains('@') || address.contains(char::is_whitespace) {
        return Err("that is not an address".into());
    }
    Ok(address)
}

fn actions_of(form: &[(String, String)]) -> Result<Vec<Action>, String> {
    let mut actions = Vec::new();
    for word in field(form, "actions")?.split(|c: char| c == ',' || c.is_whitespace()) {
        if word.is_empty() {
            continue;
        }
        let action = match word {
            "list" => Action::List,
            "read" => Action::Read,
            "send" => Action::Send,
            "folders" => Action::Folders,
            other => return Err(format!("unknown action {other}")),
        };
        if !actions.contains(&action) {
            actions.push(action);
        }
    }
    if actions.is_empty() {
        return Err("choose at least one tool".into());
    }
    Ok(actions)
}

fn connect(dir: &Path, form: &[(String, String)]) -> Result<(), String> {
    let name = field(form, "entity")?;
    let address = address_of(form)?;
    let actions = actions_of(form)?;
    entity::set_grant(dir, &name, &address, &actions)?;
    let kind = field(form, "kind").unwrap_or_default();
    match kind.as_str() {
        "outlook" => start_outlook(&address),
        "gmail" => write_password_account(
            dir,
            &address,
            "imap.gmail.com:993",
            "smtp.gmail.com:465",
            form,
        ),
        "zoho" => {
            write_password_account(dir, &address, "imap.zoho.eu:993", "smtp.zoho.eu:465", form)
        }
        _ => Ok(()),
    }
}

fn start_outlook(address: &str) -> Result<(), String> {
    let client_id = outlook::outlook_client_id()?;
    let prompt = outlook::begin(&client_id)?;
    {
        let mut slot = sign_in().lock().map_err(|_| "sign-in lock".to_string())?;
        *slot = Some(SignIn {
            address: address.to_string(),
            code: prompt.user_code.clone(),
            url: prompt.verification_uri.clone(),
            state: "waiting".into(),
        });
    }
    let address = address.to_string();
    thread::spawn(move || finish_outlook(address, client_id, prompt.device_code, prompt.interval));
    Ok(())
}

fn finish_outlook(address: String, client_id: String, device_code: String, interval: u64) {
    let wait = Duration::from_secs(interval.max(1));
    for _ in 0..120 {
        thread::sleep(wait);
        match outlook::poll_once(&client_id, &device_code) {
            Ok(tokens) if !tokens.refresh_token.is_empty() => {
                let dir = account::mail_dir();
                let _ = write_graph_account(&dir, &address, &client_id, &tokens.refresh_token);
                if let Ok(mut slot) = sign_in().lock() {
                    if let Some(sign) = slot.as_mut() {
                        sign.state = "signed-in".into();
                    }
                }
                return;
            }
            Ok(_) => {}
            Err(TokenWait::Pending) => continue,
            Err(TokenWait::Failed(_)) => {
                if let Ok(mut slot) = sign_in().lock() {
                    if let Some(sign) = slot.as_mut() {
                        sign.state = "failed".into();
                    }
                }
                return;
            }
        }
    }
}

fn write_graph_account(
    dir: &Path,
    address: &str,
    client_id: &str,
    refresh: &str,
) -> Result<(), String> {
    let name = outlook::account_name(address)?;
    let path = dir.join(format!("{name}.account"));
    write_private(&path, &outlook::account_file(address, client_id, refresh))
}

fn write_password_account(
    dir: &Path,
    address: &str,
    imap: &str,
    smtp: &str,
    form: &[(String, String)],
) -> Result<(), String> {
    let password = field(form, "password").unwrap_or_default();
    if password.is_empty() {
        return Ok(());
    }
    let name = outlook::account_name(address)?;
    let path = dir.join(format!("{name}.account"));
    let text =
        format!("user={address}\nauth=password\npassword={password}\nimap={imap}\nsmtp={smtp}\n");
    write_private(&path, &text)
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, text).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn home_json(dir: &Path) -> Result<String, String> {
    let entities = entity::load_all(dir)?;
    let accounts = account::load_all(dir).unwrap_or_default();
    let mut out = String::from("{\"entities\":[");
    for (i, entity) in entities.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&entity_json(entity, &accounts));
    }
    out.push_str("],\"signin\":");
    out.push_str(&signin_json());
    out.push('}');
    Ok(out)
}

fn entity_json(entity: &Entity, accounts: &[Account]) -> String {
    let mut out = format!("{{\"name\":{},\"grants\":[", json_string(&entity.name));
    for (i, grant) in entity.grants.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let connected = accounts.iter().any(|a| {
            a.user.eq_ignore_ascii_case(&grant.address)
                || a.name.eq_ignore_ascii_case(&grant.address)
        });
        let actions = grant
            .actions
            .iter()
            .map(|a| json_string(a.name()))
            .collect::<Vec<_>>()
            .join(",");
        out.push_str(&format!(
            "{{\"address\":{},\"actions\":[{actions}],\"connected\":{}}}",
            json_string(&grant.address),
            if connected { "true" } else { "false" }
        ));
    }
    out.push_str("]}");
    out
}

fn signin_json() -> String {
    let slot = sign_in().lock().ok();
    let Some(sign) = slot.as_ref().and_then(|s| s.as_ref()) else {
        return "{\"state\":\"idle\"}".into();
    };
    format!(
        "{{\"state\":{},\"address\":{},\"url\":{},\"code\":{}}}",
        json_string(&sign.state),
        json_string(&sign.address),
        json_string(&sign.url),
        json_string(&sign.code)
    )
}

fn field(form: &[(String, String)], key: &str) -> Result<String, String> {
    form.iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .ok_or_else(|| format!("missing {key}"))
}

fn parse_form(body: &str) -> Vec<(String, String)> {
    body.split('&')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            Some((decode(k), decode(v)))
        })
        .collect()
}

fn decode(text: &str) -> String {
    let text = text.replace('+', " ");
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn write_response(conn: &mut TcpStream, status: u16, kind: &str, body: &str) -> Result<(), String> {
    let reason = if status == 200 { "OK" } else { "Error" };
    write!(
        conn,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .map_err(|e| e.to_string())
}

fn page() -> &'static str {
    r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>LuciMail</title>
<style>
  :root { --ink:#1a1714; --paper:#f3ecdf; --line:#d9cbb8; --copper:#b5522a; --quiet:#6f655b; }
  * { box-sizing: border-box; }
  body { margin:0; background:var(--paper); color:var(--ink); font:18px/1.45 Palatino, "Iowan Old Style", Georgia, serif; }
  header { display:flex; justify-content:space-between; align-items:end; padding:36px 48px 12px; }
  .mark { font-size:13px; letter-spacing:.22em; text-transform:uppercase; color:var(--copper); }
  h1 { font-weight:500; font-size:42px; margin:4px 0 0; letter-spacing:-.03em; }
  main { display:grid; grid-template-columns: 280px 1fr; gap:28px; padding:12px 48px 64px; }
  form, .card { background:#fffdf8; border:1px solid var(--line); border-radius:18px; padding:22px; }
  h2 { margin:0 0 12px; font-size:22px; font-weight:500; }
  label { display:block; margin:12px 0 4px; color:var(--quiet); font-size:14px; letter-spacing:.04em; text-transform:uppercase; }
  input, select { width:100%; font:inherit; padding:10px 12px; border:1px solid var(--line); border-radius:10px; background:#fff; color:var(--ink); }
  .checks { display:flex; gap:12px; flex-wrap:wrap; margin-top:8px; }
  .checks label { text-transform:none; letter-spacing:0; color:var(--ink); font-size:16px; }
  button { margin-top:16px; background:var(--ink); color:var(--paper); border:0; border-radius:999px; padding:10px 18px; font:inherit; cursor:pointer; }
  button.quiet { background:transparent; color:var(--copper); border:1px solid var(--line); }
  .tool { color:var(--quiet); font-size:14px; }
  .empty { padding:28px 8px; color:var(--quiet); }
  .entity { margin-bottom:16px; }
  .entity h3 { margin:0 0 8px; font-size:26px; }
  .grant { display:flex; justify-content:space-between; gap:12px; padding:8px 0; border-top:1px solid var(--line); }
  .wait { color:var(--copper); }
  .ok { color:#2f6b45; }
  @media (max-width:800px) { main { grid-template-columns:1fr; padding:12px 20px 48px; } header { padding:28px 20px 8px; } }
</style>
</head>
<body>
<header>
  <div>
    <div class="mark">LuciMail</div>
    <h1>Who may use which address.</h1>
    <p class="empty">An address you add can use the tools you tick. An address you remove loses them. The mailbox stays on this machine.</p>
  </div>
</header>
<main>
  <section>
    <form id="create">
      <h2>New entity</h2>
      <label>Name</label>
      <input name="name" required placeholder="A name you choose">
      <button>Create</button>
    </form>
    <form id="connect">
      <h2>Connect an address</h2>
      <label>Entity</label>
      <select name="entity" id="entity" required></select>
      <label>Address</label>
      <input name="address" type="email" required placeholder="name@example.com">
      <label>Lucina may</label>
      <div class="checks">
        <label><input type="checkbox" name="act" value="list" checked> see the inbox <span class="tool">mail_list</span></label>
        <label><input type="checkbox" name="act" value="read" checked> open a message, and a pdf or text file on it <span class="tool">mail_read mail_attachment</span></label>
        <label><input type="checkbox" name="act" value="send"> send from this address <span class="tool">mail_send</span></label>
        <label><input type="checkbox" name="act" value="folders"> see the folders <span class="tool">mail_folders</span></label>
      </div>
      <label>Sign in</label>
      <select name="kind">
        <option value="grant">Only the grant, sign in later</option>
        <option value="outlook">Outlook</option>
        <option value="gmail">Gmail</option>
        <option value="zoho">Zoho</option>
      </select>
      <label>Password, if this mailbox uses one</label>
      <input name="password" type="password" autocomplete="off">
      <button>Connect</button>
    </form>
  </section>
  <section id="board"></section>
</main>
<script>
function esc(text) {
  return String(text).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", "\"": "&quot;", "'": "&#39;" }[c]));
}
async function home() {
  const data = await (await fetch("/api/home")).json();
  const board = document.getElementById("board");
  const select = document.getElementById("entity");
  select.innerHTML = "";
  if (!data.entities.length) {
    board.innerHTML = '<p class="empty">No entity yet. Create one, then connect an address and choose what it may do. Nothing is included for you.</p>';
    return;
  }
  const tools = [
    ["list", "see the inbox", "mail_list"],
    ["read", "open a message, and a pdf or text file on it", "mail_read mail_attachment"],
    ["send", "send from this address", "mail_send"],
    ["folders", "see the folders", "mail_folders"]
  ];
  board.innerHTML = data.entities.map(entity => {
    const grants = entity.grants.length
      ? entity.grants.map(g => {
          const boxes = tools.map(([value, label, names]) =>
            `<label><input type="checkbox" name="act" value="${value}" ${g.actions.includes(value) ? "checked" : ""}> ${label} <span class="tool">${names}</span></label>`
          ).join("");
          return `<form class="grant" data-entity="${esc(entity.name)}" data-address="${esc(g.address)}"><div><strong>${esc(g.address)}</strong> <span class="tool">${g.connected ? "signed in" : "not signed in"}</span></div><div class="checks">${boxes}</div><button name="save">Save tools</button> <button name="remove" class="quiet" type="submit">Remove</button></form>`;
        }).join("")
      : '<p class="empty">No address yet.</p>';
    return `<article class="card entity"><h3>${esc(entity.name)}</h3>${grants}</article>`;
  }).join("");
  board.querySelectorAll("form.grant").forEach(form => {
    form.onsubmit = async (event) => {
      event.preventDefault();
      const body = new URLSearchParams();
      body.set("entity", form.dataset.entity);
      body.set("address", form.dataset.address);
      const remove = event.submitter && event.submitter.name === "remove";
      if (!remove) body.set("actions", new FormData(form).getAll("act").join(","));
      const response = await fetch(remove ? "/api/remove" : "/api/grant", { method:"POST", headers:{ "Content-Type":"application/x-www-form-urlencoded" }, body });
      if (!response.ok) alert(await response.text());
      home();
    };
  });
  for (const entity of data.entities) {
    const option = document.createElement("option");
    option.value = entity.name;
    option.textContent = entity.name;
    select.appendChild(option);
  }
  const sign = data.signin;
  if (sign && sign.state && sign.state !== "idle") {
    const note = document.createElement("p");
    note.className = sign.state === "signed-in" ? "ok" : "wait";
    note.textContent = sign.state === "waiting"
      ? `Open ${sign.url} and enter ${sign.code} for ${sign.address}.`
      : sign.state === "signed-in" ? `${sign.address} is signed in.` : `Sign-in failed for ${sign.address}.`;
    board.prepend(note);
  }
}
document.getElementById("create").onsubmit = async (event) => {
  event.preventDefault();
  const body = new URLSearchParams(new FormData(event.target));
  await fetch("/api/entity", { method:"POST", headers:{ "Content-Type":"application/x-www-form-urlencoded" }, body });
  event.target.reset();
  home();
};
document.getElementById("connect").onsubmit = async (event) => {
  event.preventDefault();
  const data = new FormData(event.target);
  const actions = data.getAll("act").join(",");
  const body = new URLSearchParams();
  body.set("entity", data.get("entity"));
  body.set("address", data.get("address"));
  body.set("actions", actions);
  body.set("kind", data.get("kind"));
  body.set("password", data.get("password") || "");
  await fetch("/api/connect", { method:"POST", headers:{ "Content-Type":"application/x-www-form-urlencoded" }, body });
  event.target.reset();
  home();
};
home();
setInterval(home, 4000);
</script>
</body>
</html>"#
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::{self, Action, Entity};

    fn dir(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("lucimail-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        entity::save(
            &root,
            &Entity {
                name: "Desk".into(),
                grants: Vec::new(),
            },
        )
        .unwrap();
        root
    }

    fn form(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn the_desk_saves_the_tools_you_tick_and_removes_an_address() {
        let root = dir("desk");
        let add = form(&[
            ("entity", "Desk"),
            ("address", "ada@example.com"),
            ("actions", "list,read,send"),
            ("kind", "grant"),
            ("password", ""),
        ]);
        route(&root, "POST", "/api/connect", &add).unwrap();
        let saved = entity::load_named(&root, "Desk").unwrap();
        let ada = crate::account::Account {
            name: "ada".into(),
            user: "ada@example.com".into(),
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
        };
        assert!(saved.allows(&ada, Action::Send));
        let narrower = form(&[
            ("entity", "Desk"),
            ("address", "ada@example.com"),
            ("actions", "list"),
        ]);
        route(&root, "POST", "/api/grant", &narrower).unwrap();
        let saved = entity::load_named(&root, "Desk").unwrap();
        assert!(saved.allows(&ada, Action::List));
        assert!(!saved.allows(&ada, Action::Send));
        assert!(!saved.allows(&ada, Action::Read));
        route(
            &root,
            "POST",
            "/api/remove",
            &form(&[("entity", "Desk"), ("address", "ada@example.com")]),
        )
        .unwrap();
        assert!(entity::load_named(&root, "Desk").unwrap().grants.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
