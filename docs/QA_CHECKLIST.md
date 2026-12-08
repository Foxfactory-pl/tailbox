# Manual QA checklist

Manual acceptance checks for releases (DESIGN.md §9, item 4). They need **real accounts and a real desktop session** (browser, keyring, D-Bus), so they cannot run in CI. Run them on Ubuntu 24.04 and 26.04. Tick each box and note the date, build and tester in the release PR.

Sections are added per milestone. M3 is complete below; M4 to M7 will be added with those milestones.

## M3: Auth

### Prerequisites

- [ ] A build with real OAuth client ids (build-time `TAILBOX_GOOGLE_CLIENT_ID`, `TAILBOX_GOOGLE_CLIENT_SECRET`, `TAILBOX_MICROSOFT_CLIENT_ID`) or `[oauth]` overrides in `config.toml` (see [PROVIDERS.md](PROVIDERS.md)).
- [ ] GNOME Keyring unlocked (log in to the desktop session normally).
- [ ] Seahorse ("Passwords and Keys") open, to inspect items. Search for "Tailbox".
- [ ] Test accounts: a cyberFolks mailbox, a Gmail account (added as a test user if the client is in testing mode), a personal Outlook.com account, a Microsoft 365 work account.
- [ ] `RUST_LOG=debug` when starting the app from a local terminal, so the logs can be checked in (i).

### (a) cyberFolks password account

- [ ] Start account setup, enter the cyberFolks address and choose the cyberFolks provider (helper `builtin::cyberfolks(email, server)`) or enter the `sNNN.cyber-folks.pl` host manually: IMAP 993 TLS, SMTP 465 TLS. Expected: settings are filled in, auth is password.
- [ ] Enter a **wrong** password. Expected: an authentication error, the account is not added, and Seahorse shows **no** new "Tailbox" item.
- [ ] Enter the **right** password. Expected: connection test passes, the account is added.
- [ ] In Seahorse an item "Tailbox password for `<id>`" exists. Its attributes (Properties, Details) are `xdg:schema` = `pl.foxfactory.Tailbox.Secret`, `application` = `tailbox`, `account` = the account id, `kind` = `password`.
- [ ] Restart Tailbox. Expected: the account connects without asking for the password.
- [ ] `config.toml` contains no password.

### (b) Gmail OAuth

- [ ] Add a Gmail address, choose Sign in with Google. Expected: the system browser opens Google's consent page for the address (login hint).
- [ ] Approve (click through the "unverified app" warning if shown). Expected: the browser lands on a page on `127.0.0.1` saying "Signed in", and Tailbox adds the account.
- [ ] Seahorse shows "Tailbox OAuth refresh token for `<id>`" with `kind` = `refresh-token`, and no item for the access token.
- [ ] Mail loads over IMAP (XOAUTH2).
- [ ] Leave the app running for more than one hour (or force expiry by changing the system clock forward by 2 hours). Expected: the next sync works; the access token was refreshed without a browser.
- [ ] Revoke access at myaccount.google.com, Security, Third-party access. Expected: at the next refresh Tailbox reports that the sign-in expired and asks to sign in again (no crash, no retry loop). Signing in again works.

### (c) Outlook.com personal account

- [ ] Add an `@outlook.com` address. Expected: only Sign in with Microsoft is offered.
- [ ] Sign in. Expected: Microsoft consent page (IMAP and SMTP permissions), "Signed in" page on 127.0.0.1, account added, mail loads.
- [ ] Refresh token item present in Seahorse. Access token refresh works after more than one hour.

### (d) Microsoft 365 work account

- [ ] Sign in with a work account from a tenant that allows IMAP. Expected: works as in (c); administrator consent may be requested.
- [ ] Sign in with a work account from a tenant that blocks IMAP (or has no consent for the app). Expected: a clear error that mentions the tenant restriction and points to [PROVIDERS.md](PROVIDERS.md); nothing is stored in Seahorse.

### (e) Gmail app password

- [ ] Create an app password (myaccount.google.com, Security, App passwords). Add the Gmail address and choose password sign-in with the app password. Expected: connection test passes, "Tailbox password for `<id>`" appears, mail loads.
- [ ] Entering the normal Google password instead fails with an authentication error and stores nothing.

### (f) Flatpak

- [ ] Install the Flatpak build. Add a password account and a Gmail OAuth account. Expected: both work; secrets are stored through the secret portal (no direct Secret Service access in the sandbox), and the browser opens through the portal.
- [ ] Restart the app and reboot the session. Expected: accounts still connect.

### (g) Browser closed or ignored

- [ ] Start Gmail sign-in, close the browser tab, and do nothing. Expected: after 5 minutes Tailbox shows "sign-in timed out" with a clear message, the loopback port is closed, nothing is stored, and a new sign-in attempt works.
- [ ] Start a sign-in and cancel at the consent page (Deny). Expected: a "sign-in failed" page in the browser and an error in Tailbox; nothing stored.

### (h) Removing an account

- [ ] Remove the cyberFolks account. Expected: its "Tailbox password" item disappears from Seahorse.
- [ ] Remove the Gmail and Outlook OAuth accounts. Expected: their refresh-token items disappear.
- [ ] Removing an account does not touch other accounts' items.

### (i) No secrets in logs

- [ ] With `RUST_LOG=debug`, run all of (a) to (e). Search the whole log for the passwords, the app password, `refresh_token`, `access_token`, the authorization `code` and `Bearer`/XOAUTH2 strings. Expected: none appear. Account ids and host names may appear.

## M4 to M7

To be added with those milestones.
