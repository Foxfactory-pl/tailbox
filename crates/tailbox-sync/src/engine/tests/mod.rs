//! Engine tests over the in-memory fakes (`crate::testing::TestEnv`), in paused tokio time.
//!
//! Settings are shrunk (`initial_headers` 3, `header_batch` 2, `index_batch` 2,
//! `flag_chunk` 2) so every batching path is exercised with a handful of messages.

#![allow(
    clippy::assert_is_empty,
    reason = "`assert!(x.is_empty())` reads better for command logs and event lists"
)]

mod body;
mod faulty;
mod folders;
mod headers;
mod index;

pub(crate) use faulty::faulty_engine;

use super::SyncEngine;
use crate::testing::TestEnv;
use std::sync::Arc;
use std::time::Duration;
use tailbox_core::{AccountId, Action, Capabilities, MessageId, MessageSummary};

/// A small message with a unique subject and body word.
pub(super) fn raw(n: u32) -> Vec<u8> {
    format!(
        "From: Alice <alice@example.com>\r\nTo: Bob <bob@example.com>, carol@example.com\r\n\
         Subject: Message {n}\r\nDate: Tue, 14 Nov 2023 22:13:{:02} +0000\r\n\r\n\
         Body word{n} here.\r\n",
        n % 60
    )
    .into_bytes()
}

/// Server capabilities used by most tests: CONDSTORE without QRESYNC (the fake's default).
pub(super) fn caps() -> Capabilities {
    Capabilities {
        condstore: true,
        qresync: false,
        move_ext: true,
        uidplus: true,
        special_use: true,
        idle: true,
        gmail: false,
    }
}

/// A test environment with small batch sizes and no throttle.
pub(super) fn env() -> TestEnv {
    let mut env = TestEnv::new();
    env.settings.initial_headers = 3;
    env.settings.header_batch = 2;
    env.settings.index_batch = 2;
    env.settings.flag_chunk = 2;
    env.settings.index_throttle = Duration::from_millis(50);
    env
}

/// Configure the fake server with `caps` and build an engine that knows them.
pub(super) fn engine_with(env: &TestEnv, caps: Capabilities) -> SyncEngine {
    env.imap.set_capabilities(caps);
    SyncEngine::new(env.ctx(), Arc::new(env.imap.clone()), caps)
}

/// An engine over the default capabilities.
pub(super) fn engine(env: &TestEnv) -> SyncEngine {
    engine_with(env, caps())
}

/// Add `n` messages to a folder; returns their UIDs.
pub(super) fn fill(env: &TestEnv, path: &str, n: u32) -> Vec<u32> {
    (0..n)
        .map(|_| {
            let next = env.imap.uids(path).last().map_or(1, |u| u + 1);
            env.imap
                .add_message(path, &raw(next), tailbox_core::Flags::EMPTY)
        })
        .collect()
}

pub(super) fn acc() -> AccountId {
    AccountId::new("acc")
}

pub(super) fn id(path: &str, uidvalidity: u32, uid: u32) -> MessageId {
    MessageId::new(acc(), path, uidvalidity, uid)
}

/// The `HeadersSynced` events of a drained event list, simplified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Synced {
    pub mailbox: String,
    pub uids: Vec<u32>,
    pub removed: Vec<u32>,
    pub end_reached: bool,
    pub new_mail: bool,
}

pub(super) fn synced(events: &[Action]) -> Vec<Synced> {
    events
        .iter()
        .filter_map(|a| match a {
            Action::HeadersSynced {
                mailbox,
                messages,
                removed,
                end_reached,
                new_mail,
                ..
            } => Some(Synced {
                mailbox: mailbox.clone(),
                uids: messages.iter().map(|m| m.id.uid).collect(),
                removed: removed.iter().map(|m| m.uid).collect(),
                end_reached: *end_reached,
                new_mail: *new_mail,
            }),
            _ => None,
        })
        .collect()
}

/// Rows of a `HeadersSynced` event, for checking their content.
pub(super) fn synced_rows(events: &[Action]) -> Vec<MessageSummary> {
    events
        .iter()
        .flat_map(|a| match a {
            Action::HeadersSynced { messages, .. } => messages.clone(),
            _ => Vec::new(),
        })
        .collect()
}

/// `(done, total)` of the `IndexProgress` events.
pub(super) fn progress(events: &[Action]) -> Vec<(u64, u64)> {
    events
        .iter()
        .filter_map(|a| match a {
            Action::IndexProgress { done, total, .. } => Some((*done, *total)),
            _ => None,
        })
        .collect()
}

/// Commands of the fake server that start with `prefix`.
pub(super) fn cmds(env: &TestEnv, prefix: &str) -> Vec<String> {
    env.imap
        .commands()
        .into_iter()
        .filter(|c| c.starts_with(prefix))
        .collect()
}
