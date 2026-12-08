# Provider notes

Settings below come from the built-in table in `crates/tailbox-auth/src/discovery/builtin.rs`. Tailbox checks it first, then the domain's autoconfig, then Mozilla's ISPDB, then hostname guesses, then manual entry.

## Built-in provider settings

| Provider | Domains | IMAP | SMTP | Auth | Note |
|---|---|---|---|---|---|
| Gmail | gmail.com, googlemail.com | `imap.gmail.com:993` TLS | `smtp.gmail.com:465` TLS | OAuth2 (Google) or app password | app password needs 2-Step Verification |
| Outlook | outlook.com, hotmail.com, live.com, msn.com and regional variants (outlook.pl, outlook.de, hotmail.co.uk, ...) | `outlook.office365.com:993` TLS | `smtp.office365.com:587` STARTTLS | OAuth2 (Microsoft) only | Microsoft disabled password IMAP/SMTP |
| Fastmail | fastmail.com, .fm, .net, .org, messagingengine.com | `imap.fastmail.com:993` TLS | `smtp.fastmail.com:465` TLS | app password | |
| iCloud | icloud.com, me.com, mac.com | `imap.mail.me.com:993` TLS | `smtp.mail.me.com:587` STARTTLS | app-specific password | user name is the full address |
| Yahoo | yahoo.com and regional variants, ymail.com, rocketmail.com | `imap.mail.yahoo.com:993` TLS | `smtp.mail.yahoo.com:465` TLS | app password | |
| Onet | onet.pl, onet.eu, op.pl, poczta.onet.pl, vp.pl, autograf.pl, buziaczek.pl, spoko.pl | `imap.poczta.onet.pl:993` TLS | `smtp.poczta.onet.pl:465` TLS | password | to be verified; enable IMAP in webmail first, an app password may be needed |
| WP | wp.pl | `imap.wp.pl:993` TLS | `smtp.wp.pl:465` TLS | password | to be verified; enable IMAP in webmail first |
| Interia | interia.pl, interia.eu, poczta.fm, interia.com | `poczta.interia.pl:993` TLS | `poczta.interia.pl:465` TLS | password | to be verified; enable IMAP in webmail first |
| o2 | o2.pl, tlen.pl, go2.pl, prokonto.pl | `poczta.o2.pl:993` TLS | `poczta.o2.pl:465` TLS | password | to be verified; enable IMAP in webmail first |
| cyberFolks | customers' own domains | `sNNN.cyber-folks.pl:993` TLS | same host `:465` TLS | password | see below |

The Polish provider settings (Onet, WP, Interia, o2) were written from public documentation and have **not been tested live**. If one fails, report it; the manual entry form always works.

## Registering your own OAuth client

Tailbox ships client ids for Gmail and Microsoft sign-in only when the packager supplies them at build time. Without them, the built-in ids are placeholders starting with `tailbox-placeholder-`, and "sign in with browser" fails with an error that points here. You can register your own client (free, a few minutes) and put it in `config.toml`:

```toml
[oauth]
google_client_id = "1234-abc.apps.googleusercontent.com"
google_client_secret = "GOCSPX-..."
microsoft_client_id = "00000000-0000-0000-0000-000000000000"
```

Restart Tailbox after editing. Empty values are ignored. Tailbox always redirects to `http://127.0.0.1:<random port>/` (RFC 8252 loopback).

### Google Cloud

1. Open the [Google Cloud console](https://console.cloud.google.com/) and create a project (any name).
2. You do not need to enable the Gmail API: IMAP and SMTP are not API calls.
3. Go to APIs & Services, OAuth consent screen. Choose user type External, fill in app name and your e-mail address.
4. Under scopes, add `https://mail.google.com/` (a restricted scope). Leave the publishing status on **Testing** and add your own Google address under Test users.
5. Testing mode allows up to 100 test users, and Google shows an "unverified app" warning at sign-in (click Advanced, then continue). In Testing mode Google also expires refresh tokens after 7 days; sign in again when asked. Passing Google's verification for restricted scopes needs a security assessment, which is why this is risk R1 in DESIGN.md. An app password avoids all of this.
6. Go to Credentials, Create credentials, OAuth client ID, application type **Desktop app**. Copy the client ID and the client secret into `google_client_id` and `google_client_secret`. For desktop apps Google requires the secret even though it is not truly secret.

### Microsoft Entra ID (Azure)

1. Open the [Entra admin center](https://entra.microsoft.com/) (or Azure portal), App registrations, New registration.
2. Supported account types: **Accounts in any organizational directory and personal Microsoft accounts**. This matches the `common` endpoint Tailbox uses.
3. Redirect URI: platform **Mobile and desktop applications** (public client), value `http://localhost`. If the portal accepts it, also add `http://127.0.0.1`. Microsoft ignores the port of a loopback redirect, so `http://127.0.0.1:<random port>/` matches. If the portal refuses `127.0.0.1`, edit the Manifest and add it under `replyUrlsWithType` with type `InstalledClient`.
4. Authentication, Advanced settings: set **Allow public client flows** to Yes. Do not create a client secret.
5. API permissions, Add a permission, APIs my organization uses, search for **Office 365 Exchange Online**, Delegated permissions: `IMAP.AccessAsUser.All` and `SMTP.Send`. `offline_access` (Microsoft Graph, delegated) is needed for refresh tokens. Personal accounts consent at sign-in; work tenants may need administrator consent.
6. Copy the Application (client) ID into `microsoft_client_id`.

Tailbox requests the scopes as full URIs: `https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send offline_access`.

### For packagers

Compile the ids in with environment variables set when running `cargo build`:

| Variable | Used for |
|---|---|
| `TAILBOX_GOOGLE_CLIENT_ID` | Google client id |
| `TAILBOX_GOOGLE_CLIENT_SECRET` | Google client secret |
| `TAILBOX_MICROSOFT_CLIENT_ID` | Microsoft application id |

They are read with `option_env!`, so changing them needs a rebuild. `config.toml` values override them at run time.

## Gmail

- Sign-in: OAuth2 (scope `https://mail.google.com/`) or an app password.
- **OAuth caveat (risk R1):** Google limits unverified apps that request this restricted scope (100-user cap, "unverified app" warning). Use a client id of your own (above), or an app password (create at myaccount.google.com, Security, App passwords; needs 2-Step Verification).
- Labels appear as folders. Only `[Gmail]/All Mail` is full-text indexed, deduplicated by `X-GM-MSGID`, so multi-label messages are indexed once.
- Archive removes the `\Inbox` label instead of moving the message.
- Gmail saves sent mail itself; Tailbox does not `APPEND` to Sent.
- Capabilities used: `X-GM-EXT-1`, `MOVE`, `CONDSTORE`/`QRESYNC` where offered.

## Outlook / Microsoft 365

- Sign-in: OAuth2 through the `common` (multi-tenant plus personal) endpoint. Password sign-in no longer works for these accounts, so the built-in table offers OAuth only.
- **Tenant caveat (risk R2):** some work or school tenants block third-party IMAP, or require administrator consent for the app. Ask your administrator to enable IMAP and SMTP AUTH for the mailbox (Exchange admin center, Mail flow settings) and to consent to the application, or use another account.
- A work account on a custom domain is not in the built-in table; Tailbox relies on the domain's autoconfig for it.
- Outlook saves sent mail itself; Tailbox does not `APPEND` to Sent.

## iCloud

- Sign-in: app-specific password only (generate it at appleid.apple.com with two-factor authentication enabled). The user name is the full address.
- Folder roles and capabilities: to be completed after testing; Tailbox falls back to the localized folder-name table if SPECIAL-USE is missing.

## cyberFolks

- Sign-in: account password over implicit TLS (IMAP 993, SMTP 465). Used as the reference password account for M3 testing.
- cyberFolks runs mail for customers' own domains, so it cannot be recognized by domain. The server is a host such as `sNNN.cyber-folks.pl` shown in your hosting panel; the app builds the settings with `builtin::cyberfolks(email, server)` (IMAP and SMTP on the same host), or you enter the host manually. The login is the full address.
- Polish folder names (for example `Wysłane`, `Kosz`) and further behaviour: to be completed. Role detection uses the name heuristic table when SPECIAL-USE is absent.

## General quirks

- Folder roles: SPECIAL-USE first, then a localized name table (`Sent`, `Wysłane`, `Spam`, `Junk`, `Kosz` ...).
- A UIDVALIDITY change triggers a full resync of that folder (risk R9).
- Unknown domains: autoconfig and ISPDB are tried first; hostname guesses (`imap.<domain>`, `mail.<domain>`, `<domain>`) are only used when you confirm them by a successful connection test.

## IMAP and Gmail quirks handled by the sync engine (M2)

These are implemented in `crates/tailbox-sync`; the module rustdoc has the details.

### Gmail

- **Detection:** the `X-GM-EXT-1` capability. Nothing is keyed on the host name.
- **Labels are folders.** A message with three labels appears in three folders with three
  different UIDs. Tailbox caches headers per folder (what the user sees) but builds the
  full-text index **only from `[Gmail]/All Mail`** (`[Google Mail]/All Mail` in some locales;
  found through the SPECIAL-USE `\All` attribute, falling back to the path). Each indexed
  message's `X-GM-MSGID` is remembered for the run, so a message is indexed once.
- **Archive** from INBOX removes the `\Inbox` label (`UID STORE -X-GM-LABELS (\Inbox)`)
  instead of moving the message. Archive from another label moves it to All Mail.
- **Delete** moves to `[Gmail]/Trash` (SPECIAL-USE `\Trash`); Gmail then removes all labels.
- **Spam / not spam** move to and from `[Gmail]/Spam` and set `$Junk` / `$NotJunk`.
- **Sent mail** is filed by Gmail itself, so Tailbox does not `APPEND` a copy to Sent.

### Outlook / Microsoft 365

- Hosts ending in `outlook.com`, `office365.com`, `hotmail.com` or `live.com` file sent mail
  themselves: no `APPEND` to Sent.

### Generic IMAP

- **TLS only.** Implicit TLS (993/465) or STARTTLS (143/587). A server that does not offer
  STARTTLS when it is configured is refused; there is no plaintext fallback. Certificates
  are checked against the system store (`rustls-platform-verifier`).
- **Folder roles:** account overrides, then SPECIAL-USE (`\Sent \Drafts \Trash \Junk
  \Archive \All`), then a localized name table (English, Polish, German, French, Spanish,
  Italian, Dutch, Portuguese, Czech: `Wysłane`, `Kosz`, `Elementy usunięte`, `Papierkorb`
  ...). Each role is given to one folder only, so `Old/Sent` does not compete with `Sent`.
- **Folder names** are encoded as modified UTF-7 (RFC 3501), so `Wysłane` works on servers
  without `UTF8=ACCEPT`.
- **Flags:** with CONDSTORE only messages changed since the last HIGHESTMODSEQ are fetched;
  with QRESYNC expunges come from `VANISHED (EARLIER)`. Without CONDSTORE all flags are
  re-read in chunks of 1000 UIDs, and expunges are found by diffing `UID SEARCH ALL`.
- **MOVE:** `UID MOVE` when advertised, otherwise `UID COPY` + `\Deleted` + `UID EXPUNGE`.
  The fallback and permanent deletes need UIDPLUS; without it they fail with a clear error
  rather than run a plain `EXPUNGE`, which could remove other messages marked `\Deleted`.
- **UIDVALIDITY change:** the folder's cache, index entries and index checkpoint are dropped
  and the folder is synced from scratch (risk R9). Pending operations that target the old
  UIDVALIDITY fail and are reverted in the UI.
- **IDLE** is re-issued every 25 minutes (RFC 2177 lets servers drop it after 29). Servers
  without IDLE are polled.
