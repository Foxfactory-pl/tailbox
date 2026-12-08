//! Test helper: plays the server side of an IMAP conversation over `tokio::io::duplex`.
//!
//! A script is a list of [`Step`]s. For each step the server reads one client line, checks it
//! against the expectation and writes the canned reply, replacing `%T` with the tag of the
//! client's last command. An expectation ending in `*` matches by prefix (after the tag),
//! anything else must match exactly. A mismatch panics inside the server task and is reported
//! by [`Script::done`].

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::task::JoinHandle;

/// One expected client message and the server's answer.
pub(super) enum Step {
    /// A tagged command line.
    Cmd { expect: String, reply: String },
    /// An untagged client line (SASL continuation, `DONE`).
    Raw { expect: String, reply: String },
    /// A tagged command ending in a synchronizing literal: the server answers `+`, reads the
    /// literal and its CRLF, then writes `reply`.
    Literal {
        expect: String,
        data: Vec<u8>,
        reply: String,
    },
}

/// Expect a tagged command.
pub(super) fn cmd(expect: &str, reply: &str) -> Step {
    Step::Cmd {
        expect: expect.into(),
        reply: reply.into(),
    }
}

/// Expect an untagged client line.
pub(super) fn raw(expect: &str, reply: &str) -> Step {
    Step::Raw {
        expect: expect.into(),
        reply: reply.into(),
    }
}

/// Expect a tagged command followed by a literal.
pub(super) fn literal(expect: &str, data: &[u8], reply: &str) -> Step {
    Step::Literal {
        expect: expect.into(),
        data: data.to_vec(),
        reply: reply.into(),
    }
}

/// An IMAP literal: `{n}\r\n` followed by the text.
pub(super) fn lit(s: &str) -> String {
    format!("{{{}}}\r\n{s}", s.len())
}

fn matches(expect: &str, got: &str) -> bool {
    expect
        .strip_suffix('*')
        .map_or(expect == got, |prefix| got.starts_with(prefix))
}

/// Handle on the running server task.
pub(super) struct Script {
    handle: JoinHandle<()>,
}

impl Script {
    /// Wait for the script to finish; panics with the server's message when the client
    /// deviated from it (or the script was not fully consumed).
    pub(super) async fn done(self) {
        if let Err(e) = self.handle.await {
            std::panic::resume_unwind(e.into_panic());
        }
    }
}

/// Start a server for `steps`; returns the client's end of the pipe.
pub(super) fn spawn(steps: Vec<Step>) -> (DuplexStream, Script) {
    spawn_greeting("", steps)
}

/// Like [`spawn`], but the server first writes `greeting` unprompted.
pub(super) fn spawn_greeting(greeting: &str, steps: Vec<Step>) -> (DuplexStream, Script) {
    let (client, server) = tokio::io::duplex(256 * 1024);
    let greeting = greeting.to_owned();
    let handle = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(server);
        let mut r = BufReader::new(r);
        w.write_all(greeting.as_bytes()).await.expect("greeting");
        let mut tag = String::new();
        for (i, step) in steps.into_iter().enumerate() {
            let (expect, reply, tagged) = match &step {
                Step::Cmd { expect, reply } | Step::Literal { expect, reply, .. } => {
                    (expect, reply, true)
                }
                Step::Raw { expect, reply } => (expect, reply, false),
            };
            let mut line = String::new();
            let n = r.read_line(&mut line).await.expect("server read");
            assert!(n > 0, "client closed before step {i}: expected {expect:?}");
            let line = line.trim_end_matches(['\r', '\n']);
            let body = if tagged {
                let (t, rest) = line.split_once(' ').expect("tagged line");
                tag = t.to_owned();
                rest
            } else {
                line
            };
            assert!(
                matches(expect, body),
                "step {i}: expected {expect:?}, client sent {body:?}"
            );
            if let Step::Literal { data, .. } = &step {
                w.write_all(b"+ ready\r\n").await.expect("server write");
                let mut buf = vec![0u8; data.len() + 2];
                r.read_exact(&mut buf).await.expect("literal");
                let mut want = data.clone();
                want.extend_from_slice(b"\r\n");
                assert_eq!(buf, want, "step {i}: literal differs");
            }
            if !reply.is_empty() {
                w.write_all(reply.replace("%T", &tag).as_bytes())
                    .await
                    .expect("server write");
            }
        }
    });
    (client, Script { handle })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_rules() {
        assert!(matches("A B", "A B"));
        assert!(!matches("A B", "A B C"));
        assert!(matches("A *", "A B C"));
        assert!(!matches("A *", "B"));
    }

    #[tokio::test]
    #[should_panic(expected = "expected \"NOOP\"")]
    async fn mismatch_is_reported() {
        let (mut c, s) = spawn(vec![cmd("NOOP", "")]);
        c.write_all(b"t1 LOGOUT\r\n").await.unwrap();
        s.done().await;
    }

    #[tokio::test]
    #[should_panic(expected = "client closed")]
    async fn early_close_is_reported() {
        let (c, s) = spawn(vec![cmd("NOOP", "")]);
        drop(c);
        s.done().await;
    }
}
