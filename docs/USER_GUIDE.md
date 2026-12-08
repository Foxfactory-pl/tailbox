# Tailbox User Guide

> Skeleton: **to be completed as features land.** Facts below come from the design plan and may change before release.

## Getting started

Tailbox targets Ubuntu 24.04 LTS and newer. Install instructions will be added with the `.deb` and Flatpak packages (M7).

## Trying it without an account

Start Tailbox with `--demo` (or `TAILBOX_DEMO=1`) in a local terminal to see it with three fake accounts and sample mail. In demo mode the setup dialog accepts any address; the password `wrong` is rejected so you can see the error path.

## Account setup

Press the **+** button in the sidebar (or `Ctrl+Shift+N`). The dialog asks for your e-mail address, shows the detected server settings (editable), then asks you to sign in with a password or, for Google and Microsoft, through your browser. Tailbox tests the connection before it saves the account.

Tailbox tries, in order: its built-in provider table, Thunderbird autoconfig (ISPDB), then manual entry. Only TLS connections are offered (IMAP 993, SMTP 465 or STARTTLS); plaintext is refused. Passwords and tokens are stored in the GNOME Keyring, never in `config.toml`.

### Gmail (OAuth)

To be completed. Sign-in opens your system browser and returns to a loopback address on 127.0.0.1. Google restricts unverified apps that request the full-mail scope, so a user-supplied OAuth client ID can be set in config. See [PROVIDERS.md](PROVIDERS.md).

### Outlook / Microsoft 365 (OAuth)

To be completed. Some work tenants block third-party IMAP access; if sign-in fails, see [PROVIDERS.md](PROVIDERS.md).

### App passwords

To be completed. For providers that require them (Gmail without OAuth, iCloud), create an app-specific password in the provider's account settings and enter it in place of your normal password.

### Other providers (password)

To be completed. Enter server names manually if autodiscovery finds nothing.

## Reading and managing mail

To be completed. Delete, archive, mark as spam and mark read/unread are animated and can be undone from the toast for 5 seconds; nothing reaches the server before the undo window closes.

Available in this version: `F5` sync, `Ctrl+Z` undo, `Up`/`Down` (in the message list, or `Alt+Up`/`Alt+Down` anywhere) to open the previous/next message, `Ctrl+Shift+N` add account, `Ctrl+Q` quit.

Always-on shortcuts planned for the full release: `Ctrl+N` compose, `Ctrl+R` reply, `Ctrl+Shift+R` reply-all, `Ctrl+L` forward, `Delete`, `Ctrl+F` search, `Ctrl+Z` undo, `F5` sync.

## Search

Search covers all indexed mail. The first time an account connects, Tailbox downloads the text of every message (not attachments) to build the index; a progress line shows in the sidebar and the app stays usable. Matching ignores diacritics (searching `zolw` finds `żółw`).

| Syntax | Meaning |
|---|---|
| `word word` | messages containing all the words |
| `from:name` | sender |
| `to:name` | recipient |
| `subject:word` | subject |
| `has:attachment` | has an attachment |
| `before:DATE` / `after:DATE` | date range |

Trash and Spam are searched only if enabled in Settings. Exact date formats are to be completed.

## Optional features

Each is a switch in Settings, hidden or off until enabled.

| Feature | Default | Notes |
|---|---|---|
| Desktop notifications (IMAP IDLE) | on | per-account overrides optional |
| Full folder tree | on | |
| Conversation threading | off | |
| Single-key shortcuts (`j/k e # ! / u`) | off | |
| Star / flag | off | |
| Priority header | off | |
| Read-receipt requests | off | |
| HTML compose | off | |
| Auto-load remote images | off | blocked by default; per-sender allow-list |
| WebKit HTML view | off | sanitized, no JavaScript; about 100 MB extra RAM when first opened |
| Signatures | off | |
| CC/BCC fields | hidden | revealed per message |

## Troubleshooting

To be completed.
