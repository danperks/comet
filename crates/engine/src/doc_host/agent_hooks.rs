//! What Zeron's agent tools hang off the doc host.
//!
//! The user-send hook fires on the host as a user-authored message is
//! executed: a `Run` command, a `Steer` minted from something typed (it carries
//! a message id), or a queued row about to drain. Engine-authored prompts (a
//! sleep's wake, an orphaned answer) carry no message id and do not fire it.
//!
//! The delivery hook fires later, as such a message is handed to the agent.

use std::sync::Arc;

use super::{ChatDocHandle, DocHost};

/// A user-authored message reaching a chat this device hosts.
pub(crate) struct UserSend<'a> {
    pub chat_id: &'a str,
    pub text: &'a str,
    /// Epoch millis it was sent: now for a `Run` or `Steer`, the time it was
    /// queued for a queued row (which may wait out a whole turn first).
    pub sent_at_ms: i64,
}

pub(crate) type UserSendHook = Arc<dyn Fn(&UserSend<'_>) + Send + Sync>;

/// A message with an id of its own (a `Run`, a `Steer` minted from something
/// typed, a queued row) being handed to the agent of a chat this device
/// hosts, as it reads at that moment. Unlike [`UserSend`] it does not fire
/// while the message waits in the queue, where it can still be retyped,
/// removed, or cancelled by a Stop. It fires once per attempt: a send that is
/// retried or redelivered fires again under the same `message_id`.
///
/// A prompt of the engine's own (a steer without a message id: a wake, a
/// pushed reply, a note) does not fire it, held for the turn's end or not.
/// Two things that are not the user's still do, because a doc keeps a
/// prompt's text and no author: a message another chat's agent sent with
/// `send_message`, and an engine prompt still held when the engine restarted.
pub(crate) struct UserDelivery<'a> {
    pub chat_id: &'a str,
    /// The transcript entry it becomes.
    pub message_id: &'a str,
    /// What was written, without the list of attached files clients append.
    pub text: &'a str,
    /// The files sent with it: paths on this host, or `pending://` refs.
    pub attachments: &'a [String],
}

pub(crate) type UserDeliveryHook = Arc<dyn Fn(&UserDelivery<'_>) + Send + Sync>;

impl DocHost {
    /// Added at assembly; every hook hears every send.
    pub(crate) fn on_user_send(&self, hook: UserSendHook) {
        super::lock(&self.inner.user_send).push(hook);
    }

    pub(super) fn note_user_send(&self, chat_id: &str, text: &str, sent_at_ms: i64) {
        let hooks = super::lock(&self.inner.user_send).clone();
        let send = UserSend { chat_id, text, sent_at_ms };
        for hook in hooks {
            hook(&send);
        }
    }

    /// Added at assembly; every hook hears every delivery.
    pub(crate) fn on_user_delivery(&self, hook: UserDeliveryHook) {
        super::lock(&self.inner.user_delivery).push(hook);
    }

    /// `prompt` is the message as the agent gets it; `attachments` the files
    /// that ride beside it (a steer names its files only in the prompt).
    pub(super) fn note_user_delivery(
        &self,
        chat_id: &str,
        message_id: &str,
        prompt: &str,
        attachments: &[String],
    ) {
        let hooks = super::lock(&self.inner.user_delivery).clone();
        if hooks.is_empty() {
            return;
        }
        let (text, attachments) = written_and_attached(prompt, attachments);
        let delivery = UserDelivery {
            chat_id,
            message_id,
            text,
            attachments: &attachments,
        };
        for hook in hooks {
            hook(&delivery);
        }
    }

    /// Run `fut` as one of this host's workers, so runtime replacement
    /// (`shutdown_workers`) stops it. `false` when no runtime handle exists
    /// (neither ambient nor captured; see `DocHost::runtime_handle`).
    pub(crate) fn spawn_agent_worker(
        &self,
        fut: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> bool {
        let Some(runtime) = self.runtime_handle() else {
            return false;
        };
        self.spawn_worker_on(&runtime, fut);
        true
    }
}

impl ChatDocHandle {
    /// The queue row a steer waits for the turn's end under: its message id,
    /// or a new id for a prompt of the engine's own, remembered as one so its
    /// delivery is not taken for the user's.
    pub(super) fn held_steer_id(&self, message_id: Option<String>) -> String {
        message_id.unwrap_or_else(|| {
            let id = super::new_id();
            let mut held = super::lock(&self.held_engine_prompts);
            if let Ok(queue) = self.doc.read_queue() {
                held.retain(|row| queue.iter().any(|queued| &queued.id == row));
            }
            held.insert(id.clone());
            id
        })
    }

    pub(super) fn holds_engine_prompt(&self, row_id: &str) -> bool {
        super::lock(&self.held_engine_prompts).contains(row_id)
    }
}

/// Split a prompt into what was written and the files sent with it: the
/// trailer clients append to list them comes off, and the paths it names
/// join `attachments`.
fn written_and_attached<'a>(prompt: &'a str, attachments: &[String]) -> (&'a str, Vec<String>) {
    let marker = format!("\n\n{}\n", super::ATTACHMENT_PROMPT_HEADER);
    let (written, listed) = match prompt.rsplit_once(&marker) {
        Some((written, listed)) if listed.lines().all(|line| line.starts_with("- ")) => {
            (written, listed)
        }
        _ => (prompt, ""),
    };
    let mut files = attachments.to_vec();
    for path in listed.lines().filter_map(|line| line.strip_prefix("- ")) {
        if !files.iter().any(|file| file == path) {
            files.push(path.to_owned());
        }
    }
    // The stand-in clients send for a message that is only files.
    let written = if !files.is_empty() && written.trim() == super::ATTACHMENT_ONLY_PROMPT {
        ""
    } else {
        written
    };
    (written, files)
}

#[cfg(test)]
mod tests {
    use super::written_and_attached;
    use crate::doc_host::{ATTACHMENT_ONLY_PROMPT, ATTACHMENT_PROMPT_HEADER};

    #[test]
    fn a_delivery_separates_what_was_written_from_the_attached_files() {
        let plain = "Ship it\n\n- not a file list";
        assert_eq!(written_and_attached(plain, &[]), (plain, Vec::new()));

        // A run: the list rides both the prompt and the request.
        let run = format!("Look at this\n\n{ATTACHMENT_PROMPT_HEADER}\n- /up/a.png\n- /up/b.pdf");
        let files = vec!["/up/a.png".to_owned(), "/up/b.pdf".to_owned()];
        assert_eq!(written_and_attached(&run, &files), ("Look at this", files.clone()));
        // A steer: only the prompt names them.
        assert_eq!(written_and_attached(&run, &[]), ("Look at this", files.clone()));
        // A queued row: only the row does.
        assert_eq!(
            written_and_attached("Look at this", &files),
            ("Look at this", files.clone())
        );

        let only = format!("{ATTACHMENT_ONLY_PROMPT}\n\n{ATTACHMENT_PROMPT_HEADER}\n- /up/a.png");
        assert_eq!(written_and_attached(&only, &[]), ("", vec!["/up/a.png".to_owned()]));
        // The same words with nothing attached are the user's.
        assert_eq!(
            written_and_attached(ATTACHMENT_ONLY_PROMPT, &[]),
            (ATTACHMENT_ONLY_PROMPT, Vec::new())
        );
    }
}
