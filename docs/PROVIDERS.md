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
