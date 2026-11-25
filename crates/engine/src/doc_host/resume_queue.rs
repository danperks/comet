//! A queue found at boot is frozen until the user acts, so a crash never
//! fires stale work by itself. A turn the engine cut off with its own
//! shutdown (a deploy, an update) is different: it resumes on boot, and the
//! messages queued behind it were live a moment ago, so they go out as it
//! ends, the way they would have without the restart.

use std::sync::atomic::Ordering;

use super::{DocHost, lock};

impl DocHost {
    /// Thaw `chat_id`'s queue once its resumed turn is under way; the
    /// turn-end drain then sends the next row.
    pub(crate) fn thaw_resumed_queue(&self, chat_id: &str) {
        if let Some(handle) = lock(&self.inner.handles).get(chat_id).cloned() {
            handle.queue_paused.store(false, Ordering::Release);
        }
    }
}
