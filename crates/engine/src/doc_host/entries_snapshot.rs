//! Read a chat's transcript without opening it: the live handle when one is
//! cached, else the stored snapshot plus any committed-but-unacked updates.
//! No handle is created, no sync starts and no cutover runs, so a scan over
//! every chat a device hosts costs only the reads.

use super::{DocHost, lock};
use crate::EngineError;
use zeron_doc::{SessionDoc, SessionMessageEntry};

impl DocHost {
    /// `None` when this device holds nothing for the chat.
    pub(crate) fn read_entries_snapshot(
        &self,
        chat_id: &str,
    ) -> Result<Option<Vec<SessionMessageEntry>>, EngineError> {
        if let Some(handle) = lock(&self.inner.handles).get(chat_id).cloned() {
            return handle.doc().read_entries().map(Some).map_err(Into::into);
        }
        let Some((bytes, _cursor, epoch)) = self.inner.store.load_snapshot_with_cursor(chat_id)?
        else {
            return Ok(None);
        };
        let raw = loro::LoroDoc::new();
        if !bytes.is_empty() {
            raw.import(&bytes)
                .map_err(|e| EngineError::Other(format!("snapshot import failed: {e}")))?;
        }
        if epoch >= crate::chat2_host::CHAT2_DOC_EPOCH {
            for (_, update) in self.inner.store.pending_chat_updates(chat_id)? {
                raw.import(&update)
                    .map_err(|e| EngineError::Other(format!("update import failed: {e}")))?;
            }
        }
        SessionDoc::from_doc(raw)
            .read_entries()
            .map(Some)
            .map_err(Into::into)
    }
}
