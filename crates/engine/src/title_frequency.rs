//! How often automatic chat titles are refreshed (Settings → General → Thread
//! naming). Upstream titles a chat once; this adds re-titling every turn or
//! every few turns as the conversation moves on.
//!
//! Per-device like the rest of the title preferences (`harness-prefs.json`).
//! A child of `registry` so it can read and persist those prefs directly.
//!
//! A re-title only ever replaces a title the titler wrote itself: every
//! automatic title is recorded in a ledger (`auto-titles.json` beside the
//! prefs), and a chat whose current title isn't the one recorded was named by
//! a person, whose rename always wins.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use serde::{Deserialize, Serialize};
use zeron_proto::Chat;
use zeron_rpc::{RpcError, RpcReply, parse_params};

use super::HarnessRegistry;

/// Ledger entries kept per device; the oldest chats fall off first.
const LEDGER_CAP: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TitleFrequency {
    /// After every completed turn.
    EveryTurn,
    /// After every [`TitleFrequency::FEW_TURNS`]th completed turn.
    EveryFewTurns,
    /// Only the first title (upstream's behaviour).
    #[default]
    NewChat,
}

impl TitleFrequency {
    pub const ALL: [Self; 3] = [Self::EveryTurn, Self::EveryFewTurns, Self::NewChat];
    pub const FEW_TURNS: u32 = 3;

    pub fn label(self) -> &'static str {
        match self {
            Self::EveryTurn => "Every turn",
            Self::EveryFewTurns => "Every few turns",
            Self::NewChat => "New chats only",
        }
    }

    /// Completed turns between re-titles; `None` never re-titles.
    fn interval(self) -> Option<u32> {
        match self {
            Self::EveryTurn => Some(1),
            Self::EveryFewTurns => Some(Self::FEW_TURNS),
            Self::NewChat => None,
        }
    }
}

pub mod methods {
    /// `{}` → `{ frequency }` for this device (relay-forwardable).
    pub const GET_TITLE_FREQUENCY: &str = "GetTitleFrequency";
    /// `{ frequency }` → `{ frequency }` (relay-forwardable).
    pub const SET_TITLE_FREQUENCY: &str = "SetTitleFrequency";
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TitleFrequencyParams {
    pub frequency: TitleFrequency,
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::GET_TITLE_FREQUENCY | methods::SET_TITLE_FREQUENCY
    )
}

pub fn forwardable(method: &str) -> bool {
    handles(method)
}

pub fn handle_rpc(
    registry: &HarnessRegistry,
    method: &str,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    if method == methods::SET_TITLE_FREQUENCY {
        let p: TitleFrequencyParams = parse_params(params)?;
        registry.set_title_frequency(p.frequency);
    } else if method != methods::GET_TITLE_FREQUENCY {
        return Err(RpcError::UnknownMethod(method.to_owned()));
    }
    RpcReply::value(&TitleFrequencyParams {
        frequency: registry.title_frequency(),
    })
}

/// In-memory turn counts plus the loaded ledgers, keyed by prefs location so
/// engines sharing a process keep their own.
#[derive(Default)]
struct Retitles {
    /// Completed turns since each chat was last titled.
    turns: HashMap<String, u32>,
    ledgers: HashMap<PathBuf, Vec<(String, String)>>,
}

fn retitles() -> MutexGuard<'static, Retitles> {
    static STATE: OnceLock<Mutex<Retitles>> = OnceLock::new();
    STATE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

impl HarnessRegistry {
    pub fn title_frequency(&self) -> TitleFrequency {
        self.prefs().title_frequency
    }

    pub fn set_title_frequency(&self, frequency: TitleFrequency) {
        self.prefs().title_frequency = frequency;
        self.persist_prefs();
    }

    fn ledger_path(&self) -> Option<PathBuf> {
        let prefs = self
            .prefs_path
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Some(prefs.as_ref()?.with_file_name("auto-titles.json"))
    }

    /// The ledger for this registry, read from disk on first use. Registries
    /// with no prefs file (tests) keep theirs in memory only.
    fn with_ledger<T>(&self, f: impl FnOnce(&mut Vec<(String, String)>) -> T) -> T {
        let path = self.ledger_path();
        let mut state = retitles();
        let ledger = state
            .ledgers
            .entry(path.clone().unwrap_or_default())
            .or_insert_with(|| {
                path.and_then(|p| std::fs::read_to_string(p).ok())
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or_default()
            });
        f(ledger)
    }

    /// A turn of `chat_id` completed; counts toward its next re-title.
    pub fn note_completed_turn(&self, chat_id: &str) {
        let mut state = retitles();
        let turns = state.turns.entry(chat_id.to_string()).or_insert(0);
        *turns = turns.saturating_add(1);
    }

    /// The title a fresh one should replace, when the titled `chat` is due
    /// one now. Consumes the turns counted toward it, so the dispatch-time
    /// titling call that follows a completed turn doesn't re-title again.
    pub fn retitle_due(&self, chat: &Chat) -> Option<String> {
        let interval = self.title_frequency().interval()?;
        let title = chat.title.as_deref().filter(|t| !t.trim().is_empty())?;
        let ours = self.with_ledger(|ledger| {
            ledger
                .iter()
                .rev()
                .find(|(id, _)| *id == chat.id)
                .is_some_and(|(_, auto)| auto == title)
        });
        let mut state = retitles();
        let turns = state.turns.entry(chat.id.clone()).or_insert(0);
        if !ours || *turns < interval {
            return None;
        }
        *turns = 0;
        Some(title.to_string())
    }

    /// Record a title the titler just wrote, so a later re-title knows it
    /// isn't replacing a person's rename.
    pub fn note_auto_title(&self, chat_id: &str, title: &str) {
        retitles().turns.insert(chat_id.to_string(), 0);
        let path = self.ledger_path();
        let json = self.with_ledger(|ledger| {
            ledger.retain(|(id, _)| id != chat_id);
            ledger.push((chat_id.to_string(), title.to_string()));
            if ledger.len() > LEDGER_CAP {
                ledger.drain(..ledger.len() - LEDGER_CAP);
            }
            serde_json::to_string(ledger).ok()
        });
        if let (Some(path), Some(json)) = (path, json) {
            let tmp = path.with_extension("json.tmp");
            if let Err(err) = std::fs::write(&tmp, json).and_then(|()| std::fs::rename(&tmp, &path))
            {
                tracing::warn!(error = %err, "auto-title ledger save failed");
            }
        }
    }
}

/// What a re-title asks the model to name: the conversation's current title
/// and where it has gone since, rather than the latest message alone (a bare
/// "yes, do that" names nothing).
pub fn retitle_request(title: &str, prompt: &str) -> String {
    format!("Current title: {title}\n\nLatest request: {prompt}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(id: &str, title: Option<&str>) -> Chat {
        let mut chat: Chat = serde_json::from_value(serde_json::json!({
            "id": id,
            "deviceId": "d",
            "archived": false,
            "createdAt": "2026-09-26T00:00:00Z",
        }))
        .expect("minimal chat");
        chat.title = title.map(str::to_string);
        chat
    }

    #[test]
    fn frequency_persists_and_defaults_to_new_chats_only() {
        let dir = tempfile::tempdir().unwrap();
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        assert_eq!(registry.title_frequency(), TitleFrequency::NewChat);
        registry.set_title_frequency(TitleFrequency::EveryFewTurns);
        let reloaded = HarnessRegistry::new();
        reloaded.load_prefs(dir.path());
        assert_eq!(reloaded.title_frequency(), TitleFrequency::EveryFewTurns);
    }

    #[test]
    fn every_few_turns_waits_for_its_interval_and_consumes_it() {
        let dir = tempfile::tempdir().unwrap();
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        registry.set_title_frequency(TitleFrequency::EveryFewTurns);
        let id = "chat-few-turns";
        registry.note_auto_title(id, "Auto");
        let titled = chat(id, Some("Auto"));
        for _ in 1..TitleFrequency::FEW_TURNS {
            registry.note_completed_turn(id);
            assert_eq!(registry.retitle_due(&titled), None);
        }
        registry.note_completed_turn(id);
        assert_eq!(registry.retitle_due(&titled).as_deref(), Some("Auto"));
        // The dispatch-time call right after doesn't fire again.
        assert_eq!(registry.retitle_due(&titled), None);
    }

    #[test]
    fn a_person_rename_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        registry.set_title_frequency(TitleFrequency::EveryTurn);
        let id = "chat-renamed";
        registry.note_auto_title(id, "Auto");
        registry.note_completed_turn(id);
        assert_eq!(registry.retitle_due(&chat(id, Some("Mine"))), None);
        // Untitled chats are the first-title path, not a re-title.
        assert_eq!(registry.retitle_due(&chat(id, None)), None);
        // And a title from before this device ever titled it is left alone.
        registry.note_completed_turn("chat-unknown");
        let imported = chat("chat-unknown", Some("Imported"));
        assert_eq!(registry.retitle_due(&imported), None);
    }

    #[test]
    fn the_ledger_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        registry.note_auto_title("chat-ledger", "Auto");
        let text = std::fs::read_to_string(dir.path().join("auto-titles.json")).unwrap();
        let ledger: Vec<(String, String)> = serde_json::from_str(&text).unwrap();
        assert_eq!(ledger, vec![("chat-ledger".into(), "Auto".into())]);
    }

    #[test]
    fn new_chats_only_never_retitles() {
        let registry = HarnessRegistry::new();
        let id = "chat-new-only";
        registry.note_auto_title(id, "Auto");
        registry.note_completed_turn(id);
        assert_eq!(registry.retitle_due(&chat(id, Some("Auto"))), None);
    }

    #[test]
    fn get_and_set_answer_with_the_saved_frequency() {
        let registry = HarnessRegistry::new();
        assert!(handles(methods::SET_TITLE_FREQUENCY));
        let reply = handle_rpc(
            &registry,
            methods::SET_TITLE_FREQUENCY,
            serde_json::json!({ "frequency": "everyTurn" }),
        );
        assert!(reply.is_ok());
        assert_eq!(registry.title_frequency(), TitleFrequency::EveryTurn);
        assert!(
            handle_rpc(
                &registry,
                methods::GET_TITLE_FREQUENCY,
                serde_json::json!({})
            )
            .is_ok()
        );
    }
}
