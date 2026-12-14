//! Thunderbird autoconfig (`clientConfig` v1.1) parsing and the lookup URLs.
//!
//! Only TLS transports are kept: servers with `socketType` `plain` (and POP3 servers)
//! are ignored, because plaintext is not representable in Tailbox.

use super::{DiscoveredConfig, DiscoverySource, domain_of};
use roxmltree::{Document, Node};
use tailbox_core::{AuthKind, OAuthProvider, PortError, PortResult, Security, ServerCfg};

/// The autoconfig URLs to try for `email` (whose domain is `domain`), in order: the
/// domain's `autoconfig.` host, its `.well-known` path, then Mozilla's ISPDB. HTTPS only.
/// Empty when `domain` holds characters that cannot be part of a host name.
pub fn urls(email: &str, domain: &str) -> Vec<String> {
    let valid = !domain.is_empty()
        && domain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    if !valid {
        return Vec::new();
    }
    let address: String = url::form_urlencoded::byte_serialize(email.trim().as_bytes()).collect();
    vec![
        format!("https://autoconfig.{domain}/mail/config-v1.1.xml?emailaddress={address}"),
        format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"),
        format!("https://autoconfig.thunderbird.net/v1.1/{domain}"),
    ]
}

/// A usable IMAP or SMTP entry from the document.
struct Server {
    cfg: ServerCfg,
    username: Option<String>,
    password: bool,
    oauth: bool,
}

fn child_text<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.children()
        .find(|n| n.has_tag_name(name))
        .and_then(|n| n.text())
        .map(str::trim)
        .filter(|t| !t.is_empty())
}

fn substitute(template: &str, email: &str, domain: &str) -> String {
    let local = email.rsplit_once('@').map_or(email, |(l, _)| l);
    template
        .replace("%EMAILADDRESS%", email)
        .replace("%EMAILLOCALPART%", local)
        .replace("%EMAILDOMAIN%", domain)
}

fn parse_server(node: Node<'_, '_>, email: &str, domain: &str) -> Option<Server> {
    let host = substitute(child_text(node, "hostname")?, email, domain);
    let port: u16 = child_text(node, "port")?.parse().ok()?;
    let security = match child_text(node, "socketType")?
        .to_ascii_uppercase()
        .as_str()
    {
        "SSL" => Security::Tls,
        "STARTTLS" => Security::StartTls,
        _ => return None,
    };
    let (mut password, mut oauth) = (false, false);
    for auth in node.children().filter(|n| n.has_tag_name("authentication")) {
        match auth
            .text()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "password-cleartext" | "password-encrypted" | "plain" | "secure" => password = true,
            "oauth2" => oauth = true,
            _ => {}
        }
    }
    Some(Server {
        cfg: ServerCfg {
            host,
            port,
            security,
        },
        username: child_text(node, "username").map(|u| substitute(u, email, domain)),
        password,
        oauth,
    })
}

/// `OAuth2` is only offered for hosts whose provider Tailbox has client credentials for.
fn oauth_provider(imap_host: &str) -> Option<OAuthProvider> {
    let host = imap_host.to_ascii_lowercase();
    let under = |suffix: &str| host.ends_with(&format!(".{suffix}"));
    if under("gmail.com") || under("googlemail.com") {
        Some(OAuthProvider::Google)
    } else if host == "outlook.office365.com" || under("outlook.com") {
        Some(OAuthProvider::Microsoft)
    } else {
        None
    }
}

/// The provider an SMTP host belongs to (Microsoft's submission host is not under
/// `outlook.com`, unlike its IMAP host).
fn oauth_smtp_provider(smtp_host: &str) -> Option<OAuthProvider> {
    let host = smtp_host.to_ascii_lowercase();
    if host == "smtp.office365.com" {
        Some(OAuthProvider::Microsoft)
    } else {
        oauth_provider(&host)
    }
}

/// True when both servers belong to `provider`. An `OAuth2` access token is a bearer
/// credential, so it must never be sent to a host outside the provider.
#[must_use]
pub fn oauth_hosts_match(provider: OAuthProvider, imap_host: &str, smtp_host: &str) -> bool {
    oauth_provider(imap_host) == Some(provider) && oauth_smtp_provider(smtp_host) == Some(provider)
}

fn auth_kinds(server: &Server, oauth: Option<OAuthProvider>) -> Vec<AuthKind> {
    let mut kinds = Vec::new();
    if let Some(p) = oauth.filter(|_| server.oauth) {
        kinds.push(AuthKind::OAuth2(p));
    }
    if server.password {
        kinds.push(AuthKind::Password);
    }
    kinds
}

fn rank(s: Security) -> u8 {
    match s {
        Security::Tls => 0,
        Security::StartTls => 1,
    }
}

/// Parse an autoconfig document fetched from `source_url` for `email`.
///
/// Returns one config per usable IMAP/SMTP pair (TLS pairs first, otherwise document
/// order), possibly none. Malformed XML or a root other than `clientConfig` is
/// [`PortError::Permanent`].
pub fn parse(xml: &str, email: &str, source_url: &str) -> PortResult<Vec<DiscoveredConfig>> {
    let email = email.trim();
    let domain = domain_of(email)
        .ok_or_else(|| PortError::Permanent(format!("not an e-mail address: {email}")))?;
    let doc = Document::parse(xml)
        .map_err(|e| PortError::Permanent(format!("malformed autoconfig XML: {e}")))?;
    let root = doc.root_element();
    if !root.has_tag_name("clientConfig") {
        return Err(PortError::Permanent("not an autoconfig document".into()));
    }

    let mut out: Vec<DiscoveredConfig> = Vec::new();
    for provider in root.children().filter(|n| n.has_tag_name("emailProvider")) {
        let name = child_text(provider, "displayName").map(|n| substitute(n, email, &domain));
        let servers = |element: &str, kind: &str| -> Vec<Server> {
            provider
                .children()
                .filter(|n| n.has_tag_name(element) && n.attribute("type") == Some(kind))
                .filter_map(|n| parse_server(n, email, &domain))
                .collect()
        };
        let imaps = servers("incomingServer", "imap");
        let smtps = servers("outgoingServer", "smtp");
        for imap in &imaps {
            for smtp in &smtps {
                // OAuth2 is offered only when both hosts belong to the same provider.
                let oauth = oauth_provider(&imap.cfg.host)
                    .filter(|p| oauth_smtp_provider(&smtp.cfg.host) == Some(*p));
                let auth = auth_kinds(imap, oauth);
                if auth.is_empty() || auth_kinds(smtp, oauth).is_empty() {
                    continue;
                }
                let cfg = DiscoveredConfig {
                    provider: name.clone(),
                    imap: imap.cfg.clone(),
                    smtp: smtp.cfg.clone(),
                    username: imap.username.clone().unwrap_or_else(|| email.to_string()),
                    auth: auth.clone(),
                    source: DiscoverySource::Autoconfig(source_url.to_string()),
                    note: None,
                };
                if !out.contains(&cfg) {
                    out.push(cfg);
                }
            }
        }
    }
    out.sort_by_key(|c| (rank(c.imap.security), rank(c.smtp.security)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://example.test/config.xml";

    fn parse_ok(xml: &str, email: &str) -> Vec<DiscoveredConfig> {
        parse(xml, email, URL).expect("parses")
    }

    #[test]
    fn urls_in_order() {
        assert_eq!(
            urls("jan+x@example.org", "example.org"),
            vec![
                "https://autoconfig.example.org/mail/config-v1.1.xml?emailaddress=jan%2Bx%40example.org",
                "https://example.org/.well-known/autoconfig/mail/config-v1.1.xml",
                "https://autoconfig.thunderbird.net/v1.1/example.org",
            ]
        );
    }

    #[test]
    fn urls_reject_odd_domains() {
        assert_eq!(urls("a@b", ""), Vec::<String>::new());
        assert_eq!(urls("a@b", "evil.com/x?y"), Vec::<String>::new());
    }

    #[test]
    fn typical_isp() {
        let cfgs = parse_ok(
            include_str!("../../tests/fixtures/autoconfig/isp.xml"),
            "anna@example-isp.test",
        );
        insta::assert_debug_snapshot!(cfgs);
        assert!(cfgs.iter().all(|c| c.imap.host != "pop.example-isp.test"));
    }

    #[test]
    fn plain_only_is_empty() {
        let cfgs = parse_ok(
            include_str!("../../tests/fixtures/autoconfig/plain_only.xml"),
            "a@legacy.test",
        );
        assert_eq!(cfgs, vec![]);
    }

    #[test]
    fn placeholders() {
        let cfgs = parse_ok(
            include_str!("../../tests/fixtures/autoconfig/placeholders.xml"),
            "Anna@Hosting.Test",
        );
        insta::assert_debug_snapshot!(cfgs);
    }

    #[test]
    fn oauth_microsoft() {
        let cfgs = parse_ok(
            include_str!("../../tests/fixtures/autoconfig/oauth_microsoft.xml"),
            "a@contoso.test",
        );
        insta::assert_debug_snapshot!(cfgs);
    }

    #[test]
    fn oauth_on_unknown_host_is_ignored() {
        let cfgs = parse_ok(
            include_str!("../../tests/fixtures/autoconfig/oauth_unknown_host.xml"),
            "a@selfhost.test",
        );
        assert_eq!(cfgs, vec![]);
    }

    #[test]
    fn malformed_and_foreign_documents_are_permanent_errors() {
        for xml in [
            include_str!("../../tests/fixtures/autoconfig/malformed.xml"),
            include_str!("../../tests/fixtures/autoconfig/not_autoconfig.xml"),
        ] {
            assert!(matches!(
                parse(xml, "a@b.test", URL),
                Err(PortError::Permanent(_))
            ));
        }
    }

    #[test]
    fn invalid_email_is_permanent_error() {
        assert!(matches!(
            parse("<clientConfig/>", "nope", URL),
            Err(PortError::Permanent(_))
        ));
    }

    #[test]
    fn broken_entries_are_skipped_and_duplicates_removed() {
        let xml = r"<clientConfig><emailProvider id='x'>
          <incomingServer type='imap'><hostname>a.test</hostname><port>abc</port><socketType>SSL</socketType><authentication>password-cleartext</authentication></incomingServer>
          <incomingServer type='imap'><port>993</port><socketType>SSL</socketType><authentication>password-cleartext</authentication></incomingServer>
          <incomingServer type='imap'><hostname>b.test</hostname><port>993</port><socketType>SSL</socketType><authentication>NTLM</authentication></incomingServer>
          <incomingServer type='imap'><hostname>c.test</hostname><port>143</port><socketType>starttls</socketType><authentication>plain</authentication></incomingServer>
          <incomingServer type='imap'><hostname>c.test</hostname><port>143</port><socketType>STARTTLS</socketType><authentication>secure</authentication></incomingServer>
          <outgoingServer type='smtp'><hostname>s.test</hostname><port>587</port><socketType>STARTTLS</socketType><authentication>password-cleartext</authentication></outgoingServer>
          <outgoingServer type='smtp'><hostname>t.test</hostname><port>465</port><socketType>SSL</socketType><authentication>GSSAPI</authentication></outgoingServer>
          <outgoingServer type='pop3'><hostname>u.test</hostname><port>465</port><socketType>SSL</socketType><authentication>password-cleartext</authentication></outgoingServer>
        </emailProvider></clientConfig>";
        let cfgs = parse_ok(xml, "me@x.test");
        assert_eq!(cfgs.len(), 1);
        let c = &cfgs[0];
        assert_eq!(
            (c.imap.host.as_str(), c.imap.port, c.imap.security),
            ("c.test", 143, Security::StartTls)
        );
        assert_eq!((c.smtp.host.as_str(), c.smtp.port), ("s.test", 587));
        assert_eq!(c.username, "me@x.test");
        assert_eq!(c.provider, None);
        assert_eq!(c.auth, vec![AuthKind::Password]);
        assert_eq!(c.source, DiscoverySource::Autoconfig(URL.to_string()));
    }

    #[test]
    fn oauth_needs_both_hosts_of_the_provider() {
        let xml = "<clientConfig><emailProvider id='x'>
          <incomingServer type='imap'><hostname>imap.gmail.com</hostname><port>993</port><socketType>SSL</socketType><authentication>OAuth2</authentication></incomingServer>
          <outgoingServer type='smtp'><hostname>smtp.evil.example</hostname><port>465</port><socketType>SSL</socketType><authentication>OAuth2</authentication></outgoingServer>
          </emailProvider></clientConfig>";
        assert!(parse_ok(xml, "me@gmail.com").is_empty());
        assert!(oauth_hosts_match(
            OAuthProvider::Microsoft,
            "outlook.office365.com",
            "smtp.office365.com"
        ));
        assert!(!oauth_hosts_match(
            OAuthProvider::Google,
            "imap.gmail.com",
            "smtp.office365.com"
        ));
    }

    #[test]
    fn oauth_host_matching() {
        assert_eq!(
            oauth_provider("imap.gmail.com"),
            Some(OAuthProvider::Google)
        );
        assert_eq!(
            oauth_provider("IMAP.GoogleMail.com"),
            Some(OAuthProvider::Google)
        );
        assert_eq!(
            oauth_provider("outlook.office365.com"),
            Some(OAuthProvider::Microsoft)
        );
        assert_eq!(
            oauth_provider("imap-mail.outlook.com"),
            Some(OAuthProvider::Microsoft)
        );
        assert_eq!(oauth_provider("evilgmail.com"), None);
        assert_eq!(oauth_provider("imap.example.org"), None);
    }
}
