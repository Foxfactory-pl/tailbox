# Provider notes

> Skeleton: **to be completed as features land.** Entries record what is known from the design plan; verified settings and screenshots follow in M3.

## Gmail

- Sign-in: OAuth2 (scope `https://mail.google.com/`) or an app password.
- **OAuth caveat (risk R1):** Google limits unverified apps that request this restricted scope (100-user cap, "unverified app" warning). v1 ships a testing-mode client ID; you can supply your own client ID in config, or use an app password (requires 2-Step Verification on the Google account).
- Labels appear as folders. Only `[Gmail]/All Mail` is full-text indexed, deduplicated by `X-GM-MSGID`, so multi-label messages are indexed once.
- Archive removes the `\Inbox` label instead of moving the message.
- Gmail saves sent mail itself; Tailbox does not `APPEND` to Sent.
- Capabilities used: `X-GM-EXT-1`, `MOVE`, `CONDSTORE`/`QRESYNC` where offered.

## Outlook / Microsoft 365

- Sign-in: OAuth2, scopes `IMAP.AccessAsUser.All SMTP.Send offline_access`, multi-tenant app registration.
- **Tenant caveat (risk R2):** some work or school tenants block third-party IMAP. Tailbox shows an error pointing here; ask your administrator to allow IMAP/SMTP AUTH or use another account.
- Outlook saves sent mail itself; Tailbox does not `APPEND` to Sent.

## iCloud

- Sign-in: app-specific password only (generate it at appleid.apple.com with two-factor authentication enabled).
- Folder roles and capabilities: to be completed after testing; Tailbox falls back to the localized folder-name table if SPECIAL-USE is missing.

## cyberFolks

- Sign-in: account password over implicit TLS. Used as the reference password account for M3 testing.
- Server names, Polish folder names (for example `Wysłane`, `Kosz`) and behaviour: to be completed. Role detection uses the name heuristic table when SPECIAL-USE is absent.

## General quirks

- Folder roles: SPECIAL-USE first, then a localized name table (`Sent`, `Wysłane`, `Spam`, `Junk`, `Kosz` ...).
- A UIDVALIDITY change triggers a full resync of that folder (risk R9).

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
