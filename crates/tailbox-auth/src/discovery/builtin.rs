//! Built-in provider table: settings for well-known providers, keyed by domain.

use super::{DiscoveredConfig, DiscoverySource, domain_of};
use tailbox_core::{AuthKind, OAuthProvider, Security, ServerCfg};

/// One provider's settings and the domains it serves.
struct Provider {
    name: &'static str,
    domains: &'static [&'static str],
    imap: (&'static str, u16, Security),
    smtp: (&'static str, u16, Security),
    auth: &'static [AuthKind],
    note: Option<&'static str>,
}

const PASSWORD: &[AuthKind] = &[AuthKind::Password];

static PROVIDERS: &[Provider] = &[
    Provider {
        name: "Gmail",
        domains: &["gmail.com", "googlemail.com"],
        imap: ("imap.gmail.com", 993, Security::Tls),
        smtp: ("smtp.gmail.com", 465, Security::Tls),
        auth: &[AuthKind::OAuth2(OAuthProvider::Google), AuthKind::Password],
        note: Some(
            "Password sign-in needs an app password, which requires 2-Step Verification on the Google account.",
        ),
    },
    Provider {
        name: "Outlook",
        domains: &[
            "outlook.com",
            "hotmail.com",
            "live.com",
            "msn.com",
            "outlook.pl",
            "outlook.de",
            "outlook.fr",
            "outlook.es",
            "outlook.it",
            "outlook.co.uk",
            "hotmail.co.uk",
            "hotmail.de",
            "hotmail.fr",
            "hotmail.es",
            "hotmail.it",
            "live.co.uk",
            "live.de",
            "live.fr",
        ],
        imap: ("outlook.office365.com", 993, Security::Tls),
        smtp: ("smtp.office365.com", 587, Security::StartTls),
        auth: &[AuthKind::OAuth2(OAuthProvider::Microsoft)],
        note: Some(
            "Microsoft has disabled password sign-in for IMAP and SMTP; sign in with your Microsoft account.",
        ),
    },
    Provider {
        name: "Fastmail",
        domains: &[
            "fastmail.com",
            "fastmail.fm",
            "fastmail.net",
            "fastmail.org",
            "messagingengine.com",
        ],
        imap: ("imap.fastmail.com", 993, Security::Tls),
        smtp: ("smtp.fastmail.com", 465, Security::Tls),
        auth: PASSWORD,
        note: Some(
            "Fastmail requires an app password (Settings > Privacy & Security > Integrations).",
        ),
    },
    Provider {
        name: "iCloud",
        domains: &["icloud.com", "me.com", "mac.com"],
        imap: ("imap.mail.me.com", 993, Security::Tls),
        smtp: ("smtp.mail.me.com", 587, Security::StartTls),
        auth: PASSWORD,
        note: Some(
            "iCloud requires an app-specific password (appleid.apple.com). Use your full address as the user name.",
        ),
    },
    Provider {
        name: "Yahoo",
        domains: &[
            "yahoo.com",
            "yahoo.co.uk",
            "yahoo.de",
            "yahoo.fr",
            "yahoo.it",
            "yahoo.es",
            "yahoo.pl",
            "ymail.com",
            "rocketmail.com",
        ],
        imap: ("imap.mail.yahoo.com", 993, Security::Tls),
        smtp: ("smtp.mail.yahoo.com", 465, Security::Tls),
        auth: PASSWORD,
        note: Some("Yahoo requires an app password (Account Security > Generate app password)."),
    },
    Provider {
        name: "Onet",
        domains: &[
            "onet.pl",
            "onet.eu",
            "op.pl",
            "poczta.onet.pl",
            "vp.pl",
            "autograf.pl",
            "buziaczek.pl",
            "spoko.pl",
        ],
        imap: ("imap.poczta.onet.pl", 993, Security::Tls),
        smtp: ("smtp.poczta.onet.pl", 465, Security::Tls),
        auth: PASSWORD,
        note: Some(
            "Enable IMAP access in the Onet settings (\"Aplikacje pocztowe\"); an app password may be required.",
        ),
    },
    Provider {
        name: "WP",
        domains: &["wp.pl"],
        imap: ("imap.wp.pl", 993, Security::Tls),
        smtp: ("smtp.wp.pl", 465, Security::Tls),
        auth: PASSWORD,
        note: Some("Enable IMAP access in the WP mail settings first."),
    },
    Provider {
        name: "Interia",
        domains: &["interia.pl", "interia.eu", "poczta.fm", "interia.com"],
        imap: ("poczta.interia.pl", 993, Security::Tls),
        smtp: ("poczta.interia.pl", 465, Security::Tls),
        auth: PASSWORD,
        note: Some("Enable IMAP access in the Interia mail settings first."),
    },
    Provider {
        name: "o2",
        domains: &["o2.pl", "tlen.pl", "go2.pl", "prokonto.pl"],
        imap: ("poczta.o2.pl", 993, Security::Tls),
        smtp: ("poczta.o2.pl", 465, Security::Tls),
        auth: PASSWORD,
        note: Some("Enable IMAP access in the o2 mail settings first."),
    },
];

fn build(p: &Provider, email: &str) -> DiscoveredConfig {
    let server = |(host, port, security): (&str, u16, Security)| ServerCfg {
        host: host.to_string(),
        port,
        security,
    };
    DiscoveredConfig {
        provider: Some(p.name.to_string()),
        imap: server(p.imap),
        smtp: server(p.smtp),
        username: email.trim().to_string(),
        auth: p.auth.to_vec(),
        source: DiscoverySource::Builtin,
        note: p.note.map(str::to_string),
    }
}

/// Settings for `email` when its domain belongs to a known provider (case-insensitive).
pub fn lookup(email: &str) -> Option<DiscoveredConfig> {
    let domain = domain_of(email)?;
    PROVIDERS
        .iter()
        .find(|p| p.domains.contains(&domain.as_str()))
        .map(|p| build(p, email))
}

/// Settings for a cyberFolks hosting account on `server` (e.g. `s123.cyber-folks.pl`).
///
/// cyberFolks runs mail for customers' own domains, so it cannot be matched by domain;
/// the caller picks it explicitly.
pub fn cyberfolks(email: &str, server: &str) -> DiscoveredConfig {
    let cfg = |port| ServerCfg {
        host: server.trim().to_string(),
        port,
        security: Security::Tls,
    };
    DiscoveredConfig {
        provider: Some("cyberFolks".to_string()),
        imap: cfg(993),
        smtp: cfg(465),
        username: email.trim().to_string(),
        auth: vec![AuthKind::Password],
        source: DiscoverySource::Builtin,
        note: None,
    }
}

/// Names of the built-in providers (including cyberFolks), for pickers in the UI.
pub fn providers() -> impl Iterator<Item = &'static str> {
    PROVIDERS
        .iter()
        .map(|p| p.name)
        .chain(std::iter::once("cyberFolks"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(email: &str) -> (String, u16, Security, String, u16, Security) {
        let c = lookup(email).unwrap_or_else(|| panic!("no builtin for {email}"));
        (
            c.imap.host,
            c.imap.port,
            c.imap.security,
            c.smtp.host,
            c.smtp.port,
            c.smtp.security,
        )
    }

    #[test]
    fn gmail() {
        let c = lookup("me@gmail.com").expect("gmail");
        assert_eq!(c.provider.as_deref(), Some("Gmail"));
        assert_eq!(
            c.auth,
            vec![AuthKind::OAuth2(OAuthProvider::Google), AuthKind::Password]
        );
        assert_eq!(c.username, "me@gmail.com");
        assert_eq!(c.source, DiscoverySource::Builtin);
        assert!(c.note.expect("note").contains("2-Step"));
        assert_eq!(host("x@googlemail.com").0, "imap.gmail.com");
    }

    #[test]
    fn outlook_is_oauth_only() {
        for d in [
            "outlook.com",
            "hotmail.com",
            "live.com",
            "msn.com",
            "outlook.pl",
            "hotmail.co.uk",
        ] {
            let c = lookup(&format!("a@{d}")).expect(d);
            assert_eq!(c.auth, vec![AuthKind::OAuth2(OAuthProvider::Microsoft)]);
            assert_eq!(c.imap.host, "outlook.office365.com");
            assert_eq!(c.smtp.host, "smtp.office365.com");
            assert_eq!((c.smtp.port, c.smtp.security), (587, Security::StartTls));
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn other_providers_resolve() {
        let cases = [
            (
                "a@fastmail.com",
                "imap.fastmail.com",
                "smtp.fastmail.com",
                465,
                Security::Tls,
            ),
            (
                "a@fastmail.fm",
                "imap.fastmail.com",
                "smtp.fastmail.com",
                465,
                Security::Tls,
            ),
            (
                "a@icloud.com",
                "imap.mail.me.com",
                "smtp.mail.me.com",
                587,
                Security::StartTls,
            ),
            (
                "a@me.com",
                "imap.mail.me.com",
                "smtp.mail.me.com",
                587,
                Security::StartTls,
            ),
            (
                "a@mac.com",
                "imap.mail.me.com",
                "smtp.mail.me.com",
                587,
                Security::StartTls,
            ),
            (
                "a@yahoo.com",
                "imap.mail.yahoo.com",
                "smtp.mail.yahoo.com",
                465,
                Security::Tls,
            ),
            (
                "a@yahoo.co.uk",
                "imap.mail.yahoo.com",
                "smtp.mail.yahoo.com",
                465,
                Security::Tls,
            ),
            (
                "a@ymail.com",
                "imap.mail.yahoo.com",
                "smtp.mail.yahoo.com",
                465,
                Security::Tls,
            ),
            (
                "a@onet.pl",
                "imap.poczta.onet.pl",
                "smtp.poczta.onet.pl",
                465,
                Security::Tls,
            ),
            (
                "a@op.pl",
                "imap.poczta.onet.pl",
                "smtp.poczta.onet.pl",
                465,
                Security::Tls,
            ),
            (
                "a@spoko.pl",
                "imap.poczta.onet.pl",
                "smtp.poczta.onet.pl",
                465,
                Security::Tls,
            ),
            ("a@wp.pl", "imap.wp.pl", "smtp.wp.pl", 465, Security::Tls),
            (
                "a@interia.pl",
                "poczta.interia.pl",
                "poczta.interia.pl",
                465,
                Security::Tls,
            ),
            (
                "a@poczta.fm",
                "poczta.interia.pl",
                "poczta.interia.pl",
                465,
                Security::Tls,
            ),
            (
                "a@o2.pl",
                "poczta.o2.pl",
                "poczta.o2.pl",
                465,
                Security::Tls,
            ),
            (
                "a@tlen.pl",
                "poczta.o2.pl",
                "poczta.o2.pl",
                465,
                Security::Tls,
            ),
        ];
        for (email, imap, smtp, smtp_port, smtp_sec) in cases {
            let (ih, ip, isec, sh, sp, ssec) = host(email);
            assert_eq!(
                (ih.as_str(), ip, isec),
                (imap, 993, Security::Tls),
                "{email}"
            );
            assert_eq!(
                (sh.as_str(), sp, ssec),
                (smtp, smtp_port, smtp_sec),
                "{email}"
            );
            let c = lookup(email).expect("cfg");
            assert_eq!(c.auth, vec![AuthKind::Password], "{email}");
            assert!(c.note.is_some(), "{email}");
        }
    }

    #[test]
    fn every_domain_resolves_to_its_provider() {
        for p in PROVIDERS {
            for d in p.domains {
                let c = lookup(&format!("user@{d}")).expect(d);
                assert_eq!(c.provider.as_deref(), Some(p.name));
            }
        }
    }

    #[test]
    fn case_insensitive_and_trimmed() {
        let c = lookup("  Jane.Doe@GMail.COM ").expect("gmail");
        assert_eq!(c.provider.as_deref(), Some("Gmail"));
        assert_eq!(c.username, "Jane.Doe@GMail.COM");
    }

    #[test]
    fn unknown_or_invalid() {
        assert!(lookup("a@example.org").is_none());
        assert!(lookup("not-an-address").is_none());
        assert!(lookup("a@sub.gmail.com").is_none());
    }

    #[test]
    fn cyberfolks_builds_config() {
        let c = cyberfolks("jan@foxfactory.pl", "s123.cyber-folks.pl");
        assert_eq!(c.provider.as_deref(), Some("cyberFolks"));
        assert_eq!(
            c.imap,
            ServerCfg {
                host: "s123.cyber-folks.pl".into(),
                port: 993,
                security: Security::Tls
            }
        );
        assert_eq!(
            c.smtp,
            ServerCfg {
                host: "s123.cyber-folks.pl".into(),
                port: 465,
                security: Security::Tls
            }
        );
        assert_eq!(c.username, "jan@foxfactory.pl");
        assert_eq!(c.auth, vec![AuthKind::Password]);
        assert_eq!(c.source, DiscoverySource::Builtin);
        assert!(!c.needs_verification());
    }

    #[test]
    fn provider_names() {
        let names: Vec<_> = providers().collect();
        assert!(names.contains(&"Gmail"));
        assert!(names.contains(&"cyberFolks"));
        assert_eq!(names.len(), PROVIDERS.len() + 1);
    }
}
