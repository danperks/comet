//! `set_workspace`: point the chat's remembered run config at its new folder.
//!
//! Engine-built turns (a steer that falls back to a new turn, a sleep's wake)
//! reuse the last request, so without this they would keep running in the old
//! folder. The live turn is left alone: it is the one that called the tool.
//! The harness session is not carried over: resume is cwd-scoped, so the next
//! turn in the new folder starts a fresh harness conversation, as it does
//! after upstream's own `setChatCwd`.

use super::{SessionsEngine, lock};

impl SessionsEngine {
    pub(crate) fn retarget_cwd(&self, chat_id: &str, cwd: &str) {
        if let Some(request) = lock(&self.inner.last_requests).get_mut(chat_id) {
            request.cwd = cwd.to_owned();
        }
    }
}
