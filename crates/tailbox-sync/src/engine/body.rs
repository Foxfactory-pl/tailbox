//! Body fetch: body cache first, IMAP on a miss.

use super::SyncEngine;
use tailbox_core::{MessageId, ParsedMessage, PortError, PortResult};

impl SyncEngine {
    /// The parsed message `id`: the raw bytes come from the
    /// [`BodyCache`](tailbox_core::BodyCache), else from IMAP (`fetch_raw`, then stored in the
    /// cache), and are parsed with [`tailbox_mime::parse_message`].
    ///
    /// The cache is an optimisation: a failing cache read counts as a miss and a failing
    /// cache write is only logged. IMAP errors are returned as they are; a message that cannot
    /// be parsed is [`PortError::Permanent`].
    pub async fn fetch_body(&self, id: &MessageId) -> PortResult<ParsedMessage> {
        let key = id.clone();
        let cached = match self.body_cache(move |c| c.get(&key)).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "body cache read failed");
                None
            }
        };
        let raw = if let Some(raw) = cached {
            raw
        } else {
            let raw = self.imap.fetch_raw(&id.mailbox, id.uid).await?;
            let (key, bytes) = (id.clone(), raw.clone());
            if let Err(e) = self.body_cache(move |c| c.put(&key, &bytes)).await {
                tracing::warn!(error = %e, "body cache write failed");
            }
            raw
        };
        tailbox_mime::parse_message(&raw)
            .map_err(|e| PortError::Permanent(format!("cannot parse message: {e}")))
    }
}
