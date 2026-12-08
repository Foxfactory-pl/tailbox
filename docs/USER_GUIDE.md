# Tailbox User Guide

> Skeleton: **to be completed as features land.** Facts below come from the design plan and may change before release.

## Getting started

Tailbox targets Ubuntu 24.04 LTS and newer. Install instructions will be added with the `.deb` and Flatpak packages (M7).

## Trying it without an account

Start Tailbox with `--demo` (or `TAILBOX_DEMO=1`) in a local terminal to see it with three fake accounts and sample mail. In demo mode the setup dialog accepts any address; the password `wrong` is rejected so you can see the error path.

## Account setup

Press the **+** button in the sidebar (or `Ctrl+Shift+N`). The dialog asks for your e-mail address, shows the detected server settings (editable), then asks you to sign in with a password or, for Google and Microsoft, through your browser. Tailbox tests the connection before it saves the account.

To find the servers, Tailbox tries its built-in provider table first, then the domain's own autoconfig file, then Thunderbird's ISPDB, then common host names (`imap.`, `mail.`, the bare domain). If nothing works you can enter the servers by hand. Only TLS connections are offered (IMAP 993, SMTP 465 or STARTTLS); plaintext is refused. Provider settings are listed in [PROVIDERS.md](PROVIDERS.md).

Tailbox connects to both the IMAP and the SMTP server before it saves anything. If the test fails, nothing is stored and you can correct the settings or password and retry.

**What is stored where.** Server settings and the account list go in `config.toml` (no secrets). Passwords, app passwords and OAuth refresh tokens go only in the GNOME Keyring (or the secret portal in Flatpak), and only after the connection test succeeded. OAuth access tokens are kept in memory and never written to disk. Removing an account deletes its keyring items. You can inspect them in Seahorse ("Passwords and Keys"); they are named "Tailbox password for ..." and "Tailbox OAuth refresh token for ...".

### Password accounts

For providers that accept your normal password (for example cyberFolks and most small hosts), enter the address and password. The login name is the full address unless you change it. For cyberFolks the server is the `sNNN.cyber-folks.pl` host from your hosting panel.

### App passwords

Some providers refuse your normal password for mail programs; create an app password and enter it in place of the password:

| Provider | Where to create it |
|---|---|
| Gmail | myaccount.google.com, Security, 2-Step Verification, App passwords (2-Step Verification must be on) |
| Yahoo | Account Security, Generate app password |
| iCloud | appleid.apple.com, Sign-In and Security, App-Specific Passwords |
| Fastmail | Settings, Privacy & Security, Integrations, New app password |

### Gmail (OAuth)

Choose **Sign in with Google**. Tailbox opens your system browser on Google's consent page; after you approve, the browser shows "Signed in" (a page on 127.0.0.1) and you can close the tab. Tailbox waits 5 minutes for you. Google warns that the app is unverified while it is in testing mode (risk R1): click Advanced and continue, or use an app password instead. To use your own OAuth client, see [PROVIDERS.md](PROVIDERS.md).

### Outlook / Microsoft 365 (OAuth)

Choose **Sign in with Microsoft**; it works like Gmail. Outlook.com, Hotmail and Live accounts can only use OAuth. Some work tenants block third-party IMAP; see Troubleshooting.

### Polish providers (Onet, WP, Interia, o2)

These must allow IMAP first: sign in to the webmail, open the mail settings and enable access from mail programs (IMAP). Some, such as Onet, may also ask for an app password. These settings are not verified yet, so if the connection test fails, check the host names in [PROVIDERS.md](PROVIDERS.md) and enter them manually.

### Other providers (manual entry)

If autodiscovery finds nothing, enter the IMAP and SMTP host, port and security (TLS or STARTTLS) yourself, with your login name and password.

## Reading and managing mail

To be completed. Delete, archive, mark as spam and mark read/unread are animated and can be undone from the toast for 5 seconds; nothing reaches the server before the undo window closes.

Available in this version: `F5` sync, `Ctrl+Z` undo, `Up`/`Down` (in the message list, or `Alt+Up`/`Alt+Down` anywhere) to open the previous/next message, `Ctrl+Shift+N` add account, `Ctrl+Q` quit.

Always-on shortcuts planned for the full release: `Delete`, `Ctrl+F` search, `Ctrl+Z` undo, `F5` sync.

## Writing messages

`Ctrl+N` writes a new message, `Ctrl+R` replies, `Ctrl+Shift+R` replies to everybody and `Ctrl+L` forwards the message open in the reading pane. The compose window floats over the main window and fills the pane on narrow windows.

![Compose, light](screenshots/compose-light.png)

- **From** is shown only when you have several accounts; a reply is sent from the account that received the message.
- **To** shows a chip under the field for every address. Text that is not an address is flagged in red and blocks sending; the tooltip of **Send** says what is missing. **Cc** and **Bcc** stay hidden until you press their buttons.
- The body is plain text. A reply quotes the original and puts the cursor below it.
- The paperclip attaches files through the system file chooser; remove one with the x on its chip. Above about 25 MB a warning appears, because most servers refuse more.
- `Ctrl+Enter` (or **Send**) sends. The window closes at once and a toast follows the message: "Sending…", then "Message sent", or "queued" when you are offline; it goes out when the connection is back, even after a restart. If the server refuses it, you can retry, save it as a draft or discard it.
- Tailbox keeps a local copy of what you type every 3 seconds (`$XDG_DATA_HOME/tailbox/drafts`, deleted after sending and after 30 days). Closing the window with unsent text saves it to the **Drafts** folder of the account.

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

| Symptom | Cause and fix |
|---|---|
| "No OAuth client id is configured" | This build has no built-in Google or Microsoft client id. Register your own and put it in `config.toml` (see [PROVIDERS.md](PROVIDERS.md)), or use an app password. |
| "The sign-in expired or was revoked; sign in again" (`invalid_grant`) | The refresh token no longer works: you revoked access, changed the password, or Google's testing mode expired it (7 days). Remove the account's sign-in and sign in again from the account settings. |
| Microsoft 365 work account fails after sign-in | Your tenant may block third-party IMAP or require administrator consent. Ask the administrator to enable IMAP and SMTP AUTH for your mailbox and to approve the app; see [PROVIDERS.md](PROVIDERS.md). |
| "Sign-in timed out after 300 s" | The browser redirect never arrived (tab closed, wrong browser profile, firewall blocking 127.0.0.1). Start the sign-in again. |
| "keyring: ..." error, or no password prompt | The keyring is locked or no Secret Service is running. Unlock "Login" in Seahorse (or log out and in again) and retry. |
| Password rejected but correct | Provider needs an app password or IMAP enabled (Gmail, Yahoo, iCloud, Polish providers). See the sections above. |
