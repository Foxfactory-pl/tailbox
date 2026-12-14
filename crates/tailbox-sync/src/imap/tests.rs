//! Session tests: the real [`ImapSession`] code against scripted servers over duplex pipes.

use super::auth::{
    advertises_starttls, connect_over, negotiate_starttls, read_greeting, xoauth2_string,
};
use super::script::{Script, Step, cmd, lit, literal, raw, spawn, spawn_greeting};
use super::tls::certs_from_pem;
use super::{ImapSession, TlsImapConnector};
use crate::connect::{IdleEvent, IdleSession, ImapConnector};
use async_imap::Client;
use async_trait::async_trait;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tailbox_core::{
    AuthProvider, Capabilities, Credentials, Flags, ImapPort, MailboxRole, PortError, PortResult,
    Secret, Security, ServerCfg,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

const ALL: &str = "CONDSTORE QRESYNC MOVE UIDPLUS SPECIAL-USE IDLE X-GM-EXT-1 ENABLE";

fn creds() -> Credentials {
    Credentials::Password {
        user: "u".into(),
        password: Secret::new("p"),
    }
}

fn login() -> Step {
    cmd("LOGIN \"u\" \"p\"", "%T OK logged in\r\n")
}

fn caps_step(caps: &str) -> Step {
    cmd(
        "CAPABILITY",
        &format!("* CAPABILITY IMAP4rev1 {caps}\r\n%T OK done\r\n"),
    )
}

/// Connect a session whose server first plays login + capability detection, then `steps`.
async fn open(caps: &str, steps: Vec<Step>) -> (ImapSession<DuplexStream>, Script) {
    let mut all = vec![login(), caps_step(caps)];
    if caps.contains("QRESYNC") {
        all.push(cmd(
            "ENABLE QRESYNC",
            "* ENABLED QRESYNC\r\n%T OK enabled\r\n",
        ));
    }
    all.extend(steps);
    let (c, s) = spawn(all);
    let session = ImapSession::from_client(Client::new(c), &creds())
        .await
        .expect("session");
    (session, s)
}

fn select_step(path: &str, validity: u32, condstore: bool) -> Step {
    let suffix = if condstore { " (CONDSTORE)" } else { "" };
    cmd(
        &format!("SELECT \"{path}\"{suffix}"),
        &format!(
            "* FLAGS (\\Seen \\Deleted)\r\n* 3 EXISTS\r\n* 0 RECENT\r\n* OK [UIDVALIDITY {validity}] v\r\n* OK [UIDNEXT 20] n\r\n* OK [HIGHESTMODSEQ 99] m\r\n%T OK [READ-WRITE] done\r\n"
        ),
    )
}

fn ok(cmd_text: &str) -> Step {
    cmd(cmd_text, "%T OK done\r\n")
}

struct TestAuth {
    creds: PortResult<Credentials>,
    invalidated: AtomicUsize,
}

#[async_trait]
impl AuthProvider for TestAuth {
    async fn credentials(&self) -> PortResult<Credentials> {
        self.creds.clone()
    }
    async fn invalidate(&self) {
        self.invalidated.fetch_add(1, Ordering::SeqCst);
    }
}

// ----------------------------------------------------------------- connect ----

#[tokio::test]
async fn detects_capabilities_and_enables_qresync() {
    let (s, script) = open(ALL, vec![]).await;
    let caps = s.capabilities().await.unwrap();
    script.done().await;
    assert_eq!(
        caps,
        Capabilities {
            condstore: true,
            qresync: true,
            move_ext: true,
            uidplus: true,
            special_use: true,
            idle: true,
            gmail: true,
        }
    );
    assert!(format!("{s:?}").contains("ImapSession"));
}

#[tokio::test]
async fn failed_enable_downgrades_to_condstore() {
    let (c, script) = spawn(vec![
        login(),
        caps_step("QRESYNC ENABLE"),
        cmd("ENABLE QRESYNC", "%T BAD nope\r\n"),
    ]);
    let s = ImapSession::from_client(Client::new(c), &creds())
        .await
        .unwrap();
    script.done().await;
    let caps = s.capabilities().await.unwrap();
    assert!(caps.condstore && !caps.qresync);
}

#[tokio::test]
async fn offline_during_setup_is_reported() {
    let (c, script) = spawn(vec![login(), caps_step("QRESYNC")]);
    let err = ImapSession::from_client(Client::new(c), &creds())
        .await
        .unwrap_err();
    script.done().await;
    assert!(matches!(err, PortError::Offline(_)), "{err:?}");
}

#[tokio::test]
async fn rejected_password_is_auth_and_invalidates() {
    let (c, script) = spawn(vec![cmd(
        "LOGIN \"u\" \"p\"",
        "%T NO [AUTHENTICATIONFAILED] bad password\r\n",
    )]);
    let auth = TestAuth {
        creds: Ok(creds()),
        invalidated: AtomicUsize::new(0),
    };
    let err = connect_over(Client::new(c), &auth).await.unwrap_err();
    script.done().await;
    assert!(matches!(err, PortError::Auth(_)), "{err:?}");
    assert_eq!(auth.invalidated.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn missing_credentials_do_not_invalidate() {
    let (c, _script) = spawn(vec![]);
    let auth = TestAuth {
        creds: Err(PortError::Auth("no secret".into())),
        invalidated: AtomicUsize::new(0),
    };
    let err = connect_over(Client::new(c), &auth).await.unwrap_err();
    assert_eq!(err, PortError::Auth("no secret".into()));
    assert_eq!(auth.invalidated.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn connect_over_succeeds_without_invalidating() {
    let (c, script) = spawn(vec![login(), caps_step("IDLE")]);
    let auth = TestAuth {
        creds: Ok(creds()),
        invalidated: AtomicUsize::new(0),
    };
    let s = connect_over(Client::new(c), &auth).await.unwrap();
    script.done().await;
    assert!(s.capabilities().await.unwrap().idle);
    assert_eq!(auth.invalidated.load(Ordering::SeqCst), 0);
}

#[test]
fn xoauth2_sasl_string() {
    assert_eq!(
        xoauth2_string("me@x.pl", "tok"),
        "user=me@x.pl\u{1}auth=Bearer tok\u{1}\u{1}"
    );
}

const XOAUTH_B64: &str = "dXNlcj1tZUB4LnBsAWF1dGg9QmVhcmVyIHRvawEB";

fn oauth() -> Credentials {
    Credentials::OAuth2 {
        user: "me@x.pl".into(),
        access_token: Secret::new("tok"),
    }
}

#[tokio::test]
async fn xoauth2_login() {
    let (c, script) = spawn(vec![
        cmd("AUTHENTICATE XOAUTH2", "+ \r\n"),
        raw(XOAUTH_B64, "%T OK authenticated\r\n"),
        caps_step("IDLE"),
    ]);
    let s = ImapSession::from_client(Client::new(c), &oauth())
        .await
        .unwrap();
    script.done().await;
    assert!(s.capabilities().await.unwrap().idle);
}

#[tokio::test]
async fn xoauth2_rejection_answers_the_error_challenge() {
    let (c, script) = spawn(vec![
        cmd("AUTHENTICATE XOAUTH2", "+ \r\n"),
        raw(XOAUTH_B64, "+ eyJzdGF0dXMiOiI0MDAifQ==\r\n"),
        raw("", "%T NO [AUTHENTICATIONFAILED] Invalid credentials\r\n"),
    ]);
    let err = ImapSession::from_client(Client::new(c), &oauth())
        .await
        .err()
        .unwrap();
    script.done().await;
    assert!(matches!(err, PortError::Auth(_)), "{err:?}");
}

// ---------------------------------------------------------------- greeting ----

#[tokio::test]
async fn greeting_variants() {
    for (greeting, expect_ok) in [
        ("* OK ready\r\n", true),
        ("* PREAUTH hi\r\n", false),
        ("* BYE busy\r\n", false),
    ] {
        let (c, _s) = spawn_greeting(greeting, vec![]);
        let r = read_greeting(&mut Client::new(c)).await;
        assert_eq!(r.is_ok(), expect_ok, "{greeting}");
        if greeting.contains("BYE") {
            assert!(matches!(r, Err(PortError::Transient(_))));
        }
    }
    let (c, s) = tokio::io::duplex(64);
    drop(s);
    let r = read_greeting(&mut Client::new(c)).await;
    assert!(matches!(r, Err(PortError::Offline(_))));
}

// ---------------------------------------------------------------- starttls ----

#[test]
fn starttls_capability_line() {
    assert!(advertises_starttls(
        "* CAPABILITY IMAP4rev1 starttls AUTH=PLAIN\r\n"
    ));
    assert!(!advertises_starttls(
        "* CAPABILITY IMAP4rev1 LOGINDISABLED\r\n"
    ));
    assert!(!advertises_starttls("* OK STARTTLS\r\n"));
}

#[tokio::test]
async fn starttls_negotiation_leaves_tls_bytes_untouched() {
    let (mut c, script) = spawn_greeting(
        "* OK hello\r\n",
        vec![
            cmd(
                "CAPABILITY",
                "* CAPABILITY IMAP4rev1 STARTTLS\r\n%T OK done\r\n",
            ),
            cmd("STARTTLS", "%T OK Begin TLS now\r\nHELLO!!"),
        ],
    );
    negotiate_starttls(&mut c).await.unwrap();
    let mut next = [0u8; 7];
    c.read_exact(&mut next).await.unwrap();
    script.done().await;
    assert_eq!(&next, b"HELLO!!");
}

#[tokio::test]
async fn starttls_refuses_plaintext_without_capability() {
    let (mut c, script) = spawn_greeting(
        "* OK hello\r\n",
        vec![cmd(
            "CAPABILITY",
            "* CAPABILITY IMAP4rev1\r\n%T OK done\r\n",
        )],
    );
    let err = negotiate_starttls(&mut c).await.unwrap_err();
    script.done().await;
    match err {
        PortError::Permanent(m) => assert!(m.contains("STARTTLS")),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn starttls_error_paths() {
    // BYE greeting
    let (mut c, _s) = spawn_greeting("* BYE go away\r\n", vec![]);
    assert!(matches!(
        negotiate_starttls(&mut c).await,
        Err(PortError::Transient(_))
    ));
    // garbage greeting
    let (mut c, _s) = spawn_greeting("hello\r\n", vec![]);
    assert!(matches!(
        negotiate_starttls(&mut c).await,
        Err(PortError::Permanent(_))
    ));
    // STARTTLS rejected
    let (mut c, s) = spawn_greeting(
        "* OK hi\r\n",
        vec![
            cmd("CAPABILITY", "* CAPABILITY STARTTLS\r\n%T OK\r\n"),
            cmd("STARTTLS", "%T NO not now\r\n"),
        ],
    );
    let err = negotiate_starttls(&mut c).await.unwrap_err();
    s.done().await;
    assert!(matches!(err, PortError::Permanent(m) if m.contains("not now")));
    // overlong line
    let (mut c, mut srv) = tokio::io::duplex(64 * 1024);
    srv.write_all(&vec![b'x'; 20_000]).await.unwrap();
    assert!(matches!(
        negotiate_starttls(&mut c).await,
        Err(PortError::Permanent(_))
    ));
    // closed pipe
    let (mut c, srv) = tokio::io::duplex(64);
    drop(srv);
    assert!(matches!(
        negotiate_starttls(&mut c).await,
        Err(PortError::Offline(_))
    ));
}

// ---------------------------------------------------------------- mailboxes ----

#[tokio::test]
async fn lists_mailboxes_with_special_use() {
    let reply = "* LIST (\\HasNoChildren) \"/\" INBOX\r\n\
        * LIST (\\HasNoChildren \\Sent) \"/\" \"Sent Items\"\r\n\
        * LIST (\\Noselect \\HasChildren) \"/\" \"[Gmail]\"\r\n\
        * LIST (\\All \\HasNoChildren) \"/\" \"[Gmail]/All Mail\"\r\n\
        * LIST (\\HasNoChildren) \"/\" \"Wys&AUI-ane\"\r\n\
        * LIST (\\NonExistent) \"/\" ghost\r\n\
        %T OK done\r\n";
    let (s, script) = open(
        ALL,
        vec![cmd("LIST \"\" \"*\" RETURN (SPECIAL-USE)", reply)],
    )
    .await;
    let boxes = s.list_mailboxes().await.unwrap();
    script.done().await;
    let view: Vec<_> = boxes
        .iter()
        .map(|b| (b.path.as_str(), b.role, b.selectable))
        .collect();
    assert_eq!(
        view,
        vec![
            ("INBOX", Some(MailboxRole::Inbox), true),
            ("Sent Items", Some(MailboxRole::Sent), true),
            ("[Gmail]", None, false),
            ("[Gmail]/All Mail", Some(MailboxRole::Archive), true),
            ("Wysłane", None, true),
            ("ghost", None, false),
        ]
    );
}

#[tokio::test]
async fn lists_mailboxes_without_special_use() {
    let (s, script) = open(
        "IDLE",
        vec![cmd(
            "LIST \"\" \"*\"",
            "* LIST () \".\" INBOX\r\n%T OK done\r\n",
        )],
    )
    .await;
    let boxes = s.list_mailboxes().await.unwrap();
    script.done().await;
    assert_eq!(boxes.len(), 1);
    assert_eq!(boxes[0].role, Some(MailboxRole::Inbox));
}

// ------------------------------------------------------------------ select ----

#[tokio::test]
async fn select_reports_status_and_always_reselects() {
    let (s, script) = open(
        ALL,
        vec![select_step("INBOX", 7, true), select_step("INBOX", 8, true)],
    )
    .await;
    let st = s.select("INBOX").await.unwrap();
    assert_eq!(
        (st.uidvalidity, st.uidnext, st.highestmodseq, st.exists),
        (7, 20, Some(99), 3)
    );
    // a second select re-selects even for the same path (and notices the new UIDVALIDITY)
    assert_eq!(s.select("INBOX").await.unwrap().uidvalidity, 8);
    script.done().await;
}

#[tokio::test]
async fn select_without_condstore_and_errors() {
    let (s, script) = open(
        "IDLE",
        vec![
            select_step("INBOX", 1, false),
            cmd("SELECT \"Nope\"", "%T NO [NONEXISTENT] Unknown Mailbox\r\n"),
            cmd("SELECT \"Busy\"", "%T NO [UNAVAILABLE] try later\r\n"),
            cmd("SELECT \"Odd\"", "* 1 EXISTS\r\n%T OK done\r\n"),
        ],
    )
    .await;
    assert_eq!(s.select("INBOX").await.unwrap().uidvalidity, 1);
    assert!(matches!(
        s.select("Nope").await,
        Err(PortError::NotFound(_))
    ));
    assert!(matches!(
        s.select("Busy").await,
        Err(PortError::Transient(_))
    ));
    match s.select("Odd").await {
        Err(PortError::Permanent(m)) => assert!(m.contains("UIDVALIDITY")),
        other => panic!("{other:?}"),
    }
    script.done().await;
}

#[tokio::test]
async fn paths_are_reselected_lazily_and_only_when_needed() {
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd("UID SEARCH ALL", "* SEARCH 9 2 5\r\n%T OK done\r\n"),
            // same path: no SELECT
            cmd("UID SEARCH ALL", "* SEARCH\r\n%T OK done\r\n"),
            select_step("Archive", 2, true),
            cmd(
                "UID FETCH 1 (UID FLAGS)",
                "* 1 FETCH (UID 1 FLAGS (\\Seen \\Recent $Junk X))\r\n%T OK done\r\n",
            ),
            select_step("INBOX", 1, true),
            cmd("UID SEARCH ALL", "* SEARCH 1\r\n%T OK done\r\n"),
        ],
    )
    .await;
    assert_eq!(s.list_uids("INBOX").await.unwrap(), vec![2, 5, 9]);
    assert_eq!(s.list_uids("INBOX").await.unwrap().len(), 0);
    let f = s.fetch_flags("Archive", &[1]).await.unwrap();
    assert_eq!(f, vec![(1, Flags::SEEN.with(Flags::JUNK))]);
    assert_eq!(s.list_uids("INBOX").await.unwrap(), vec![1]);
    script.done().await;
}

#[tokio::test]
async fn failed_select_forces_reselect_next_time() {
    let (s, script) = open(
        "IDLE",
        vec![
            select_step("INBOX", 1, false),
            cmd("SELECT \"Other\"", "%T NO [UNAVAILABLE] later\r\n"),
            select_step("INBOX", 1, false),
            cmd("UID SEARCH ALL", "* SEARCH 4\r\n%T OK done\r\n"),
        ],
    )
    .await;
    s.select("INBOX").await.unwrap();
    assert!(s.select("Other").await.is_err());
    assert_eq!(s.list_uids("INBOX").await.unwrap(), vec![4]);
    script.done().await;
}

// ----------------------------------------------------------------- headers ----

const NESTED_BS: &str = r#"((("text" "plain" ("charset" "utf-8") NIL NIL "7bit" 11 1)("text" "html" ("charset" "utf-8") NIL NIL "7bit" 17 1) "alternative")("application" "pdf" ("name" "Faktura 1.pdf") NIL NIL "base64" 100 NIL ("attachment" ("filename" "Faktura 1.pdf")) NIL) "mixed")"#;
const PLAIN_BS: &str = r#"("text" "plain" ("charset" "utf-8") NIL NIL "7bit" 5 1)"#;

fn header_fetch(uid: u32, flags: &str, bs: &str, header: &str) -> String {
    format!(
        "* {uid} FETCH (UID {uid} FLAGS ({flags}) RFC822.SIZE {} INTERNALDATE \"17-Jul-1996 02:44:25 -0700\" BODYSTRUCTURE {bs} BODY[HEADER] {})\r\n",
        1000 + uid,
        lit(header)
    )
}

#[tokio::test]
async fn fetches_headers_in_request_order() {
    let reply = format!(
        "{}{}%T OK done\r\n",
        header_fetch(5, "\\Seen \\Flagged", NESTED_BS, "Subject: five\r\n\r\n"),
        header_fetch(9, "", PLAIN_BS, "Subject: nine\r\n\r\n"),
    );
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd(
                "UID FETCH 5,9,77 (UID FLAGS RFC822.SIZE INTERNALDATE BODYSTRUCTURE BODY.PEEK[HEADER])",
                &reply,
            ),
        ],
    )
    .await;
    let h = s.fetch_headers("INBOX", &[9, 5, 9, 77]).await.unwrap();
    script.done().await;
    assert_eq!(h.len(), 2);
    assert_eq!((h[0].uid, h[1].uid), (9, 5));
    assert_eq!(h[1].flags, Flags::SEEN.with(Flags::FLAGGED));
    assert!(h[1].has_attachments && !h[0].has_attachments);
    assert_eq!(h[1].header, b"Subject: five\r\n\r\n");
    assert_eq!(h[1].size, 1005);
    assert_eq!(h[1].internal_date.as_secs(), 837_596_665);
}

#[tokio::test]
async fn headers_tolerate_missing_attributes() {
    let reply = "* 1 FETCH (UID 3)\r\n* 2 FETCH (FLAGS (\\Seen))\r\n%T OK done\r\n";
    let (s, script) = open(
        "IDLE",
        vec![
            select_step("INBOX", 1, false),
            cmd(
                "UID FETCH 3 (UID FLAGS RFC822.SIZE INTERNALDATE BODYSTRUCTURE BODY.PEEK[HEADER])",
                reply,
            ),
        ],
    )
    .await;
    let h = s.fetch_headers("INBOX", &[3]).await.unwrap();
    script.done().await;
    assert_eq!(h.len(), 1);
    assert_eq!((h[0].size, h[0].internal_date.as_secs()), (0, 0));
    assert_eq!(h[0].header.len(), 0);
}

#[tokio::test]
async fn large_requests_are_chunked() {
    let uids: Vec<u32> = (1..=501).map(|i| 2 * i - 1).collect();
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd(
                "UID FETCH 1,3,5,*",
                "* 1 FETCH (UID 1 FLAGS (\\Seen))\r\n%T OK done\r\n",
            ),
            cmd(
                "UID FETCH 1001 (UID FLAGS)",
                "* 9 FETCH (UID 1001 FLAGS ())\r\n%T OK done\r\n",
            ),
        ],
    )
    .await;
    let f = s.fetch_flags("INBOX", &uids).await.unwrap();
    script.done().await;
    assert_eq!(f, vec![(1, Flags::SEEN), (1001, Flags::EMPTY)]);
}

// ------------------------------------------------------------------- flags ----

#[tokio::test]
async fn flags_since_and_changes_with_qresync() {
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd(
                "UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE 50)",
                "* 2 FETCH (UID 8 FLAGS (\\Seen) MODSEQ (60))\r\n%T OK done\r\n",
            ),
            cmd(
                "UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE 100 VANISHED)",
                "* VANISHED (EARLIER) 1:3,7\r\n* 4 FETCH (UID 8 FLAGS (\\Seen \\Answered) MODSEQ (120))\r\n* VANISHED 20\r\n%T OK done\r\n",
            ),
            cmd(
                "UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE 200 VANISHED)",
                "%T OK done\r\n",
            ),
            cmd(
                "UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE 300 VANISHED)",
                "* VANISHED (EARLIER) 1:4294967295\r\n%T OK done\r\n",
            ),
        ],
    )
    .await;
    assert_eq!(
        s.fetch_flags_since("INBOX", 50).await.unwrap(),
        vec![(8, Flags::SEEN)]
    );
    let c = s.fetch_changes_since("INBOX", 100).await.unwrap();
    assert_eq!(c.flags, vec![(8, Flags::SEEN.with(Flags::ANSWERED))]);
    assert_eq!(c.vanished, Some(vec![1, 2, 3, 7, 20]));
    let empty = s.fetch_changes_since("INBOX", 200).await.unwrap();
    assert_eq!((empty.flags.len(), empty.vanished), (0, Some(vec![])));
    assert!(matches!(
        s.fetch_changes_since("INBOX", 300).await,
        Err(PortError::Permanent(_))
    ));
    script.done().await;
}

#[tokio::test]
async fn changes_fall_back_without_qresync() {
    let (s, script) = open(
        "CONDSTORE",
        vec![
            select_step("INBOX", 1, true),
            cmd(
                "UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE 7)",
                "* 1 FETCH (UID 2 FLAGS (\\Deleted) MODSEQ (9))\r\n%T OK done\r\n",
            ),
        ],
    )
    .await;
    let c = s.fetch_changes_since("INBOX", 7).await.unwrap();
    script.done().await;
    assert_eq!(c.flags, vec![(2, Flags::DELETED)]);
    assert_eq!(c.vanished, None);
}

#[tokio::test]
async fn stores_flags() {
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            ok("UID STORE 1:3 +FLAGS.SILENT (\\Seen \\Flagged)"),
            ok("UID STORE 1:3 -FLAGS.SILENT (\\Deleted)"),
            ok("UID STORE 1:3 +FLAGS.SILENT (\\Seen)"),
        ],
    )
    .await;
    s.store_flags(
        "INBOX",
        &[3, 1, 2],
        Flags::SEEN.with(Flags::FLAGGED),
        Flags::DELETED,
    )
    .await
    .unwrap();
    s.store_flags("INBOX", &[1, 2, 3], Flags::SEEN, Flags::EMPTY)
        .await
        .unwrap();
    // nothing to do: no commands at all
    s.store_flags("INBOX", &[], Flags::SEEN, Flags::EMPTY)
        .await
        .unwrap();
    s.store_flags("INBOX", &[1], Flags::EMPTY, Flags::EMPTY)
        .await
        .unwrap();
    script.done().await;
}

// -------------------------------------------------------------------- bodies ----

#[tokio::test]
async fn fetches_raw_message() {
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd(
                "UID FETCH 5 BODY.PEEK[]",
                &format!(
                    "* 1 FETCH (UID 5 BODY[] {})\r\n%T OK done\r\n",
                    lit("Subject: x\r\n\r\nbody")
                ),
            ),
            cmd("UID FETCH 6 BODY.PEEK[]", "%T OK done\r\n"),
        ],
    )
    .await;
    assert_eq!(
        s.fetch_raw("INBOX", 5).await.unwrap(),
        b"Subject: x\r\n\r\nbody"
    );
    assert!(matches!(
        s.fetch_raw("INBOX", 6).await,
        Err(PortError::NotFound(_))
    ));
    script.done().await;
}

#[tokio::test]
async fn text_parts_skip_attachment_bytes() {
    let header = "Subject: Test\r\nContent-Type: multipart/mixed; boundary=\"orig\"\r\n\r\n";
    let parts = format!(
        "* 1 FETCH (UID 5 BODY[HEADER] {} BODY[1.1.MIME] {} BODY[1.1] {} BODY[1.2.MIME] {} BODY[1.2] {})\r\n%T OK done\r\n",
        lit(header),
        lit("Content-Type: text/plain; charset=utf-8\r\n\r\n"),
        lit("hello plain world"),
        lit("Content-Type: text/html; charset=utf-8\r\n\r\n"),
        lit("<p>hello html</p>"),
    );
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd(
                "UID FETCH 5 (BODYSTRUCTURE)",
                &format!("* 1 FETCH (UID 5 BODYSTRUCTURE {NESTED_BS})\r\n%T OK done\r\n"),
            ),
            cmd(
                "UID FETCH 5 (BODY.PEEK[HEADER] BODY.PEEK[1.1.MIME] BODY.PEEK[1.1] BODY.PEEK[1.2.MIME] BODY.PEEK[1.2])",
                &parts,
            ),
        ],
    )
    .await;
    let got = s.fetch_text_parts("INBOX", &[5]).await.unwrap();
    script.done().await;
    assert_eq!(got.len(), 1);
    let raw = &got[0].1;
    let idx = tailbox_mime::index_text(raw);
    assert!(
        idx.body.contains("hello"),
        "{:?}",
        String::from_utf8_lossy(raw)
    );
    assert_eq!(idx.attachment_names, "Faktura 1.pdf");
    assert!(!String::from_utf8_lossy(raw).contains("orig"));
}

#[tokio::test]
async fn text_parts_of_single_part_and_missing_messages() {
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd(
                "UID FETCH 5 (BODYSTRUCTURE)",
                &format!("* 1 FETCH (UID 5 BODYSTRUCTURE {PLAIN_BS})\r\n%T OK done\r\n"),
            ),
            cmd(
                "UID FETCH 5 (BODY.PEEK[HEADER] BODY.PEEK[1])",
                &format!(
                    "* 1 FETCH (UID 5 BODY[HEADER] {} BODY[1] {} BODY[TEXT] {})\r\n%T OK done\r\n",
                    lit("Subject: S\r\nContent-Type: text/plain\r\n\r\n"),
                    lit("just text"),
                    lit("ignored"),
                ),
            ),
            cmd("UID FETCH 6 (BODYSTRUCTURE)", "%T OK done\r\n"),
        ],
    )
    .await;
    let got = s.fetch_text_parts("INBOX", &[5]).await.unwrap();
    assert_eq!(tailbox_mime::index_text(&got[0].1).body, "just text");
    // a message the server does not answer for is left out
    let none = s.fetch_text_parts("INBOX", &[6]).await.unwrap();
    assert_eq!(none.len(), 0);
    script.done().await;
}

/// A multi-part response for the batch tests: header, one text part, one attachment stub left
/// out of the part fetch.
fn nested_answer(uid: u32, word: &str) -> String {
    format!(
        "* {uid} FETCH (UID {uid} BODY[HEADER] {} BODY[1.1.MIME] {} BODY[1.1] {} BODY[1.2.MIME] {} BODY[1.2] {})\r\n",
        lit("Subject: S\r\nContent-Type: multipart/mixed; boundary=\"orig\"\r\n\r\n"),
        lit("Content-Type: text/plain; charset=utf-8\r\n\r\n"),
        lit(word),
        lit("Content-Type: text/html; charset=utf-8\r\n\r\n"),
        lit("<p>html</p>"),
    )
}

const NESTED_ITEMS: &str =
    "(BODY.PEEK[HEADER] BODY.PEEK[1.1.MIME] BODY.PEEK[1.1] BODY.PEEK[1.2.MIME] BODY.PEEK[1.2])";

#[tokio::test]
async fn text_parts_of_a_batch_use_one_structure_fetch_and_one_fetch_per_group() {
    let structures = format!(
        "* 1 FETCH (UID 5 BODYSTRUCTURE {NESTED_BS})\r\n\
         * 2 FETCH (UID 6 BODYSTRUCTURE {PLAIN_BS})\r\n\
         * 3 FETCH (UID 7 BODYSTRUCTURE {NESTED_BS})\r\n%T OK done\r\n"
    );
    let plain = format!(
        "* 2 FETCH (UID 6 BODY[HEADER] {} BODY[1] {})\r\n%T OK done\r\n",
        lit("Subject: P\r\nContent-Type: text/plain\r\n\r\n"),
        lit("plain six"),
    );
    let nested = format!(
        "{}{}%T OK done\r\n",
        nested_answer(5, "word five"),
        nested_answer(7, "word seven")
    );
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            // one BODYSTRUCTURE command for the whole batch (UID 8 is expunged: no answer)
            cmd("UID FETCH 5:8 (BODYSTRUCTURE)", &structures),
            // then one command per structure; attachments are never requested
            cmd(&format!("UID FETCH 5,7 {NESTED_ITEMS}"), &nested),
            cmd("UID FETCH 6 (BODY.PEEK[HEADER] BODY.PEEK[1])", &plain),
        ],
    )
    .await;
    let got = s.fetch_text_parts("INBOX", &[7, 5, 6, 8, 5]).await.unwrap();
    script.done().await;
    let uids: Vec<u32> = got.iter().map(|(u, _)| *u).collect();
    assert_eq!(
        uids,
        [7, 5, 6],
        "request order, duplicates once, missing left out"
    );
    let body = |i: usize| tailbox_mime::index_text(&got[i].1).body;
    assert!(body(0).contains("word seven"));
    assert!(body(1).contains("word five"));
    assert!(body(2).contains("plain six"));
}

#[tokio::test]
async fn text_parts_command_errors_propagate() {
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd(
                "UID FETCH 5:6 (BODYSTRUCTURE)",
                "%T NO [SERVERBUG] boom\r\n",
            ),
            cmd(
                "UID FETCH 5:6 (BODYSTRUCTURE)",
                &format!(
                    "* 1 FETCH (UID 5 BODYSTRUCTURE {PLAIN_BS})\r\n\
                     * 2 FETCH (UID 6 BODYSTRUCTURE {PLAIN_BS})\r\n%T OK done\r\n"
                ),
            ),
            cmd(
                "UID FETCH 5:6 (BODY.PEEK[HEADER] BODY.PEEK[1])",
                "%T NO [SERVERBUG] boom\r\n",
            ),
        ],
    )
    .await;
    assert!(s.fetch_text_parts("INBOX", &[5, 6]).await.is_err());
    assert!(s.fetch_text_parts("INBOX", &[5, 6]).await.is_err());
    script.done().await;
}

// ------------------------------------------------------------ move & expunge ----

#[tokio::test]
async fn moves_with_move_extension() {
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            ok("UID MOVE 1:2 \"Archive\""),
            cmd(
                "UID MOVE 4 \"Nope\"",
                "%T NO [TRYCREATE] no such folder\r\n",
            ),
        ],
    )
    .await;
    s.move_messages("INBOX", &[2, 1], "Archive").await.unwrap();
    assert!(matches!(
        s.move_messages("INBOX", &[4], "Nope").await,
        Err(PortError::NotFound(_))
    ));
    s.move_messages("INBOX", &[], "Archive").await.unwrap();
    script.done().await;
}

#[tokio::test]
async fn move_falls_back_to_copy_and_uid_expunge() {
    let (s, script) = open(
        "UIDPLUS IDLE",
        vec![
            select_step("INBOX", 1, false),
            ok("UID COPY 1:2 \"Archive\""),
            ok("UID STORE 1:2 +FLAGS.SILENT (\\Deleted)"),
            cmd(
                "UID EXPUNGE 1:2",
                "* 2 EXPUNGE\r\n* 1 EXPUNGE\r\n%T OK done\r\n",
            ),
        ],
    )
    .await;
    s.move_messages("INBOX", &[1, 2], "Archive").await.unwrap();
    script.done().await;
}

#[tokio::test]
async fn move_and_expunge_need_uidplus() {
    let (s, script) = open("IDLE", vec![]).await;
    for r in [
        s.move_messages("INBOX", &[1], "Archive").await,
        s.expunge("INBOX", &[1]).await,
    ] {
        match r {
            Err(PortError::Permanent(m)) => assert!(m.contains("UIDPLUS")),
            other => panic!("{other:?}"),
        }
    }
    s.expunge("INBOX", &[]).await.unwrap();
    script.done().await;
}

#[tokio::test]
async fn expunges_uids() {
    let (s, script) = open(
        ALL,
        vec![
            select_step("Trash", 1, true),
            ok("UID STORE 5,7 +FLAGS.SILENT (\\Deleted)"),
            ok("UID EXPUNGE 5,7"),
        ],
    )
    .await;
    s.expunge("Trash", &[7, 5]).await.unwrap();
    script.done().await;
}

// -------------------------------------------------------------------- append ----

#[tokio::test]
async fn appends_and_reports_appenduid() {
    let (s, script) = open(
        ALL,
        vec![
            literal(
                "APPEND \"Sent\" (\\Seen) {5}",
                b"hello",
                "* 4 EXISTS\r\n%T OK [APPENDUID 38505 3955] APPEND completed\r\n",
            ),
            literal("APPEND \"Sent\" {3}", b"abc", "%T OK done\r\n"),
            cmd(
                "APPEND \"Nope\" {1}",
                "%T NO [TRYCREATE] no such mailbox\r\n",
            ),
        ],
    )
    .await;
    assert_eq!(
        s.append("Sent", Flags::SEEN, b"hello").await.unwrap(),
        Some(3955)
    );
    assert_eq!(s.append("Sent", Flags::EMPTY, b"abc").await.unwrap(), None);
    assert!(matches!(
        s.append("Nope", Flags::EMPTY, b"x").await,
        Err(PortError::NotFound(_))
    ));
    script.done().await;
}

// --------------------------------------------------------------------- gmail ----

#[tokio::test]
async fn gmail_extensions() {
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd(
                "UID FETCH 5:6 (UID X-GM-MSGID)",
                "* 1 FETCH (UID 5 X-GM-MSGID 1278455344230334865)\r\n* 2 FETCH (UID 6)\r\n%T OK done\r\n",
            ),
            ok("UID STORE 5:6 -X-GM-LABELS (\\Inbox \"My Label\")"),
        ],
    )
    .await;
    assert_eq!(
        s.gmail_message_ids("INBOX", &[6, 5]).await.unwrap(),
        vec![(5, 1_278_455_344_230_334_865)]
    );
    s.gmail_remove_labels("INBOX", &[5, 6], &["\\Inbox".into(), "My Label".into()])
        .await
        .unwrap();
    s.gmail_remove_labels("INBOX", &[], &["x".into()])
        .await
        .unwrap();
    s.gmail_remove_labels("INBOX", &[1], &[]).await.unwrap();
    script.done().await;
}

#[tokio::test]
async fn gmail_methods_need_the_extension() {
    let (s, script) = open("IDLE", vec![]).await;
    assert!(matches!(
        s.gmail_message_ids("INBOX", &[1]).await,
        Err(PortError::Permanent(_))
    ));
    assert!(matches!(
        s.gmail_remove_labels("INBOX", &[1], &["x".into()]).await,
        Err(PortError::Permanent(_))
    ));
    script.done().await;
}

// -------------------------------------------------------------- failure modes ----

#[tokio::test]
async fn server_errors_keep_the_session_usable() {
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd(
                "UID STORE 1 +FLAGS.SILENT (\\Seen)",
                "%T NO [LIMIT] too many\r\n",
            ),
            cmd("UID STORE 2 +FLAGS.SILENT (\\Seen)", "%T BAD syntax\r\n"),
            cmd("UID SEARCH ALL", "* SEARCH 1\r\n%T OK done\r\n"),
        ],
    )
    .await;
    let r = s
        .store_flags("INBOX", &[1], Flags::SEEN, Flags::EMPTY)
        .await;
    assert!(matches!(r, Err(PortError::Transient(_))));
    let r = s
        .store_flags("INBOX", &[2], Flags::SEEN, Flags::EMPTY)
        .await;
    assert!(matches!(r, Err(PortError::Permanent(_))));
    assert_eq!(s.list_uids("INBOX").await.unwrap(), vec![1]);
    script.done().await;
}

#[tokio::test]
async fn control_characters_in_names_never_reach_the_wire_raw() {
    // CR/LF in a folder name are modified-UTF-7 encoded, so they cannot inject commands.
    let (s, script) = open(
        ALL,
        vec![cmd(
            "SELECT \"bad&AAo-name\" (CONDSTORE)",
            "* OK [UIDVALIDITY 1] v\r\n%T OK done\r\n",
        )],
    )
    .await;
    s.select("bad\nname").await.unwrap();
    script.done().await;
}

#[tokio::test]
async fn dropped_connection_poisons_the_session() {
    let (s, script) = open(ALL, vec![select_step("INBOX", 1, true)]).await;
    // the script ends after SELECT; the server then closes the pipe
    s.select("INBOX").await.unwrap();
    script.done().await;
    let first = s.list_uids("INBOX").await.unwrap_err();
    assert!(matches!(first, PortError::Offline(_)), "{first:?}");
    let second = s.fetch_raw("INBOX", 1).await.unwrap_err();
    match second {
        PortError::Offline(m) => assert!(m.contains("session closed")),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        s.append("INBOX", Flags::EMPTY, b"x").await,
        Err(PortError::Offline(_))
    ));
}

#[tokio::test]
async fn bye_is_offline() {
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd("UID SEARCH ALL", "* BYE server shutting down\r\n"),
        ],
    )
    .await;
    let err = s.list_uids("INBOX").await.unwrap_err();
    script.done().await;
    assert!(matches!(err, PortError::Offline(_)), "{err:?}");
}

#[tokio::test(start_paused = true)]
async fn silent_server_times_out() {
    let (s, _script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd("UID SEARCH ALL", ""),
            raw("never sent", ""),
        ],
    )
    .await;
    let err = s.list_uids("INBOX").await.unwrap_err();
    match err {
        PortError::Offline(m) => assert!(m.contains("timed out")),
        other => panic!("{other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn silent_server_times_out_during_append() {
    let (s, _script) = open(
        ALL,
        vec![cmd("APPEND \"Sent\" {1}", ""), raw("never sent", "")],
    )
    .await;
    let err = s.append("Sent", Flags::EMPTY, b"x").await.unwrap_err();
    assert!(matches!(err, PortError::Offline(_)), "{err:?}");
}

// ---------------------------------------------------------------------- idle ----

#[tokio::test]
async fn idle_reports_changes_and_timeouts() {
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd("IDLE", "+ idling\r\n* 4 EXISTS\r\n"),
            raw("DONE", "%T OK idle done\r\n"),
            cmd("IDLE", "+ idling\r\n"),
            raw("DONE", "%T OK idle done\r\n"),
        ],
    )
    .await;
    let mut idle = s.into_idle("INBOX").await.unwrap();
    assert_eq!(
        idle.wait(Duration::from_secs(3600)).await.unwrap(),
        IdleEvent::Changed
    );
    // nothing happens now: the wait times out (virtual time is not needed, the delay is tiny)
    assert_eq!(
        idle.wait(Duration::from_millis(5)).await.unwrap(),
        IdleEvent::Timeout
    );
    script.done().await;
}

#[tokio::test]
async fn idle_connection_loss_is_offline_and_final() {
    let (s, script) = open(
        ALL,
        vec![select_step("INBOX", 1, true), cmd("IDLE", "+ idling\r\n")],
    )
    .await;
    let mut idle = s.into_idle("INBOX").await.unwrap();
    let err = idle.wait(Duration::from_secs(60)).await.unwrap_err();
    script.done().await;
    assert!(matches!(err, PortError::Offline(_)), "{err:?}");
    let again = idle.wait(Duration::from_secs(1)).await.unwrap_err();
    assert!(matches!(again, PortError::Offline(_)));
    assert!(format!("{idle:?}").contains("ImapIdleSession"));
}

#[tokio::test]
async fn idle_rejected_by_server() {
    let (s, script) = open(
        ALL,
        vec![
            select_step("INBOX", 1, true),
            cmd("IDLE", "%T BAD no idle\r\n"),
        ],
    )
    .await;
    let mut idle = s.into_idle("INBOX").await.unwrap();
    let err = idle.wait(Duration::from_secs(60)).await.unwrap_err();
    script.done().await;
    assert!(
        matches!(err, PortError::Offline(_) | PortError::Permanent(_)),
        "{err:?}"
    );
}

#[tokio::test]
async fn idle_needs_the_capability_and_a_mailbox() {
    let (s, _script) = open("CONDSTORE", vec![]).await;
    assert!(matches!(
        s.into_idle("INBOX").await,
        Err(PortError::Permanent(_))
    ));
    let (s, script) = open(
        "IDLE",
        vec![cmd("SELECT \"Gone\"", "%T NO [NONEXISTENT] x\r\n")],
    )
    .await;
    assert!(matches!(
        s.into_idle("Gone").await,
        Err(PortError::NotFound(_))
    ));
    script.done().await;
}

// ----------------------------------------------------------------------- tls ----

pub(super) const TEST_CA: &str = "-----BEGIN CERTIFICATE-----
MIIBjDCCATGgAwIBAgIUeSpvRCVYZD3lrnCwaDTsWiyvn1kwCgYIKoZIzj0EAwIw
GjEYMBYGA1UEAwwPdGFpbGJveC10ZXN0LWNhMCAXDTI2MTIwODA3NDI1MFoYDzIx
MjYxMTE0MDc0MjUwWjAaMRgwFgYDVQQDDA90YWlsYm94LXRlc3QtY2EwWTATBgcq
hkjOPQIBBggqhkjOPQMBBwNCAAQG4koCu5Oteny83Wat7m1ljOrCj472f6PD4nJO
rW3j149at/mu0nxdxXxiX/2Njqk39OcuAhK1TeHGb1fervJgo1MwUTAdBgNVHQ4E
FgQULXe4zDgzebKQL//DlBJOC3xPpccwHwYDVR0jBBgwFoAULXe4zDgzebKQL//D
lBJOC3xPpccwDwYDVR0TAQH/BAUwAwEB/zAKBggqhkjOPQQDAgNJADBGAiEA5mfF
7n6xMaN7vWdFwVGYCa0CgVPtclQRoHUC7shsu3ECIQChmIaJwzJhJl1/9lxnGaFa
2HfrskhvspidiET3TMsmaA==
-----END CERTIFICATE-----
";

#[test]
fn pem_parsing() {
    let one = certs_from_pem(TEST_CA.as_bytes()).unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].as_ref()[0], 0x30); // DER SEQUENCE
    let two = certs_from_pem(format!("junk\n{TEST_CA}\n{TEST_CA}").as_bytes()).unwrap();
    assert_eq!(two.len(), 2);
    assert!(matches!(certs_from_pem(b""), Err(PortError::Permanent(_))));
    assert!(matches!(
        certs_from_pem(b"just some text"),
        Err(PortError::Permanent(_))
    ));
    let bad = "-----BEGIN CERTIFICATE-----\n!!!notbase64!!!\n-----END CERTIFICATE-----\n";
    match certs_from_pem(bad.as_bytes()) {
        Err(PortError::Permanent(m)) => assert!(m.contains("PEM")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn connector_builder_and_debug() {
    let auth = Arc::new(TestAuth {
        creds: Ok(creds()),
        invalidated: AtomicUsize::new(0),
    });
    let server = ServerCfg {
        host: "imap.example.com".into(),
        port: 993,
        security: Security::Tls,
    };
    let c = TlsImapConnector::new(server, auth)
        .with_extra_roots(certs_from_pem(TEST_CA.as_bytes()).unwrap());
    let d = format!("{c:?}");
    assert!(d.contains("imap.example.com") && d.contains("993"));
    assert!(!d.contains("tailbox-test-ca"));
    // object safety of the connector port
    let _dyn: &dyn ImapConnector = &c;
}
