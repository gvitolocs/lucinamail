# LucinaMail

LucinaMail is a mail application. It opens your inbox, reads a message, and sends mail.

It is part of Lucina, and it is also an application you can install on its own. It runs on Juno, Mac, Linux and Windows. The application includes the `lucinamail` command.

## Your mailbox

Your account stays on your computer.

- On Juno, LucinaMail keeps it with the rest of Lucina.
- On a Mac, it is in Application Support.
- On Linux, it is in your config folder.
- On Windows, it is in AppData.

You can sign in with Gmail, with Outlook, or use a mailbox that has a password. Outlook is `lucinamail login outlook <email>`. The client id is read from `LUCINAMAIL_OUTLOOK_CLIENT_ID`. Mail goes through Microsoft Graph.

LucinaMail ships with no entities. You create one in the desk (`lucinamail open`) or with a `<name>.entity` file. Each `grant` line names one address and the actions that entity may do with it: `list`, `read`, `send`, `folders`. Run with `--entity <name>` or `LUCINAMAIL_ENTITY`. With no entity set, the program can use every account on the machine. An entity sees only its addresses, and only for the actions it was given.

## Using LucinaMail

Open LucinaMail to see the accounts on this computer. From there you can look at your inbox, read a message, and write and send a message.

## For an agent

Agents that can run a program use the `lucinamail` command. Agents that only have Lucina's tools use `mail_list`, `mail_read` and `mail_send`. Those tools run the same command. Sending is a real email. Send only when the owner asked.

Each message is one line. A tab separates the fields. A line break inside a subject is written as a space, so a count of senders can be read straight off the list.

| Ask | Command | What comes back |
|---|---|---|
| Which accounts are here | `lucinamail` | One line per account: name, then the address |
| Sign in to Outlook | `lucinamail login outlook <email>` | Prints a device code, then `signed in <email>` |
| Folders | `lucinamail folders [account]` | One line per Outlook folder: id, unread, name |
| Inbox | `lucinamail list [account] [count] [folder]` | One line per message: id, date, from, subject. An empty inbox is one line: `address: the inbox is empty`. `folder` is inbox, sent, drafts, junk, or trash |
| One message | `lucinamail read <account> <id>` | The text of that message. The id is the first field from the inbox |
| Send | `lucinamail send <account> <to> <subject> <message>` | `sent to <address>` |

`count` is how many of the newest messages to show. It defaults to 15.

A problem is one line on the error output, starting with `lucinamail:`.
