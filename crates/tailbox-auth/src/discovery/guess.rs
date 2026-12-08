//! Hostname guesses for domains that publish no autoconfig. Unverified: the setup flow
//! must test a connection before trusting them.

use super::{DiscoveredConfig, DiscoverySource, domain_of};
use tailbox_core::{AuthKind, Security, ServerCfg};

/// Plausible settings for `email`, most likely first; empty when `email` is invalid.
///
/// For each of `imap.`/`smtp.`, `mail.`/`mail.` and the bare domain: IMAP 993 TLS with
/// SMTP 465 TLS, then with SMTP 587 STARTTLS.
pub fn guesses(email: &str) -> Vec<DiscoveredConfig> {
    let Some(domain) = domain_of(email) else {
        return Vec::new();
    };
    let hosts = [
        (format!("imap.{domain}"), format!("smtp.{domain}")),
        (format!("mail.{domain}"), format!("mail.{domain}")),
        (domain.clone(), domain.clone()),
    ];
    let mut out = Vec::new();
    for (imap_host, smtp_host) in hosts {
        for (port, security) in [(465, Security::Tls), (587, Security::StartTls)] {
            out.push(DiscoveredConfig {
                provider: None,
                imap: ServerCfg {
                    host: imap_host.clone(),
                    port: 993,
                    security: Security::Tls,
                },
                smtp: ServerCfg {
                    host: smtp_host.clone(),
                    port,
                    security,
                },
                username: email.trim().to_string(),
                auth: vec![AuthKind::Password],
                source: DiscoverySource::Guess,
                note: None,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_ordered_guesses() {
        let g = guesses("Jan@Example.ORG");
        let view: Vec<_> = g
            .iter()
            .map(|c| {
                (
                    c.imap.host.as_str(),
                    c.smtp.host.as_str(),
                    c.smtp.port,
                    c.smtp.security,
                )
            })
            .collect();
        assert_eq!(
            view,
            vec![
                ("imap.example.org", "smtp.example.org", 465, Security::Tls),
                (
                    "imap.example.org",
                    "smtp.example.org",
                    587,
                    Security::StartTls
                ),
                ("mail.example.org", "mail.example.org", 465, Security::Tls),
                (
                    "mail.example.org",
                    "mail.example.org",
                    587,
                    Security::StartTls
                ),
                ("example.org", "example.org", 465, Security::Tls),
                ("example.org", "example.org", 587, Security::StartTls),
            ]
        );
        for c in &g {
            assert_eq!((c.imap.port, c.imap.security), (993, Security::Tls));
            assert_eq!(c.username, "Jan@Example.ORG");
            assert_eq!(c.auth, vec![AuthKind::Password]);
            assert!(c.needs_verification());
            assert_eq!(c.provider, None);
        }
    }

    #[test]
    fn invalid_address_gives_nothing() {
        assert_eq!(guesses("nope"), vec![]);
    }
}
