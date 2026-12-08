//! Integration test of the app's live backend against the Docker servers (`cargo xtask it`,
//! see `tests/it/README.md`).
//!
//! Drives [`tailbox::live`] the way the GTK app does: account setup through the
//! `AccountSetupService` (connection test with the sync crate's adapters, secret stored,
//! account written to `config.toml`), then sync, body fetch and sending through the `Backend`
//! effects, then a restart from the saved `config.toml`. Dovecot serves IMAP, `GreenMail`
//! SMTP; both accept `it@example.com` / `itpass`. Only the keyring is a fake.
#![allow(
    clippy::unwrap_used,
    clippy::print_stderr,
    clippy::too_many_lines,
    missing_docs
)]

use std::sync::Arc;
use std::time::Duration;
use tailbox::backend::{Backend, BackendEvent};
use tailbox::clock::SystemClock;
use tailbox::config::{AppConfig, ConfigStore, FsConfigFile};
use tailbox::live::{LiveBackend, Ports, Storage, TlsWiring, open_storage, start_with};
use tailbox_auth::testing::FakeHttp;
use tailbox_core::paths::Paths;
use tailbox_core::state::{SendId, View};
use tailbox_core::testing::{FakeAuthProvider, FakeBrowserLauncher, FakeSecretStore};
use tailbox_core::{
    Account, AccountId, Action, Address, AuthKind, Credentials, Draft, Effect, Flags, Secret,
    Security, ServerCfg,
};
use tailbox_sync::connect::ImapConnector;
use tailbox_sync::imap::{TlsImapConnector, certs_from_pem};

const USER: &str = "it@example.com";
const PASSWORD: &str = "itpass";

fn port(var: &str, default: u16) -> u16 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn account(id: &str) -> Account {
    Account {
        id: AccountId::new(id),
        display_name: "IT".into(),
        email: USER.into(),
        imap: ServerCfg {
            host: "localhost".into(),
            port: port("TAILBOX_IT_IMAPS_PORT", 19993),
            security: Security::Tls,
        },
        smtp: ServerCfg {
            host: "localhost".into(),
            port: port("TAILBOX_IT_SMTPS_PORT", 13465),
            security: Security::Tls,
        },
        auth: AuthKind::Password,
        special_folders: vec![],
    }
}

fn start(paths: &Paths, storage: &Storage, secrets: &FakeSecretStore, ca: &[u8]) -> LiveBackend {
    let config =
        Arc::new(ConfigStore::load(Arc::new(FsConfigFile::new(paths.config_file()))).unwrap());
    start_with(
        config,
        storage,
        Ports {
            secrets: Arc::new(secrets.clone()),
            http: Arc::new(FakeHttp::new()),
            browser: Arc::new(FakeBrowserLauncher::new()),
            clock: Arc::new(SystemClock),
        },
        TlsWiring::with_extra_root_pem(ca).unwrap(),
    )
}

/// The next event matching `pred` (other events are skipped), within 60 s.
async fn until(
    events: &async_channel::Receiver<BackendEvent>,
    what: &str,
    pred: impl Fn(&BackendEvent) -> bool,
) -> BackendEvent {
    let wait = async {
        loop {
            let ev = events.recv().await.unwrap();
            if pred(&ev) {
                return ev;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Put a message with `subject` into the account's INBOX on Dovecot.
async fn deliver(subject: &str, ca: &[u8]) {
    let auth = Arc::new(FakeAuthProvider::with_credentials(Credentials::Password {
        user: USER.into(),
        password: Secret::new(PASSWORD),
    }));
    let imap = TlsImapConnector::new(account("x").imap, auth)
        .with_extra_roots(certs_from_pem(ca).unwrap())
        .connect()
        .await
        .unwrap();
    let raw = format!(
        "From: Ann <ann@example.com>\r\nTo: {USER}\r\nSubject: {subject}\r\n\
         Date: Thu, 07 Dec 2026 10:00:00 +0000\r\nMessage-ID: <{subject}@example.com>\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\nHello from the integration test.\r\n"
    );
    imap.append("INBOX", Flags::EMPTY, raw.as_bytes())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker servers: cargo xtask it"]
async fn live_backend_adds_an_account_syncs_fetches_sends_and_restarts() {
    let Some(ca_path) = std::env::var_os("TAILBOX_IT_CA") else {
        eprintln!("TAILBOX_IT_CA not set: run through `cargo xtask it`");
        return;
    };
    let ca = std::fs::read(ca_path).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::under(dir.path());
    let storage = open_storage(&paths, 10).unwrap();
    let secrets = FakeSecretStore::new();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let subject = format!("live-{nanos}");
    deliver(&subject, &ca).await;

    // First start: no accounts yet.
    let backend = start(&paths, &storage, &secrets, &ca);
    let events = backend.events();
    assert_eq!(
        events.recv().await.unwrap(),
        BackendEvent::Action(Action::AccountsLoaded(vec![]))
    );

    // Account setup: a wrong password is rejected by the real server and stores nothing.
    let setup = backend.setup();
    let acc = account("it");
    let err = setup.test_password(&acc, "wrong").await.unwrap_err();
    assert!(err.0.contains("rejected"), "{err}");
    assert!(secrets.is_empty());
    setup.test_password(&acc, PASSWORD).await.unwrap();
    setup
        .finish(acc.clone(), Some(PASSWORD.into()))
        .await
        .unwrap();
    assert_eq!(secrets.len(), 1);
    let saved =
        AppConfig::from_toml(&std::fs::read_to_string(paths.config_file()).unwrap()).unwrap();
    assert_eq!(saved.core.accounts, vec![acc.clone()]);
    until(&events, "AccountsLoaded", |e| {
        e == &BackendEvent::Action(Action::AccountsLoaded(vec![acc.clone()]))
    })
    .await;

    // The actor connects and syncs: the delivered message arrives, then the folder counters.
    let BackendEvent::Action(Action::HeadersSynced { messages, .. }) =
        until(&events, "the delivered message", |e| {
            matches!(e, BackendEvent::Action(Action::HeadersSynced { mailbox, messages, .. })
                if mailbox == "INBOX" && messages.iter().any(|m| m.subject == subject))
        })
        .await
    else {
        unreachable!()
    };
    let id = messages
        .iter()
        .find(|m| m.subject == subject)
        .unwrap()
        .id
        .clone();
    until(&events, "INBOX counters", |e| {
        matches!(e, BackendEvent::Folders { folders, .. }
            if folders.iter().any(|f| f.mailbox.path == "INBOX" && f.total >= 1 && f.unread >= 1))
    })
    .await;

    // Body fetch.
    backend.send(Effect::FetchBody(id.clone()));
    let BackendEvent::Action(Action::BodyFetched(_, body)) = until(
        &events,
        "the body",
        |e| matches!(e, BackendEvent::Action(Action::BodyFetched(got, _)) if got == &id),
    )
    .await
    else {
        unreachable!()
    };
    assert!(body.text.contains("integration test"), "{:?}", body.text);

    // Sending through GreenMail.
    let draft = Draft {
        from: Address::new(USER),
        to: vec![Address::new(USER)],
        subject: format!("sent-{nanos}"),
        body: "Sent by the live backend.".into(),
        ..Draft::default()
    };
    backend.send(Effect::Send {
        id: SendId(1),
        draft: Box::new(draft),
    });
    let sent = until(&events, "SendFinished", |e| {
        matches!(
            e,
            BackendEvent::Action(Action::SendFinished(SendId(1)) | Action::SendFailed { .. })
        )
    })
    .await;
    assert_eq!(sent, BackendEvent::Action(Action::SendFinished(SendId(1))));
    backend.shutdown().await;

    // Restart: the account comes back from config.toml and logs in with the stored secret;
    // mail delivered meanwhile arrives.
    let again = format!("again-{nanos}");
    deliver(&again, &ca).await;
    let backend = start(&paths, &storage, &secrets, &ca);
    let events = backend.events();
    assert_eq!(
        events.recv().await.unwrap(),
        BackendEvent::Action(Action::AccountsLoaded(vec![acc.clone()]))
    );
    until(&events, "new mail after the restart", |e| {
        matches!(e, BackendEvent::Action(Action::HeadersSynced { messages, .. })
            if messages.iter().any(|m| m.subject == again))
    })
    .await;
    // The incremental sync above carries only the new message; the mail cached before the
    // restart comes from the first page of the local cache (what the reducer asks for when
    // the list is first shown).
    backend.send(Effect::LoadMore {
        view: View::Unified,
        before: None,
    });
    until(&events, "the cached mail after the restart", |e| {
        matches!(e, BackendEvent::Action(Action::PageLoaded { view: View::Unified, messages, .. })
            if messages.iter().any(|m| m.subject == subject)
                && messages.iter().any(|m| m.subject == again))
    })
    .await;
    backend.shutdown().await;
}
