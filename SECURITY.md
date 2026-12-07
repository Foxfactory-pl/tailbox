# Security Policy

## Reporting a vulnerability

Please report vulnerabilities **privately** by email to `security@foxfactory.pl` (placeholder address until the project mailbox is set up). Do not open a public issue. Include the affected version, reproduction steps and impact. You will get an acknowledgement, and we will coordinate a fix and disclosure with you.

## Supported versions

Tailbox is pre-alpha (M0 scaffold). No released version is supported yet. Once releases exist, the latest release will receive security fixes.

## Security model (summary)

- TLS only, validated against the system certificate store. Plaintext IMAP/SMTP is not offered.
- Secrets (passwords, OAuth refresh tokens) live only in the keyring (Secret Service through `oo7`) and are never written to config, logs or crash output; `tracing` fields use a `Redacted<T>` wrapper.
- HTML mail: JavaScript is never enabled. Remote content (including tracking pixels) is blocked by default. `ammonia` sanitizes HTML before the optional WebKit view sees it.
- Attachments are saved and opened through `gtk::FileLauncher` / portals. Nothing is auto-executed.
- The SQLite database and body cache are created with `0600` permissions. Disk encryption is left to the OS.
- The OAuth loopback listener binds only to 127.0.0.1, accepts one request, verifies `state`, and times out after 5 minutes.
- Dependencies are audited in CI with `cargo-deny` (licenses, advisories, duplicates).

Full details: section 6 of [docs/DESIGN.md](docs/DESIGN.md).
