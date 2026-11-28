//! Forge: Cursor's permanent Opus safety downgrade, as a chat's view shows it.
//!
//! After Cursor's safety notice lands in a chat's transcript the conversation
//! runs on Opus 4.8 for good. The engine pins the model on every dispatch
//! (crates/engine/src/sessions/opus_safety.rs) and says nothing else on the
//! wire: the notice in the transcript is the durable signal
//! (crates/doc/src/model_lock.rs), so the app reads it there, as the GPUI
//! app did (crates/ui/src/state/opus_lock.rs).
//!
//! A chat found locked stays locked for as long as the app runs: a later
//! projection of its transcript cannot unlock the same conversation. Frames
//! are read only for the entries they can have changed: scanning a long
//! transcript on every streaming append would turn a one-time check into
//! permanent work.
//!
//! What the picker shows of it is `session_value`'s (src/chat.rs): the
//! session's model is the fallback whatever the chat's config still says, its
//! name the fallback's, and `forge_opus_locked` set; a config or a message
//! leaving here takes the fallback too (`pinned`).

use std::cell::RefCell;
use std::collections::HashSet;

use serde_json::{Value as Json, json};

/// The notice, the model the chat is kept on and its name: crates/doc's
/// `OPUS_SAFETY_FILTER_NOTICE`, `OPUS_SAFETY_FALLBACK_MODEL_ID` and
/// `OPUS_SAFETY_FALLBACK_MODEL_LABEL` (this app doesn't build with that
/// crate; `the_words_are_the_doc_s` reads them from its source).
pub(crate) const NOTICE: &str = "Claude Opus 5.5 hit a safety filter, and the conversation was automatically switched to Claude Opus 4.8. Start a new conversation to continue with Claude Opus 5.5, or continue this conversation with Claude Opus 4.8.";
pub(crate) const MODEL: &str = "claude-opus-4-8";
pub(crate) const LABEL: &str = "Opus 4.8";

thread_local! {
    /// The chats found locked, by id.
    static LOCKED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

/// Whether `chat` is kept on the fallback.
pub(crate) fn locked(chat: &str) -> bool {
    LOCKED.with(|locked| locked.borrow().contains(chat))
}

/// Whether one entry carries the notice. Only an assistant's words count: a
/// person pasting or discussing the notice must not lock their own chat.
/// Text parts side by side read as one stream (a message imported or split
/// still matches); any other part between them ends it.
pub(crate) fn entry_locks(entry: &Json) -> bool {
    if entry["role"].as_str() != Some("assistant") {
        return false;
    }
    let mut run = String::new();
    for part in entry["parts"].as_array().into_iter().flatten() {
        if part["kind"].as_str() == Some("text") {
            run.push_str(part["text"].as_str().unwrap_or_default());
            if run.contains(NOTICE) {
                return true;
            }
        } else {
            run.clear();
        }
    }
    false
}

/// What a transcript frame can show of the lock, read before the frame is
/// applied (applying takes its entries).
pub(crate) struct Probe {
    /// Entries the frame brings whole (a reset's, an upsert's) carry the
    /// notice.
    found: bool,
    /// Entries the frame grows or patches: read once it's applied.
    changed: Vec<String>,
}

impl Probe {
    /// `frame` as the engine sent it. Nothing is read for a chat already
    /// locked.
    pub(crate) fn of(chat: &str, frame: &Json) -> Self {
        let mut probe = Self { found: false, changed: Vec::new() };
        if locked(chat) {
            return probe;
        }
        let whole = frame["reset"].as_array().into_iter().flatten();
        let upserted = frame["upsert"].as_array().into_iter().flatten().map(|up| &up["entry"]);
        probe.found = whole.chain(upserted).any(entry_locks);
        if !probe.found {
            for key in ["append", "parts"] {
                for change in frame[key].as_array().into_iter().flatten() {
                    if let Some(id) = change["entry"].as_str()
                        && !probe.changed.iter().any(|seen| seen == id)
                    {
                        probe.changed.push(id.to_owned());
                    }
                }
            }
        }
        probe
    }

    /// The frame applied: `entry` is the chat's entry of an id as it now
    /// stands. True when this is what locked the chat (its picker is to be
    /// shown again).
    pub(crate) fn settle<'a>(self, chat: &str, entry: impl Fn(&str) -> Option<&'a Json>) -> bool {
        if locked(chat) {
            return false;
        }
        let found = self.found || self.changed.iter().any(|id| entry(id).is_some_and(entry_locks));
        if found {
            LOCKED.with(|locked| locked.borrow_mut().insert(chat.to_owned()));
        }
        found
    }
}

/// A config leaving here for `chat` (`was`: the chat's own): a locked chat's
/// keeps its agent and takes the fallback, whatever was picked. The
/// transcript owns the lock; a stale config or a pick cannot undo it.
pub(crate) fn pinned(chat: &str, was: &Json, mut config: Json) -> Json {
    if locked(chat) {
        if let Some(harness) = was["harness"].as_str() {
            config["harness"] = json!(harness);
        }
        config["model"] = json!(MODEL);
    }
    config
}

#[cfg(test)]
pub(crate) fn forget(chat: &str) {
    LOCKED.with(|locked| locked.borrow_mut().remove(chat));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(role: &str, parts: Vec<Json>) -> Json {
        json!({ "id": "a1", "role": role, "parts": parts })
    }
    fn words(id: &str, text: &str) -> Json {
        json!({ "id": id, "kind": "text", "text": text })
    }
    fn settle(chat: &str, frame: &Json, entries: &[Json]) -> bool {
        Probe::of(chat, frame).settle(chat, |id| entries.iter().find(|e| e["id"].as_str() == Some(id)))
    }

    /// The constants are crates/doc's, word for word.
    #[test]
    fn the_words_are_the_doc_s() {
        let source = include_str!("../../../crates/doc/src/model_lock.rs");
        for (name, value) in [
            ("OPUS_SAFETY_FILTER_NOTICE", NOTICE),
            ("OPUS_SAFETY_FALLBACK_MODEL_ID", MODEL),
            ("OPUS_SAFETY_FALLBACK_MODEL_LABEL", LABEL),
        ] {
            assert!(source.contains(&format!("pub const {name}: &str = \"{value}\";")), "{name}");
        }
    }

    #[test]
    fn an_assistant_s_notice_locks_even_split_across_text_parts() {
        assert!(entry_locks(&entry("assistant", vec![words("t1", NOTICE)])));
        let (head, tail) = NOTICE.split_at(NOTICE.len() / 2);
        assert!(entry_locks(&entry("assistant", vec![words("t1", head), words("t2", tail)])));
        assert!(entry_locks(&entry("assistant", vec![words("t0", "Before. "), words("t1", head), words("t2", tail)])));
    }

    #[test]
    fn a_person_quoting_the_notice_locks_nothing() {
        assert!(!entry_locks(&entry("user", vec![words("t1", NOTICE)])));
        assert!(!entry_locks(&entry("assistant", vec![words("t1", "All good.")])));
        assert!(!entry_locks(&entry("assistant", vec![])));
    }

    #[test]
    fn another_part_between_the_halves_ends_the_run() {
        let (head, tail) = NOTICE.split_at(NOTICE.len() / 2);
        let tool = json!({ "id": "x1", "kind": "tool", "resolved": true });
        assert!(!entry_locks(&entry("assistant", vec![words("t1", head), tool, words("t2", tail)])));
    }

    #[test]
    fn a_reset_frame_finds_the_notice() {
        let chat = "forge-opus-reset";
        forget(chat);
        assert!(!settle(chat, &json!({ "reset": [entry("assistant", vec![words("t1", "Hello.")])] }), &[]));
        assert!(!locked(chat));
        assert!(settle(chat, &json!({ "reset": [entry("assistant", vec![words("t1", NOTICE)])] }), &[]));
        assert!(locked(chat));
        forget(chat);
    }

    #[test]
    fn the_lock_is_sticky_for_the_chat_and_only_it() {
        let chat = "forge-opus-sticky";
        forget(chat);
        assert!(settle(chat, &json!({ "reset": [entry("assistant", vec![words("t1", NOTICE)])] }), &[]));
        // A later projection cannot unlock the same conversation, and is not
        // news (the picker isn't shown again for it).
        assert!(!settle(chat, &json!({ "reset": [] }), &[]));
        assert!(locked(chat));
        assert!(!locked("forge-opus-another"));
        forget(chat);
    }

    #[test]
    fn a_delta_is_read_only_for_the_entries_it_changed() {
        let chat = "forge-opus-delta";
        forget(chat);
        // An upsert brings its entry whole.
        let up = json!({ "upsert": [{ "after": null, "entry": entry("assistant", vec![words("t1", NOTICE)]) }] });
        assert!(Probe::of(chat, &up).found);
        // Words appended: the entry as it stands once they're in.
        let grown = [entry("assistant", vec![words("t1", NOTICE)])];
        let append = json!({ "append": [{ "entry": "a1", "part": "t1", "text": "4.8." }] });
        let probe = Probe::of(chat, &append);
        assert!(!probe.found);
        assert_eq!(probe.changed, ["a1"]);
        // An entry the frame didn't touch isn't read, notice or not.
        let elsewhere = json!({ "append": [{ "entry": "a2", "part": "t1", "text": "more" }] });
        assert!(!settle(chat, &elsewhere, &grown));
        assert!(settle(chat, &append, &grown));
        // A part patched in.
        forget(chat);
        assert!(settle(chat, &json!({ "parts": [{ "entry": "a1", "at": 0, "part": words("t1", NOTICE) }] }), &grown));
        forget(chat);
    }

    #[test]
    fn a_locked_chat_s_config_keeps_the_fallback() {
        let chat = "forge-opus-pinned";
        forget(chat);
        let was = json!({ "harness": "cursor", "model": "claude-opus-5-5" });
        let picked = json!({ "harness": "codex", "model": "gpt-6", "reasoning": "high" });
        assert_eq!(pinned(chat, &was, picked.clone()), picked);
        assert!(settle(chat, &json!({ "reset": [entry("assistant", vec![words("t1", NOTICE)])] }), &[]));
        // Other picks are dropped: its agent stays, on the fallback.
        assert_eq!(pinned(chat, &was, picked), json!({ "harness": "cursor", "model": MODEL, "reasoning": "high" }));
        forget(chat);
    }
}
