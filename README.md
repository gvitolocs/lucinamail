# LuciMail

LuciMail is a mail application. It opens your inbox, reads a message, and sends mail.

It is part of Lucina, and it is also an application you can install on its own. It runs on Juno, Mac, Linux and Windows. The application includes the `lucimail` command.

## Your mailbox

Your account stays on your computer.

- On Juno, LuciMail keeps it with the rest of Lucina.
- On a Mac, it is in Application Support.
- On Linux, it is in your config folder.
- On Windows, it is in AppData.

You can sign in with Gmail, or use a mailbox that has a password.

## Using LuciMail

Open LuciMail to see the accounts on this computer. From there you can look at your inbox, read a message, and write and send a message.

## For an agent

Agents that can run a program use the `lucimail` command. Agents that only have Lucina's tools use `mail_list`, `mail_read` and `mail_send`. Those tools run the same command. Sending is a real email. Send only when the owner asked.

Each message is one line. A tab separates the fields. A line break inside a subject is written as a space, so a count of senders can be read straight off the list.

| Ask | Command | What comes back |
|---|---|---|
| Which accounts are here | `lucimail` | One line per account: name, then the address |
| Inbox | `lucimail list [account] [count]` | One line per message: uid, date, from, subject. An empty inbox is one line: `address: the inbox is empty` |
| One message | `lucimail read <account> <uid>` | The text of that message. The uid is the first field from the inbox |
| Send | `lucimail send <account> <to> <subject> <message>` | `sent to <address>` |

`count` is how many of the newest messages to show. It defaults to 15.

A problem is one line on the error output, starting with `lucimail:`.
