# Tailbox User Guide

## Getting started

Tailbox runs on Ubuntu 24.04 LTS and newer. Install the `.deb` (see [Installing](#installing)), start **Tailbox** from the application menu, and press **+** to add your first account.

## Installing

There is no public release yet: build the package with `packaging/docker/build-deb.sh` from the repository root (see [PACKAGING.md](PACKAGING.md)), or download the `tailbox-deb` artifact of a GitHub Actions CI run.

**Ubuntu 24.04 and newer (.deb).** In a local terminal, in the folder with the file:

```bash
sudo apt install ./tailbox_0.1.0-1_amd64.deb
```

`apt` installs the dependencies (GTK 4, libadwaita) and the keyring support. Start **Tailbox** from the application menu or run `tailbox`. Remove it with `sudo apt remove tailbox`; your mail settings in `~/.config/tailbox` and data in `~/.local/share/tailbox` stay.

**Flatpak** (other distributions). See [PACKAGING.md](PACKAGING.md): the manifest is in the repository; a Flathub submission has not been made yet.

## Trying it without an account

Start Tailbox with `--demo` (or `TAILBOX_DEMO=1`) in a local terminal to see it with three fake accounts and sample mail. In demo mode the setup dialog accepts any address; the password `wrong` is rejected so you can see the error path.

To try a real account without keeping anything, start it with `--ephemeral` instead. Tailbox then stores its settings, mail cache and drafts in a temporary folder that is deleted when you quit, keeps passwords in memory rather than in the keyring, and opens as a second window even if Tailbox is already running. A toast at startup reminds you that nothing is saved.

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

Select a message to read it. The reading pane's header bar has buttons for **Archive**, **Delete**, **Mark as Spam** (or **Not Spam** in Junk) and **Mark as Read / Unread**, plus **Reply**, **Reply to All** and **Forward**. Right-click a message in the list for the same actions; only the ones that apply are shown (no Archive inside Archive, Not Spam only in Junk).

To act on several messages at once, `Ctrl`+click rows to add them to the selection or remove them, `Shift`+click to select everything between the row you last clicked and the one you click, or press `Ctrl+A` to select all the messages loaded in the list (scroll down first to load more). The reading pane then shows "N Messages Selected", and the header bar buttons, `Delete` and the right-click menu apply to all of them; right-clicking a row outside the selection acts on that row only. A plain click or `Up` / `Down` goes back to a single message. `Ctrl+A` also works in search results.

Every action takes effect at once and can be undone for 5 seconds: a toast such as "Moved to Trash · Undo" (or "3 messages archived · Undo") appears at the bottom, and its **Undo** button or `Ctrl+Z` brings the messages back. Only one toast is shown at a time: the next action replaces it at once instead of queueing behind it, so only the latest action can be undone, and the earlier ones are sent to the server as soon as they are replaced. Nothing reaches the server before the toast is gone; closing the toast early sends the change right away. If the server later refuses a change for good, the messages come back and an error toast says why.

Deleting a message that is already in **Trash** removes it for good, so Tailbox asks first.

When you delete or move the message you are reading, the next one opens.

**Motion.** A deleted row slides left with a red tint, an archived one slides right with a green tint, a spam row fades to amber and shrinks; then the gap closes. Undo slides the row back. New mail expands in at the top with a short highlight, and the unread dot fades out when a message is marked read. When animations are turned off in the system settings (GTK setting `gtk-enable-animations`), all of this happens instantly.

**Touchpad swipe.** Swipe a row horizontally with two fingers: past 40 % of its width, letting go deletes it (swipe left) or archives it (swipe right); a shorter swipe springs back.

![Deleting a message: the row slides out, with the undo toast](screenshots/delete-light.png)

### Keyboard shortcuts

| Keys | Action |
|---|---|
| `Delete` | Delete the selected message |
| `Ctrl+click` / `Shift+click` (in the list) | Add or remove a message / select the range from the last clicked one |
| `Ctrl+A` | Select all loaded messages in the list |
| `Ctrl+Z` | Undo the latest action (while its toast is visible; an earlier one was replaced and is already sent) |
| `Ctrl+N` / `Ctrl+R` / `Ctrl+Shift+R` / `Ctrl+L` | New message / reply / reply to all / forward |
| `F5` | Sync |
| `Up` / `Down` (in the list), `Alt+Up` / `Alt+Down` | Previous / next message |
| `Ctrl+Shift+N` | Add account |
| `Ctrl+Q` | Quit |

`Delete`, `Ctrl+A` and `Ctrl+Z` do nothing while you type in a text field (there they edit the text), and the window shortcuts are off while a dialog is open.

**Single-key shortcuts** (off by default; turn on *Single-key shortcuts* in Preferences → Advanced): `e` archive, `#` delete, `!` spam, `u` mark unread, `j` / `k` next / previous message, `/` search. They never fire while a text field has the keyboard.

`Ctrl+F` always opens the search box (it works while you type, and without single-key shortcuts).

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

Press `Ctrl+F` (or `/` with single-key shortcuts on), or the magnifier in the message list header, and start typing. Results follow your typing: Tailbox waits 80 ms after the last key before it searches. The list switches to *Search* with the number of results, best match first, matches marked in the subject and preview, and a coloured stripe per account when you have several. Open, reply to, archive or delete a result as in any folder. `Esc`, the magnifier, or choosing a folder in the sidebar leaves search and clears the box.

Search always covers all accounts and all indexed folders, not just the one you were looking at.

**Syntax reference**

| You type | Matches |
|---|---|
| `invoice march` | all words, anywhere (from, to, subject, body, attachment names) (`inv` finds `invoice`, see below for short words) |
| `"exact phrase"` | the words next to each other, in that order |
| `from:anna` or `from:"anna kowalska"` | sender name or address |
| `to:bob@example.com` | recipient name or address |
| `subject:report` or `subject:"q3 report"` | words in the subject only |
| `has:attachment` | messages with at least one attachment |
| `after:2024-01-31` | dated on or after that day (UTC) |
| `before:2024-02-29` | dated before that day (UTC) |

Combine them freely; everything must match: `from:anna subject:"q3 report" has:attachment after:2024-01-01`. Keys are case-insensitive. Dates are `YYYY-MM-DD` (`YYYY/MM/DD` also works). Text that does not parse as a filter (an unknown key such as `foo:bar`, an impossible date, an empty value) is searched as a plain word, so a typo never produces an error. An unclosed quote runs to the end of the line. Single letters and two-letter words match whole words only; from three letters on they match as prefixes. `is:unread` is not supported yet.

While the first index of an account is still running, older messages may be missing from the results; the line at the bottom of the sidebar shows the progress (*Indexing 12 400 / 48 000*).

![Search, light](screenshots/search-light.png)

## Notifications

New mail in an Inbox raises a desktop notification (on by default; *Desktop notifications* in Preferences → Advanced). Tailbox keeps a second connection in IMAP IDLE on each Inbox, so a message shows up within seconds. A server without IDLE is polled every few minutes instead; if the connection drops, Tailbox reconnects with a growing, randomised delay. *Show message details* (same page, on by default) controls whether it names the sender and subject; turn it off to keep them off the lock screen.

- One new message: the sender is the title and the subject the text. Several at once are grouped into one notification ("3 new messages", with the first senders).
- No notification while Tailbox is the focused window and already shows the Unified Inbox or the Inbox the message arrived in. Another folder, another account or a window in the background still notifies.
- Clicking a notification brings Tailbox forward and opens the message (for a group: the Unified Inbox).
- Already-read messages, and mail found during the first back-fill, never notify.

## Preferences

Open **Preferences** from the main menu (☰) or with `Ctrl+,`. Changes apply at once and are saved to `config.toml`; there is no Save button.

| Page | What is there |
|---|---|
| Accounts | The configured accounts and **Add Account…** |
| Appearance | Color scheme (follow system, light, dark), animations, the folder tree |
| Reading | Stars, message priority, conversation threading; HTML mail: the rich HTML view and remote images |
| Advanced | Desktop notifications, single-key shortcuts, read receipts, HTML compose, signatures, and the message cache size |

Optional features are **off** until you switch them on (only desktop notifications and the folder tree start on). A switch that is greyed out explains why: *Not available yet* means the feature is not implemented in this version, and *Load remote images* waits for the rich HTML view. Turning on **Message priority** shows "High priority" or "Low priority" above the subject of such messages. **Single-key shortcuts** enables `j k e # ! u /` (see Keyboard shortcuts).

The message cache size and the notification switch's effect on the background connection apply after restarting Tailbox; everything else applies immediately. `--color-scheme light|dark` on the command line overrides the saved color scheme for that run.

### Rich HTML view

Mail is shown as plain text by default. **Reading → Rich HTML view** switches to rendered HTML. When it is on and a message has an HTML part, that part is cleaned first (scripts, styles, forms and trackers are removed) and shown in a sandboxed WebKit view: JavaScript is off, nothing is stored on disk, links open in your default browser, and remote images are blocked unless you also turn on **Load remote images**. The view exists only while such a message is open, so it costs no memory otherwise (about 100 MB while open).

## Optional features

All optional features are switches in **Preferences** (see above). Only desktop notifications and the folder tree start on.

| Feature | Default | State in 0.1 |
|---|---|---|
| Desktop notifications (IMAP IDLE) | on | available |
| Full folder tree | on | available |
| Single-key shortcuts (`j k e # ! u /`) | off | available |
| Star / flag | off | available |
| Message priority | off | available |
| Rich HTML view (sanitized WebKit) | off | about 100 MB extra RAM while an HTML message is open |
| Load remote images | off | needs the rich HTML view |
| Conversation threading | off | planned |
| Read-receipt requests | off | planned |
| HTML compose | off | planned |
| Signatures | off | planned |

CC and BCC fields are hidden until you reveal them in the compose window.

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| "No OAuth client id is configured" | This build has no built-in Google or Microsoft client id. Register your own and put it in `config.toml` (see [PROVIDERS.md](PROVIDERS.md)), or use an app password. |
| "The sign-in expired or was revoked; sign in again" (`invalid_grant`) | The refresh token no longer works: you revoked access, changed the password, or Google's testing mode expired it (7 days). Remove the account's sign-in and sign in again from the account settings. |
| Microsoft 365 work account fails after sign-in | Your tenant may block third-party IMAP or require administrator consent. Ask the administrator to enable IMAP and SMTP AUTH for your mailbox and to approve the app; see [PROVIDERS.md](PROVIDERS.md). |
| "Sign-in timed out after 300 s" | The browser redirect never arrived (tab closed, wrong browser profile, firewall blocking 127.0.0.1). Start the sign-in again. |
| "keyring: ..." error, or no password prompt | The keyring is locked or no Secret Service is running. Unlock "Login" in Seahorse (or log out and in again) and retry. |
| Password rejected but correct | Provider needs an app password or IMAP enabled (Gmail, Yahoo, iCloud, Polish providers). See the sections above. |
