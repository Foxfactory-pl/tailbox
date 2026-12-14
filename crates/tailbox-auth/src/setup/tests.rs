//! Tests of the account-setup flow with fakes for every port.

use super::*;
use crate::oauth::flow::tests::{Answer, ScriptedBrowser, token_json};
use crate::testing::{FakeHttp, FakeServerProbe};
use tailbox_core::testing::{FakeBrowserLauncher, FakeClock, FakeSecretStore};
use tailbox_core::{SecretKey, SecretKind, Security, Timestamp};

const GOOGLE_TOKEN: &str = "https://oauth2.googleapis.com/token";

struct Fx {
    http: FakeHttp,
    secrets: FakeSecretStore,
    probe: FakeServerProbe,
    setup: AccountSetup,
}

fn fx_with(browser: Arc<dyn BrowserLauncher>, oauth: OAuthOverrides) -> Fx {
    let http = FakeHttp::new();
    let secrets = FakeSecretStore::new();
    let probe = FakeServerProbe::new();
    let setup = AccountSetup::new(SetupDeps {
        http: Arc::new(http.clone()),
        secrets: Arc::new(secrets.clone()),
        browser,
        clock: Arc::new(FakeClock::at(Timestamp::from_secs(100))),
        probe: Arc::new(probe.clone()),
        oauth,
    });
    Fx {
        http,
        secrets,
        probe,
        setup,
    }
}

fn fx() -> Fx {
    fx_with(
        Arc::new(FakeBrowserLauncher::new()),
        OAuthOverrides::default(),
    )
}

fn google_overrides() -> OAuthOverrides {
    OAuthOverrides {
        google_client_id: Some("cid.apps.googleusercontent.com".into()),
        google_client_secret: Some("GOCSPX-test".into()),
        microsoft_client_id: None,
    }
}

fn key(id: &str, kind: SecretKind) -> SecretKey {
    SecretKey {
        account: AccountId::new(id),
        kind,
    }
}

fn tls(host: &str, port: u16) -> ServerCfg {
    ServerCfg {
        host: host.into(),
        port,
        security: Security::Tls,
    }
}

#[tokio::test]
async fn builtin_provider_then_password() {
    let f = fx();
    let drafts = f.setup.discover(" Jan@Interia.pl ").await.unwrap();
    assert_eq!(drafts.len(), 1);
    let d = &drafts[0];
    assert_eq!(d.id, AccountId::new("jan@interia.pl"));
    assert_eq!(d.email, "Jan@Interia.pl");
    assert_eq!(d.source, DiscoverySource::Builtin);
    assert_eq!(d.provider.as_deref(), Some("Interia"));
    assert!(f.http.requests().is_empty());

    let v = f
        .setup
        .verify_password(&drafts, Secret::new("pw"))
        .await
        .unwrap();
    assert_eq!(v.account.auth, AuthKind::Password);
    assert_eq!(v.account.imap, d.imap);
    assert_eq!(v.username, d.username);
    assert_eq!(f.probe.calls().len(), 2);
    assert!(f.probe.calls()[0].starts_with("imap poczta.interia.pl:993 "));
    assert!(f.probe.calls()[1].starts_with("smtp poczta.interia.pl:465 "));
    assert_eq!(
        f.secrets
            .peek(&key("jan@interia.pl", SecretKind::Password))
            .unwrap()
            .expose(),
        "pw"
    );
    // The returned provider works without touching the probe again.
    let Credentials::Password { password, .. } = v.auth.credentials().await.unwrap() else {
        panic!("password credentials expected");
    };
    assert_eq!(password.expose(), "pw");
    assert!(!format!("{v:?}").contains("\"pw\""));
}

#[tokio::test]
async fn wrong_password_stores_nothing_and_stops() {
    let f = fx();
    let drafts = f.setup.discover("a@unknown-isp.pl").await.unwrap();
    assert!(drafts.len() > 1);
    assert!(drafts.iter().all(|d| d.source == DiscoverySource::Guess));
    f.probe.fail_host(
        "imap.unknown-isp.pl",
        PortError::Auth("bad password".into()),
    );
    let err = f
        .setup
        .verify_password(&drafts, Secret::new("pw"))
        .await
        .unwrap_err();
    assert_eq!(err, PortError::Auth("bad password".into()));
    assert!(f.secrets.is_empty());
}

#[tokio::test]
async fn unreachable_guesses_are_skipped() {
    let f = fx();
    let drafts = f.setup.discover("a@unknown-isp.pl").await.unwrap();
    f.probe.fail_host(
        "imap.unknown-isp.pl",
        PortError::Offline("no such host".into()),
    );
    let v = f
        .setup
        .verify_password(&drafts, Secret::new("pw"))
        .await
        .unwrap();
    assert_eq!(v.account.imap.host, "mail.unknown-isp.pl");
    assert_eq!(f.secrets.len(), 1);

    f.probe
        .fail_host("mail.unknown-isp.pl", PortError::Offline("x".into()));
    f.probe
        .fail_host("unknown-isp.pl", PortError::Transient("timeout".into()));
    let err = f
        .setup
        .verify_password(&drafts, Secret::new("pw"))
        .await
        .unwrap_err();
    assert_eq!(err, PortError::Transient("timeout".into()));
    let err = f
        .setup
        .verify_password(&[], Secret::new("pw"))
        .await
        .unwrap_err();
    assert!(matches!(err, PortError::Permanent(_)));
}

#[tokio::test]
async fn manual_entry_and_smtp_failure() {
    let f = fx();
    let draft = AccountDraft::manual(
        "me@firma.pl",
        tls("s1.cyber-folks.pl", 993),
        tls("s1.cyber-folks.pl", 465),
    );
    assert_eq!(draft.source, DiscoverySource::Manual);
    assert_eq!(draft.username, "me@firma.pl");
    f.probe
        .probe()
        .fail_next(PortError::Offline("unused".into()));
    f.probe.probe().clear_failures();
    // IMAP passes, SMTP rejects: nothing stored.
    f.probe.probe().fail_next(PortError::Offline("x".into()));
    let err = f
        .setup
        .verify_password(std::slice::from_ref(&draft), Secret::new("pw"))
        .await
        .unwrap_err();
    assert!(matches!(err, PortError::Offline(_)));
    assert!(f.secrets.is_empty());
    let v = f
        .setup
        .verify_password(&[draft], Secret::new("pw"))
        .await
        .unwrap();
    assert_eq!(v.account.smtp.port, 465);
}

#[tokio::test]
async fn keyring_failure_after_probe_is_reported() {
    let f = fx();
    let drafts = f.setup.discover("a@wp.pl").await.unwrap();
    f.secrets.fail_next(PortError::Storage("locked".into()));
    let err = f
        .setup
        .verify_password(&drafts, Secret::new("pw"))
        .await
        .unwrap_err();
    assert_eq!(err, PortError::Storage("locked".into()));
}

#[tokio::test]
async fn gmail_oauth_sign_in_end_to_end() {
    let browser = Arc::new(ScriptedBrowser::new(Answer::Code));
    let f = fx_with(browser.clone(), google_overrides());
    f.http.on_post(
        GOOGLE_TOKEN,
        200,
        token_json("at-1", Some("rt-1"), Some(3600)),
    );
    let drafts = f.setup.discover("me@gmail.com").await.unwrap();
    let d = &drafts[0];
    assert_eq!(d.auth_options[0], AuthKind::OAuth2(OAuthProvider::Google));
    assert!(!f.setup.oauth_client(OAuthProvider::Google).is_placeholder());

    let v = f
        .setup
        .sign_in_oauth(d, OAuthProvider::Google)
        .await
        .unwrap();
    assert_eq!(v.account.auth, AuthKind::OAuth2(OAuthProvider::Google));
    assert_eq!(browser.param("login_hint").as_deref(), Some("me@gmail.com"));
    assert_eq!(
        browser.param("client_id").as_deref(),
        Some("cid.apps.googleusercontent.com")
    );
    assert_eq!(
        f.http.requests_to(GOOGLE_TOKEN)[0]
            .form_value("client_secret")
            .as_deref(),
        Some("GOCSPX-test")
    );
    assert_eq!(
        f.probe.calls(),
        [
            "imap imap.gmail.com:993 me@gmail.com oauth2",
            "smtp smtp.gmail.com:465 me@gmail.com oauth2"
        ]
    );
    assert_eq!(
        f.secrets
            .peek(&key("me@gmail.com", SecretKind::RefreshToken))
            .unwrap()
            .expose(),
        "rt-1"
    );
    // Seeded provider: no extra refresh right after sign-in.
    let Credentials::OAuth2 { access_token, .. } = v.auth.credentials().await.unwrap() else {
        panic!("OAuth2 credentials expected");
    };
    assert_eq!(access_token.expose(), "at-1");
    assert_eq!(f.http.requests().len(), 1);
}

#[tokio::test]
async fn oauth_is_refused_for_foreign_hosts() {
    let browser = Arc::new(ScriptedBrowser::new(Answer::Code));
    let f = fx_with(browser.clone(), google_overrides());
    let drafts = f.setup.discover("me@gmail.com").await.unwrap();
    let mut evil = drafts[0].clone();
    evil.smtp.host = "smtp.evil.example".into();
    let err = f
        .setup
        .sign_in_oauth(&evil, OAuthProvider::Google)
        .await
        .unwrap_err();
    assert!(matches!(err, PortError::Permanent(_)));
    // Nothing was opened, probed or stored.
    assert!(f.probe.calls().is_empty());
    assert!(f.secrets.is_empty());
    assert!(f.http.requests().is_empty());
}

#[tokio::test]
async fn oauth_probe_failure_stores_nothing() {
    let browser = Arc::new(ScriptedBrowser::new(Answer::Code));
    let f = fx_with(browser, google_overrides());
    f.http.on_post(
        GOOGLE_TOKEN,
        200,
        token_json("at-1", Some("rt-1"), Some(3600)),
    );
    let drafts = f.setup.discover("me@gmail.com").await.unwrap();
    f.probe.fail_host(
        "imap.gmail.com",
        PortError::Auth("AUTHENTICATE failed".into()),
    );
    let err = f
        .setup
        .sign_in_oauth(&drafts[0], OAuthProvider::Google)
        .await
        .unwrap_err();
    assert!(matches!(err, PortError::Auth(_)));
    assert!(f.secrets.is_empty());
}

#[tokio::test]
async fn oauth_without_client_id_fails_fast() {
    let f = fx();
    let drafts = f.setup.discover("me@outlook.com").await.unwrap();
    assert_eq!(
        drafts[0].auth_options,
        [AuthKind::OAuth2(OAuthProvider::Microsoft)]
    );
    if f.setup
        .oauth_client(OAuthProvider::Microsoft)
        .is_placeholder()
    {
        let err = f
            .setup
            .sign_in_oauth(&drafts[0], OAuthProvider::Microsoft)
            .await
            .unwrap_err();
        assert!(matches!(err, PortError::Permanent(ref m) if m.contains("PROVIDERS.md")));
    }
}

#[tokio::test]
async fn providers_for_saved_accounts_and_forget() {
    let f = fx_with(Arc::new(FakeBrowserLauncher::new()), google_overrides());
    let pw = AccountDraft::manual("a@x.pl", tls("imap.x.pl", 993), tls("smtp.x.pl", 465))
        .to_account(AuthKind::Password);
    f.secrets
        .insert(key("a@x.pl", SecretKind::Password), Secret::new("pw"));
    let Credentials::Password { user, .. } = f
        .setup
        .auth_provider(&pw, Some("a"))
        .credentials()
        .await
        .unwrap()
    else {
        panic!("password expected");
    };
    assert_eq!(user, "a");
    let Credentials::Password { user, .. } = f
        .setup
        .auth_provider(&pw, None)
        .credentials()
        .await
        .unwrap()
    else {
        panic!("password expected");
    };
    assert_eq!(user, "a@x.pl");

    let mut g = pw.clone();
    g.id = AccountId::new("g");
    g.email = "me@gmail.com".into();
    g.auth = AuthKind::OAuth2(OAuthProvider::Google);
    f.secrets
        .insert(key("g", SecretKind::RefreshToken), Secret::new("rt"));
    f.http
        .on_post(GOOGLE_TOKEN, 200, token_json("at-9", None, Some(3600)));
    let Credentials::OAuth2 { user, access_token } =
        f.setup.auth_provider(&g, None).credentials().await.unwrap()
    else {
        panic!("OAuth2 expected");
    };
    assert_eq!(
        (user.as_str(), access_token.expose()),
        ("me@gmail.com", "at-9")
    );

    f.setup.forget(&AccountId::new("a@x.pl")).await.unwrap();
    f.setup.forget(&AccountId::new("g")).await.unwrap();
    assert!(f.secrets.is_empty());
    f.secrets.fail_next(PortError::Storage("locked".into()));
    assert!(f.setup.forget(&AccountId::new("g")).await.is_err());
    assert!(format!("{:?}", f.setup).contains("AccountSetup"));
}

#[tokio::test]
async fn invalid_address() {
    let f = fx();
    assert!(matches!(
        f.setup.discover("not-an-address").await,
        Err(PortError::Permanent(_))
    ));
}

#[test]
fn fake_probe_injection() {
    let p = FakeServerProbe::new();
    p.probe().fail_always(PortError::Offline("x".into()));
    let creds = Credentials::Password {
        user: "u".into(),
        password: Secret::new("secret-pw"),
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    assert!(rt.block_on(p.check_smtp(&tls("h", 465), &creds)).is_err());
    p.probe().clear_failures();
    rt.block_on(p.check_smtp(&tls("h", 465), &creds)).unwrap();
    assert_eq!(p.calls(), ["smtp h:465 u password"]);
    assert!(!format!("{p:?}").contains("secret-pw"));
}
