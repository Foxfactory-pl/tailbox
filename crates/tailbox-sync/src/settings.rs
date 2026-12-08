//! Tunables of the sync engine. Defaults follow DESIGN.md §2.5.

use std::time::Duration;

/// Settings for one account's sync. `Default` gives the values of DESIGN.md §2.5.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct SyncSettings {
    /// Index the Trash folder too (off by default, DESIGN.md §10 question 3).
    pub index_trash: bool,
    /// Index the Junk folder too (off by default).
    pub index_spam: bool,
    /// Keep a second connection in IDLE on INBOX (feature flag `notifications`).
    pub idle: bool,
    /// UIDs per batch of the initial full index (200).
    pub index_batch: usize,
    /// Pause between two index batches, to throttle bandwidth (50 ms).
    pub index_throttle: Duration,
    /// Headers fetched by the first sync of a folder before the list is shown (200).
    pub initial_headers: usize,
    /// Headers per back-fill batch after the first screenful (500).
    pub header_batch: usize,
    /// UIDs per `UID FETCH (FLAGS)` chunk on servers without CONDSTORE (1000).
    pub flag_chunk: usize,
    /// IDLE is re-issued after this long (25 min; RFC 2177 allows the server to drop it at 29).
    pub idle_reissue: Duration,
    /// First reconnect delay (1 s), doubled per failure up to `reconnect_max`, jittered.
    pub reconnect_base: Duration,
    /// Longest reconnect delay (5 min).
    pub reconnect_max: Duration,
    /// First retry delay of a failed operation or send (2 s), doubled up to `retry_max`.
    pub retry_base: Duration,
    /// Longest retry delay (5 min).
    pub retry_max: Duration,
    /// Transient (non-offline) failures after which an operation gives up (8).
    pub max_transient_attempts: u32,
    /// Safety net: an op is executed this long after `not_before` even without
    /// `Effect::ExecuteOp` (the UI normally sends it via `Tick`) (10 s).
    pub op_release_grace: Duration,
}

impl Default for SyncSettings {
    fn default() -> Self {
        Self {
            index_trash: false,
            index_spam: false,
            idle: true,
            index_batch: 200,
            index_throttle: Duration::from_millis(50),
            initial_headers: 200,
            header_batch: 500,
            flag_chunk: 1000,
            idle_reissue: Duration::from_secs(25 * 60),
            reconnect_base: Duration::from_secs(1),
            reconnect_max: Duration::from_secs(5 * 60),
            retry_base: Duration::from_secs(2),
            retry_max: Duration::from_secs(5 * 60),
            max_transient_attempts: 8,
            op_release_grace: Duration::from_secs(10),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_design() {
        let s = SyncSettings::default();
        assert!(!s.index_trash && !s.index_spam && s.idle);
        assert_eq!(s.index_batch, 200);
        assert_eq!(s.idle_reissue, Duration::from_secs(1500));
    }
}
