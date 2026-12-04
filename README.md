# LucinaMail

LucinaMail is part of the Lucina app, and it is also its own program. The program is Rust. It installs on Juno, macOS, Linux and Windows.

The app calls this same binary (`LUCINAMAIL_BIN`, with the account folder in `LUCINAMAIL_DIR`). On its own, `lucinamail` reads and sends mail for the accounts in its folder.

```
lucinamail                 accounts on this machine
lucinamail probe           speak TLS to Gmail and print the greeting
lucinamail list [account] [count]
lucinamail read <account> <uid>
lucinamail send <account> <to> <subject> <body words...> [--attach=file]
```

An account is a `<name>.account` file. `LUCINAMAIL_DIR` overrides the folder.

| Machine | Folder |
|---|---|
| Juno (`/data/lucina` exists) | `/data/lucina/mail` |
| Linux | `$XDG_CONFIG_HOME/lucinamail` or `~/.config/lucinamail` |
| macOS | `~/Library/Application Support/LucinaMail` |
| Windows | `%APPDATA%\LucinaMail` |

A password account has `user` and `password`. A Gmail sign-in has `auth=xoauth2`, `refresh_token`, `client_id` and `client_secret`. The servers are `imap.gmail.com:993` and `smtp.gmail.com:465`.

## Install

From this repository:

```sh
cargo build --release -p lucinamail
```

The binary is `target/release/lucinamail` (on Windows, `lucinamail.exe`).

Juno's copy is a static aarch64 binary. That build cannot call `getaddrinfo`, so it uses the UDP resolver:

```sh
cargo build --release -p lucinamail --no-default-features --target aarch64-unknown-linux-gnu
```

On nezopt, put the build output on the large disk: `CARGO_TARGET_DIR=/home/nez/mnt/mybook/cargo-target/lucinamail`.

The contracts for the rest of the mail stack are in [`docs/CONTRACTS.md`](docs/CONTRACTS.md).
