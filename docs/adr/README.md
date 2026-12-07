# Architecture Decision Records

Each file records one decision from section 3 of [../DESIGN.md](../DESIGN.md), in the [MADR](https://adr.github.io/madr/) format: Title, Status, Date, Context and Problem Statement, Considered Options, Decision Outcome (with positive and negative consequences), and Pros and Cons of the Options.

| # | Decision | Status |
|---|---|---|
| [0001](0001-rust-gtk4-libadwaita.md) | Rust, GTK4 and libadwaita | accepted |
| [0002](0002-pure-reducer-view-models.md) | Pure reducer and view-models | accepted |
| [0003](0003-tokio-background-runtime.md) | tokio on a background thread | accepted |
| [0004](0004-async-imap.md) | async-imap for IMAP | accepted |
| [0005](0005-lettre-smtp.md) | lettre for SMTP | accepted |
| [0006](0006-rustls-tls.md) | rustls with the platform verifier | accepted |
| [0007](0007-mail-parser-builder.md) | mail-parser and mail-builder | accepted |
| [0008](0008-sqlite-fts5-storage.md) | SQLite with FTS5 | accepted |
| [0009](0009-oo7-secrets.md) | oo7 for secrets | accepted |
| [0010](0010-oauth2-pkce-loopback.md) | OAuth2 with PKCE and loopback | accepted |
| [0011](0011-html2text-default-webkit-optional.md) | html2text default, WebKit optional | accepted |
| [0012](0012-toml-config-xdg.md) | TOML configuration in XDG directories | accepted |
| [0013](0013-errors-and-logging.md) | Errors and logging | accepted |
| [0014](0014-packaging-deb-flatpak.md) | .deb primary, Flatpak optional | accepted |

## Adding or changing a decision

1. Copy the structure of any existing ADR; use the next number and a short kebab-case name: `NNNN-short-title.md`.
2. Fill in Status (`proposed`, `accepted`, `deprecated`, or `superseded by NNNN`) and Date.
3. Never rewrite an accepted ADR to reverse it: add a new ADR that supersedes it and update the old Status line.
4. Add a row to the table above and update [../ARCHITECTURE.md](../ARCHITECTURE.md) if structure changed.
