# 10. OAuth2 with PKCE and loopback redirect

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

Gmail and Microsoft 365 require OAuth2 for IMAP/SMTP (XOAUTH2). A desktop app cannot keep a client secret. Which flow?

## Considered Options

* Authorization Code with PKCE and a loopback redirect (RFC 8252)
* Device-code flow

## Decision Outcome

Chosen option: "Authorization Code + PKCE with loopback redirect", using the `oauth2` crate. The listener binds to `127.0.0.1:<random port>`, accepts one request, checks `state` and times out after 5 minutes. The system browser is opened through `gtk::UriLauncher`. Refresh tokens go to the keyring; access tokens refresh 60 s before expiry. Scopes: Google `https://mail.google.com/`; Microsoft `IMAP.AccessAsUser.All SMTP.Send offline_access`. Client IDs are compiled in and overridable in config (risks R1, R2).

### Positive Consequences

* Best UX: one browser click, no code to copy.
* Standard, secure for public clients.

### Negative Consequences

* Google restricts unverified apps with this scope; mitigated by a user-supplied client ID and the documented app-password path.

## Pros and Cons of the Options

### Device-code flow

* Bad, because the user must copy a code between devices, a worse UX.
