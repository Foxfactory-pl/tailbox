#![allow(clippy::unwrap_used)]

use super::*;
use crate::config::MemoryConfigFile;
use std::time::Duration;
use tailbox_auth::testing::{FakeHttp, FakeServerProbe};
use tailbox_core::testing::{
    FakeAuthProvider, FakeBrowserLauncher, FakeClock, FakeRepository, FakeSecretStore, FakeSmtp,
};
use tailbox_core::{Flags, Mailbox, MailboxRole, MessageSummary, Security};
use tailbox_sync::outbox::MemoryOutbox;
use tailbox_sync::testing::{FakeConnector, TestEnv, test_account};

/// Throw-away self-signed CA certificate (no private key is kept), the one the sync crate's
/// SMTP tests use.
const TEST_CA_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBizCCATGgAwIBAgIUW9LoKAVZGr44MVng8D1ErZC6wPUwCgYIKoZIzj0EAwIw
GjEYMBYGA1UEAwwPdGFpbGJveCB0ZXN0IGNhMCAXDTI2MTIwODA3MzUzOFoYDzIx
MjYxMTE0MDczNTM4WjAaMRgwFgYDVQQDDA90YWlsYm94IHRlc3QgY2EwWTATBgcq
hkjOPQIBBggqhkjOPQMBBwNCAARV3v20OcfAE597TNODEenE2vAVDWD3DpEAeQZj
+PmuShp9P9Yyl4zPkNppHjGHhHG2GfgVleJbW7Xd6gUu640+o1MwUTAdBgNVHQ4E
FgQU3WaAXifd0Co7EpfSGswW4n56+gQwHwYDVR0jBBgwFoAU3WaAXifd0Co7EpfS
GswW4n56+gQwDwYDVR0TAQH/BAUwAwEB/zAKBggqhkjOPQQDAgNIADBFAiBVhHPi
yAYWQAucX8QHQlqPVc9swfR1/mD7DYF0q1vm0AIhAMCHmLz2uoYu3qhboYyoa2zs
KnXH+nyPoTDrkaihJs93
-----END CERTIFICATE-----
";

/// Hands every account the same fake IMAP server and SMTP port, and records who was wired.
#[derive(Debug)]
struct FakeWiring {
    connector: FakeConnector,
    smtp: FakeSmtp,
    wired: Mutex<Vec<AccountId>>,
}

impl Wiring for FakeWiring {
    fn wire(&self, account: &Account, _auth: Arc<dyn AuthProvider>) -> AccountWiring {
        lock(&self.wired).push(account.id.clone());
        AccountWiring {
            account: account.clone(),
            imap: Arc::new(self.connector.clone()),
            smtp: Arc::new(self.smtp.clone()),
        }
    }
}

struct Harness {
    env: TestEnv,
    backend: LiveBackend,
    file: MemoryConfigFile,
    secrets: FakeSecretStore,
    probe: FakeServerProbe,
    wiring: Arc<FakeWiring>,
    events: Receiver<BackendEvent>,
}

impl Harness {
    /// Start a backend over the sync crate's fakes with `config` as `config.toml`.
    fn start(config: &AppConfig) -> Self {
        let env = TestEnv::new();
        let file = MemoryConfigFile::with_text(&config.to_toml().unwrap());
        let secrets = FakeSecretStore::new();
        let probe = FakeServerProbe::new();
        let wiring = Arc::new(FakeWiring {
            connector: env.connector.clone(),
            smtp: env.smtp.clone(),
            wired: Mutex::default(),
        });
        let config_store = Arc::new(ConfigStore::load(Arc::new(file.clone())).unwrap());
        let setup = AccountSetup::new(SetupDeps {
            http: Arc::new(FakeHttp::new()),
            secrets: Arc::new(secrets.clone()),
            browser: Arc::new(FakeBrowserLauncher::new()),
            clock: Arc::new(env.clock),
            probe: Arc::new(probe.clone()),
            oauth: config_store.get().core.oauth,
        });
        let backend = LiveBackend::start(LiveDeps {
            repo: Arc::new(env.repo.clone()),
            index: Arc::new(env.index.clone()),
            cache: Arc::new(env.cache.clone()),
            outbox: Arc::new(MemoryOutbox::default()),
            clock: Arc::new(env.clock),
            config: config_store,
            setup,
            wiring: wiring.clone(),
        });
        let events = backend.events();
        Self {
            env,
            backend,
            file,
            secrets,
            probe,
            wiring,
            events,
        }
    }

    fn empty() -> Self {
        Self::start(&AppConfig::default())
    }

    /// The next event (virtual time, so a missing event fails fast).
    async fn next(&self) -> BackendEvent {
        tokio::time::timeout(Duration::from_secs(600), self.events.recv())
            .await
            .expect("an event")
            .unwrap()
    }

    /// Skip events until `pred` matches; returns the match.
    async fn until(&self, pred: impl Fn(&BackendEvent) -> bool) -> BackendEvent {
        loop {
            let ev = self.next().await;
            if pred(&ev) {
                return ev;
            }
        }
    }

    fn setup(&self) -> &LiveSetup {
        &self.backend.setup
    }

    fn wired(&self) -> Vec<AccountId> {
        lock(&self.wiring.wired).clone()
    }

    fn saved(&self) -> AppConfig {
        AppConfig::from_toml(&self.file.text().unwrap()).unwrap()
    }
}

/// Wait (in virtual time) until `cond` holds; blocking-pool work runs meanwhile.
async fn eventually(cond: impl Fn() -> bool) {
    for _ in 0..2000 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("condition never became true");
}

fn raw(subject: &str) -> Vec<u8> {
    format!(
        "From: Ann <ann@example.com>\r\nTo: acc@example.com\r\nSubject: {subject}\r\n\
         Date: Thu, 07 Dec 2026 10:00:00 +0000\r\nMessage-ID: <{subject}@example.com>\r\n\r\nbody\r\n"
    )
    .into_bytes()
}

fn wp_account() -> Account {
    let server = |host: &str, port| ServerCfg {
        host: host.into(),
        port,
        security: Security::Tls,
    };
    Account {
        id: AccountId::new("jan-wp-pl"),
        display_name: "jan@wp.pl".into(),
        email: "jan@wp.pl".into(),
        imap: server("imap.wp.pl", 993),
        smtp: server("smtp.wp.pl", 465),
        auth: AuthKind::Password,
        special_folders: vec![],
    }
}

fn is_folders_with_inbox(ev: &BackendEvent) -> bool {
    matches!(ev, BackendEvent::Folders { folders, .. }
        if folders.iter().any(|f| f.mailbox.path == "INBOX" && f.total == 1))
}

// --- start-up and event mapping -----------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn start_announces_accounts_then_restore_ops_then_syncs_with_folders() {
    let mut config = AppConfig::default();
    config.upsert_account(test_account(), "login");
    let h = Harness::start(&config);
    h.env.imap.add_message("INBOX", &raw("hello"), Flags::EMPTY);

    assert_eq!(
        h.next().await,
        BackendEvent::Action(Action::AccountsLoaded(vec![test_account()]))
    );
    assert!(matches!(
        h.next().await,
        BackendEvent::Action(Action::RestoreOps { .. })
    ));
    assert_eq!(h.wired(), vec![test_account().id]);
    // The actor connects, syncs INBOX, and the folder counters follow from the repository.
    h.until(|e| {
        matches!(e, BackendEvent::Action(Action::HeadersSynced { mailbox, messages, .. })
            if mailbox == "INBOX" && messages.len() == 1)
    })
    .await;
    let BackendEvent::Folders { account, folders } = h.until(is_folders_with_inbox).await else {
        unreachable!()
    };
    assert_eq!(account, test_account().id);
    let inbox = folders.iter().find(|f| f.mailbox.path == "INBOX").unwrap();
    assert_eq!((inbox.unread, inbox.total), (1, 1));
    assert!(
        h.env
            .connector
            .probe()
            .calls()
            .contains(&"CONNECT".to_owned())
    );
    assert!(format!("{:?}", h.backend).contains("LiveBackend"));
    h.backend.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn effects_route_to_sync_settings_or_ui() {
    let h = Harness::empty();
    let ui = h.backend.ui_effects();
    h.backend.send(Effect::Notify("New mail".into()));
    h.backend.send(Effect::ShowError("boom".into()));
    assert_eq!(ui.recv().await.unwrap(), Effect::Notify("New mail".into()));
    assert_eq!(ui.recv().await.unwrap(), Effect::ShowError("boom".into()));

    // Sync effects reach the runtime (an unknown account answers with SyncFailed).
    h.backend.send(Effect::Sync(AccountId::new("ghost")));
    h.until(|e| matches!(e, BackendEvent::Action(Action::SyncFailed { .. })))
        .await;

    // PersistSettings writes the flags to config.toml.
    let flags = FeatureFlags {
        star: true,
        ..FeatureFlags::default()
    };
    h.backend.send(Effect::PersistSettings(flags));
    eventually(|| h.file.text().is_some_and(|t| t.contains("star = true"))).await;
    assert!(h.backend.config().core.features.star);

    // A failed write becomes an error toast.
    h.file.fail_writes();
    h.backend
        .send(Effect::PersistSettings(FeatureFlags::default()));
    let err = tokio::time::timeout(Duration::from_secs(60), ui.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(&err, Effect::ShowError(m) if m.contains("Could not save the settings")),
        "{err:?}"
    );
    h.backend.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn shutdown_is_idempotent_and_later_effects_are_dropped() {
    let h = Harness::empty();
    h.backend.shutdown().await;
    h.backend.shutdown().await;
    h.backend.send(Effect::Sync(AccountId::new("a")));
}

#[test]
fn refresh_table() {
    let acc = AccountId::new("a");
    assert_eq!(
        refresh_after(&Action::HeadersSynced {
            account: acc.clone(),
            mailbox: "INBOX".into(),
            messages: vec![],
            removed: vec![],
            end_reached: true,
            new_mail: false,
        }),
        Refresh::One(acc)
    );
    assert_eq!(
        refresh_after(&Action::OpSucceeded(tailbox_core::OpId(1))),
        Refresh::All
    );
    assert_eq!(
        refresh_after(&Action::SendFinished(tailbox_core::state::SendId(1))),
        Refresh::All
    );
    assert_eq!(refresh_after(&Action::Refresh), Refresh::None);
}

#[test]
fn folder_infos_count_unread_and_total_per_account() {
    let repo = FakeRepository::new();
    let a = AccountId::new("a");
    let b = AccountId::new("b");
    repo.upsert_mailboxes(&[
        Mailbox::new(a.clone(), "INBOX", MailboxRole::Inbox),
        Mailbox::new(a.clone(), "Trash", MailboxRole::Trash),
        Mailbox::new(b.clone(), "INBOX", MailboxRole::Inbox),
    ])
    .unwrap();
    let msg = |acc: &AccountId, uid, flags| MessageSummary {
        flags,
        ..crate::testutil::summary(acc.as_str(), uid, 1_800_000_000, "s")
    };
    repo.upsert_messages(&[
        msg(&a, 1, Flags::EMPTY),
        msg(&a, 2, Flags::SEEN),
        msg(&b, 1, Flags::EMPTY),
    ])
    .unwrap();
    let infos = folder_infos(&repo, &a).unwrap();
    assert_eq!(infos.len(), 2);
    let inbox = infos.iter().find(|f| f.mailbox.path == "INBOX").unwrap();
    assert_eq!((inbox.unread, inbox.total), (1, 2));
    let trash = infos.iter().find(|f| f.mailbox.path == "Trash").unwrap();
    assert_eq!((trash.unread, trash.total), (0, 0));
}

#[test]
fn sync_settings_follow_the_config() {
    let mut c = AppConfig::default();
    assert!(sync_settings(&c).idle);
    c.core.features.notifications = false;
    c.core.index.index_trash = true;
    let s = sync_settings(&c);
    assert!(!s.idle && s.index_trash && !s.index_spam);
}

// --- account setup ------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn password_setup_verifies_stores_persists_and_starts_the_account() {
    let h = Harness::empty();
    h.until(|e| matches!(e, BackendEvent::Action(Action::RestoreOps { .. })))
        .await;
    let setup = h.backend.setup();
    let d = setup.discover("jan@wp.pl").await.unwrap();
    assert_eq!(d.source, DiscoverySource::BuiltIn);
    assert_eq!(d.imap.host, "imap.wp.pl");
    assert_eq!(d.auth, AuthKind::Password);
    assert_eq!(d.display_name, "jan@wp.pl");

    let account = wp_account();
    setup.test_password(&account, "pw").await.unwrap();
    assert_eq!(h.secrets.len(), 1);
    assert!(!h.probe.calls().is_empty());
    setup
        .finish(account.clone(), Some("pw".into()))
        .await
        .unwrap();

    assert_eq!(h.saved().core.accounts, vec![account.clone()]);
    assert!(h.saved().usernames.is_empty(), "login is the address");
    assert_eq!(h.wired(), vec![account.id.clone()]);
    assert_eq!(
        h.until(|e| matches!(e, BackendEvent::Action(Action::AccountsLoaded(_))))
            .await,
        BackendEvent::Action(Action::AccountsLoaded(vec![account.clone()]))
    );

    // The same account cannot be added twice, and its secret is not touched again.
    for r in [
        setup.test_password(&account, "other").await,
        setup.finish(account.clone(), None).await,
        setup.sign_in_oauth(&account, OAuthProvider::Google).await,
    ] {
        assert_eq!(r, Err(SetupError(ALREADY_ADDED.into())));
    }
    h.backend.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn finish_verifies_when_not_tested_and_keeps_a_different_login() {
    let h = Harness::empty();
    let account = Account {
        id: AccountId::new("j"),
        email: "j@x.org".into(),
        ..wp_account()
    };
    assert_eq!(
        h.setup().finish(account.clone(), None).await,
        Err(SetupError("Sign in first.".into()))
    );
    let mut draft = AccountDraft::manual("j@x.org", account.imap.clone(), account.smtp.clone());
    draft.username = "jlogin".into();
    lock(&h.setup().drafts).push(draft);
    h.setup()
        .finish(account.clone(), Some("pw".into()))
        .await
        .unwrap();
    assert_eq!(h.saved().username(&account.id), Some("jlogin"));
    assert!(h.probe.calls().iter().any(|c| c.contains("jlogin")));
    h.backend.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn rejected_password_stores_nothing() {
    let h = Harness::empty();
    h.probe
        .fail_host("imap.wp.pl", PortError::Auth("bad password".into()));
    let err = h
        .setup()
        .test_password(&wp_account(), "nope")
        .await
        .unwrap_err();
    assert!(
        err.0.contains("rejected") && err.0.contains("bad password"),
        "{err}"
    );
    assert!(h.secrets.is_empty());
    h.backend.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn failed_save_forgets_the_secret() {
    let h = Harness::empty();
    h.setup().test_password(&wp_account(), "pw").await.unwrap();
    assert_eq!(h.secrets.len(), 1);
    h.file.fail_writes();
    let err = h
        .setup()
        .finish(wp_account(), Some("pw".into()))
        .await
        .unwrap_err();
    assert!(err.0.contains("Could not save the account"), "{err}");
    assert!(h.secrets.is_empty());
    assert!(h.wired().is_empty());
    h.backend.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn discovery_maps_sources_and_skips_unusable_oauth() {
    let h = Harness::empty();
    let setup = h.backend.setup();
    let gmail = setup.discover("me@gmail.com").await.unwrap();
    let placeholder = h
        .backend
        .setup
        .shared
        .setup
        .oauth_client(OAuthProvider::Google)
        .is_placeholder();
    let expected = if placeholder {
        AuthKind::Password
    } else {
        AuthKind::OAuth2(OAuthProvider::Google)
    };
    assert_eq!(gmail.auth, expected);
    // Unknown domain: no autoconfig (the fake HTTP answers nothing), so hostname guesses.
    let guess = setup.discover("me@nowhere.test").await.unwrap();
    assert_eq!(guess.source, DiscoverySource::Manual);
    let err = setup.discover("not-an-address").await.unwrap_err();
    assert!(err.0.starts_with("Setup failed"), "{err}");
    if placeholder {
        // Sign-in with a placeholder client id fails before any browser is opened.
        let err = setup
            .sign_in_oauth(&wp_account(), OAuthProvider::Google)
            .await
            .unwrap_err();
        assert!(err.0.starts_with("Setup failed"), "{err}");
    }
    h.backend.shutdown().await;
}

#[test]
fn usable_auth_falls_back() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let h = Harness::empty();
        assert_eq!(h.setup().usable_auth(&[]), AuthKind::Password);
        let ms = AuthKind::OAuth2(OAuthProvider::Microsoft);
        let placeholder = h
            .setup()
            .shared
            .setup
            .oauth_client(OAuthProvider::Microsoft)
            .is_placeholder();
        // With only OAuth on offer it is used even with a placeholder (the error explains).
        assert_eq!(h.setup().usable_auth(&[ms]), ms);
        let both = h.setup().usable_auth(&[ms, AuthKind::Password]);
        assert_eq!(both == AuthKind::Password, placeholder);
        h.backend.shutdown().await;
    });
}

#[test]
fn setup_errors_read_well() {
    let cases = [
        (
            PortError::Auth("x".into()),
            "The server rejected the sign-in: x",
        ),
        (PortError::Offline("x".into()), "Cannot reach the server: x"),
        (
            PortError::Transient("x".into()),
            "The server is temporarily unavailable: x",
        ),
        (
            PortError::Permanent("x".into()),
            "Setup failed: permanent failure: x",
        ),
    ];
    for (e, msg) in cases {
        assert_eq!(setup_error(&e).0, msg);
    }
}

// --- adapters and start-up on real files ----------------------------------------------------

#[test]
fn tls_wiring_builds_adapters_and_validates_roots() {
    assert!(TlsWiring::with_extra_root_pem(b"garbage").is_err());
    assert!(TlsWiring::with_extra_root_pem(b"").is_err());
    let auth: Arc<dyn AuthProvider> = Arc::new(FakeAuthProvider::new());
    for wiring in [
        TlsWiring::default(),
        TlsWiring::with_extra_root_pem(TEST_CA_PEM.as_bytes()).unwrap(),
    ] {
        let w = wiring.wire(&test_account(), auth.clone());
        assert_eq!(w.account.id, test_account().id);
        assert!(format!("{:?}", w.imap).contains("imap.example.com"));
    }
}

#[tokio::test]
async fn probe_reports_an_unreachable_imap_server_as_offline() {
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let server = ServerCfg {
        host: "127.0.0.1".into(),
        port,
        security: Security::Tls,
    };
    let creds = Credentials::Password {
        user: "u".into(),
        password: Secret::new("p"),
    };
    let r = SyncProbe::default().check_imap(&server, &creds).await;
    assert!(matches!(r, Err(PortError::Offline(_))), "{r:?}");
    let probe = SyncProbe::new(TlsWiring::with_extra_root_pem(TEST_CA_PEM.as_bytes()).unwrap());
    let r = probe.check_smtp(&server, &creds).await;
    assert!(matches!(r, Err(PortError::Offline(_))), "{r:?}");
    let auth = StaticAuth(creds.clone());
    auth.invalidate().await;
    assert_eq!(auth.credentials().await.unwrap(), creds);
}

#[tokio::test(start_paused = true)]
async fn start_with_opens_storage_under_the_given_paths() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::under(dir.path());
    let (config, storage) = open_files(&paths).unwrap();
    assert!(paths.database_file().exists() && paths.bodies_dir().exists());
    let ports = Ports {
        secrets: Arc::new(FakeSecretStore::new()),
        http: Arc::new(FakeHttp::new()),
        browser: Arc::new(FakeBrowserLauncher::new()),
        clock: Arc::new(FakeClock::new()),
    };
    assert!(format!("{ports:?}").contains("Ports"));
    let backend = start_with(config, &storage, ports, TlsWiring::default());
    let events = backend.events();
    assert_eq!(
        events.recv().await.unwrap(),
        BackendEvent::Action(Action::AccountsLoaded(vec![]))
    );
    assert!(matches!(
        events.recv().await.unwrap(),
        BackendEvent::Action(Action::RestoreOps { .. })
    ));
    backend.shutdown().await;
}

#[test]
fn open_storage_reports_unusable_directories() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, "x").unwrap();
    // The data directory is a regular file.
    let paths = Paths::new(dir.path(), &file, dir.path());
    assert!(
        open_storage(&paths, 1)
            .unwrap_err()
            .contains("cannot create")
    );
    // The cache directory is a regular file.
    let paths = Paths::new(dir.path(), dir.path().join("data"), &file);
    assert!(open_storage(&paths, 1).unwrap_err().contains("cannot open"));
    // An unreadable config stops before storage is touched.
    let paths = Paths::new(&file, dir.path().join("data2"), dir.path());
    assert!(open_files(&paths).is_err());
    assert!(!dir.path().join("data2").exists());
}

#[test]
fn deps_debug_hides_internals() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let env = TestEnv::new();
        let deps = LiveDeps {
            repo: Arc::new(env.repo.clone()),
            index: Arc::new(env.index.clone()),
            cache: Arc::new(env.cache.clone()),
            outbox: Arc::new(MemoryOutbox::default()),
            clock: Arc::new(env.clock),
            config: Arc::new(ConfigStore::load(Arc::new(MemoryConfigFile::default())).unwrap()),
            setup: AccountSetup::new(SetupDeps {
                http: Arc::new(FakeHttp::new()),
                secrets: Arc::new(FakeSecretStore::new()),
                browser: Arc::new(FakeBrowserLauncher::new()),
                clock: Arc::new(env.clock),
                probe: Arc::new(FakeServerProbe::new()),
                oauth: tailbox_core::config::OAuthOverrides::default(),
            }),
            wiring: Arc::new(TlsWiring::default()),
        };
        assert_eq!(format!("{deps:?}"), "LiveDeps { .. }");
    });
}
