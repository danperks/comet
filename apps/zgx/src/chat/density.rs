//! Forge (transcript-density): how much of a turn's tool calls and thinking
//! a transcript shows, one of four levels the account keeps (Appearance →
//! Transcript → "Tool calls and thinking"), ported from the GPUI app
//! (crates/ui `density.rs`, `transcript/levels.rs` at `bc422ebff`):
//!
//!   compact      Summary: each turn's work folds into one "Worked for…" line
//!   in-progress  In progress: groups stay closed, the one that ends the
//!                transcript showing the tool running now, else the last
//!   default      Full: groups fold, the latest one open
//!   detailed     Expanded: every group, call and thought open
//!
//! The scripts keep the level themselves (`ui.persist`, so a transcript
//! draws the last known one before the engine is up) and lay it out
//! (ui/ds/forge_density, ds/transcript, ds/activity); Summary is upstream's
//! compact layout (`chat.compact`, `compact_blocks`). Here is what they hear
//! the account through and write it through, and the two things of a reply
//! only the host knows.
//!
//! What the account says, each frame, is the shared state `forge.density`:
//!
//!   { frames, seed, density? }
//!
//! `frames` counts the frames heard (0: none yet, the account's level
//! unknown). `density` is the account's level, absent while it has never
//! written one (or holds one this build doesn't know). `seed`: it holds none
//! and its replica has heard from the server, so this device's level is what
//! it starts with, said once a connection (the scripts answer with `set`
//! when theirs isn't the default).
//!
//!   forge.density.set key     the account's level from now (`SetDensity`);
//!                             its answer is the level it holds. Refused for
//!                             a key that isn't one of the four, and to a
//!                             template in preview.
//!
//! Of a reply:
//!
//!   chat.forge_last_group id  a long settled reply's last group of tools,
//!                             its blocks being the host's (`set_aside`):
//!                             `{ id, trailing }`, `trailing` when nothing
//!                             follows it in the reply; nil with none.
//!   a block's `forge_shown`   the call a closed group shows under its line
//!                             (In progress), when it isn't the group's last:
//!                             the latest one still running.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use serde_json::{Value as Json, json};
use zeron_proto::density::{DensitySettings, is_density_key, methods};
use zgx_script::{ScriptHost, Shared, Value};

use crate::engine::{
    self,
    rpc::{Rpc, Watch},
};

#[derive(Default)]
struct Account {
    /// Each window's copy of `forge.density`.
    shared: RefCell<Vec<Shared>>,
    /// The last frame, as the scripts are told it.
    told: RefCell<Told>,
    /// This connection has said `seed` already.
    seeded: Cell<bool>,
    watch: RefCell<Option<Watch>>,
    listening: Cell<bool>,
}

/// A frame as the scripts hear it.
#[derive(Clone, Default, PartialEq, Debug)]
struct Told {
    frames: u64,
    seed: bool,
    density: Option<String>,
}

thread_local! {
    static ACCOUNT: Rc<Account> = Rc::new(Account::default());
}

pub(super) fn install(host: &ScriptHost) {
    let a = ACCOUNT.with(Rc::clone);
    a.shared.borrow_mut().push(host.shared("forge.density", told_value(&a.told.borrow())));
    if !a.listening.replace(true) {
        let weak = Rc::downgrade(&a);
        engine::get().on_connect(move |rpc| {
            if let Some(a) = weak.upgrade() {
                a.connected(rpc);
            }
        });
    }
    host.async_action("forge.density.set", |arg| {
        // (A preview's saves are held: nor does it write the account's.)
        let refused = crate::plugins::preview::refuse("forge.density.set");
        let key = key_of(&arg);
        async move {
            refused?;
            let key = key.ok_or_else(|| "failed".to_owned())?;
            let reply = engine::get().call_soon(methods::SET_DENSITY, json!({ "density": key })).await?;
            Ok(reply["density"].as_str().map_or(Value::Nil, Value::from))
        }
    });
    host.function("chat.forge_last_group", |id| match &id {
        Value::Str(id) => super::aside_of(id).and_then(|aside| last_group(&aside.blocks)).unwrap_or(Value::Nil),
        _ => Value::Nil,
    });
}

impl Account {
    fn connected(self: &Rc<Self>, rpc: &Rpc) {
        self.seeded.set(false);
        let weak = Rc::downgrade(self);
        let watch = rpc.watch(methods::WATCH_DENSITY, json!({}), move |item| {
            if let Some(a) = weak.upgrade() {
                a.heard(&item);
            }
        });
        *self.watch.borrow_mut() = Some(watch);
    }

    fn heard(&self, frame: &Json) {
        let told = heard(frame, self.told.borrow().frames, self.seeded.get());
        if told.seed {
            self.seeded.set(true);
        }
        let now = told_value(&told);
        *self.told.borrow_mut() = told;
        for shared in self.shared.borrow().iter() {
            shared.set(now.clone());
        }
    }
}

/// A frame heard, as the scripts are told it. An account holding no level,
/// its replica having heard from the server, is seeded with this device's:
/// said once a connection (`seeded`: it has been).
fn heard(frame: &Json, frames: u64, seeded: bool) -> Told {
    let frame: DensitySettings = serde_json::from_value(frame.clone()).unwrap_or_default();
    let density = frame.key().map(str::to_owned);
    Told { frames: frames + 1, seed: density.is_none() && frame.ready && !seeded, density }
}

/// The level a `set` names (the key itself, or `{ density }`), if it is one
/// of the four.
fn key_of(arg: &Value) -> Option<String> {
    let key = match arg {
        Value::Str(key) => key.to_string(),
        other => match other.field("density") {
            Some(Value::Str(key)) => key.to_string(),
            _ => return None,
        },
    };
    is_density_key(&key).then_some(key)
}

fn told_value(told: &Told) -> Value {
    let mut fields = vec![("frames", Value::Num(told.frames as f64)), ("seed", Value::Bool(told.seed))];
    if let Some(density) = &told.density {
        fields.push(("density", Value::from(density.as_str())));
    }
    Value::record(fields)
}

/// A reply's last group of tools among its `blocks`, and whether it ends
/// them (`chat.forge_last_group`): what Full keeps open and In progress
/// shows a line under, for a reply whose blocks the scripts don't hold.
fn last_group(blocks: &[Value]) -> Option<Value> {
    let is_group = |b: &Value| matches!(b.field("kind"), Some(Value::Str(kind)) if &**kind == "tools");
    let at = blocks.iter().rposition(is_group)?;
    let id = blocks[at].field("id").cloned()?;
    Some(Value::record([("id", id), ("trailing", Value::Bool(at + 1 == blocks.len()))]))
}

/// The call a closed group shows under its line (In progress), when it
/// isn't the group's last part, which is what the scripts show unasked: the
/// latest call still running (the GPUI app's `shown_tool`: "the latest
/// unresolved one, else the last one that ran"). Running is a call the
/// engine says isn't resolved (`resolved: false`; one that doesn't say is
/// taken as done), and a thought only as the part being written (`writing`:
/// the group's last part is the reply's, still written), which is the last.
/// `group`: a tool group's parts, in order (`blocks_of`, and
/// `live_group_block`, which must make the same block).
pub(super) fn shown<T: std::borrow::Borrow<Json>>(group: &[T], writing: bool) -> Option<(&'static str, Value)> {
    let last = group.last()?.borrow();
    if writing && last["kind"].as_str() == Some("reasoning") {
        return None;
    }
    let running = |p: &Json| p["kind"].as_str() == Some("tool") && p["resolved"].as_bool() == Some(false);
    let at = group.iter().rposition(|p| running(p.borrow()))?;
    if at + 1 == group.len() {
        return None;
    }
    group[at].borrow()["id"].as_str().map(|id| ("forge_shown", Value::from(id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(density: Option<&str>, ready: bool) -> Json {
        match density {
            Some(density) => json!({ "density": density, "ready": ready }),
            None => json!({ "ready": ready }),
        }
    }

    fn text(value: Option<&Value>) -> Option<String> {
        match value {
            Some(Value::Str(s)) => Some(s.to_string()),
            _ => None,
        }
    }

    #[test]
    fn a_frame_tells_the_account_s_level() {
        let told = heard(&frame(Some("detailed"), true), 4, false);
        assert_eq!(told, Told { frames: 5, seed: false, density: Some("detailed".into()) });
        let value = told_value(&told);
        assert_eq!(value.field("frames").map(|v| v.to_json()).as_deref(), Some("5"));
        assert_eq!(text(value.field("density")).as_deref(), Some("detailed"));
        assert!(!value.field("seed").is_some_and(Value::truthy));
        // Each of the four, by the account's own keys.
        for key in zeron_proto::density::DENSITY_KEYS {
            assert_eq!(heard(&frame(Some(key), false), 0, false).density.as_deref(), Some(key));
        }
    }

    #[test]
    fn an_empty_account_is_seeded_once_a_connection_once_its_replica_has_heard() {
        // Not yet heard from the server: nothing to seed, nothing to apply.
        let told = heard(&frame(None, false), 0, false);
        assert_eq!(told, Told { frames: 1, seed: false, density: None });
        assert!(told_value(&told).field("density").is_none());
        let told = heard(&frame(None, true), told.frames, false);
        assert_eq!(told, Told { frames: 2, seed: true, density: None });
        // Said already: not again, until the next connection.
        assert!(!heard(&frame(None, true), told.frames, true).seed);
        let account = Account::default();
        account.heard(&frame(None, true));
        assert!(account.told.borrow().seed);
        account.heard(&frame(None, true));
        assert!(!account.told.borrow().seed);
        assert_eq!(account.told.borrow().frames, 2);
        // An account that holds one is never seeded.
        assert!(!heard(&frame(Some("compact"), true), 0, false).seed);
    }

    #[test]
    fn a_level_this_build_cannot_read_is_none() {
        for junk in [json!({ "density": "verbose", "ready": true }), json!({ "density": 3, "ready": true }), json!("nope")] {
            let told = heard(&junk, 0, true);
            assert_eq!(told.density, None);
            assert!(!told.seed);
        }
        // (The engine stores only the four: one this build can't read is a
        // newer build's, and reads as an account holding none, as it did in
        // the GPUI app.)
        assert!(heard(&json!({ "density": "verbose", "ready": true }), 0, false).seed);
    }

    #[test]
    fn set_takes_one_of_the_four_levels() {
        for key in zeron_proto::density::DENSITY_KEYS {
            assert_eq!(key_of(&Value::from(key)).as_deref(), Some(key));
            assert_eq!(key_of(&Value::record([("density", Value::from(key))])).as_deref(), Some(key));
        }
        assert_eq!(key_of(&Value::from("verbose")), None);
        assert_eq!(key_of(&Value::from("Compact")), None);
        assert_eq!(key_of(&Value::Nil), None);
        assert_eq!(key_of(&Value::record([("density", Value::Bool(true))])), None);
    }

    #[test]
    fn a_preview_is_refused_the_write() {
        assert!(crate::plugins::preview::blocked("forge.density.set"));
    }

    fn block(id: &str, kind: &str) -> Value {
        Value::record([("id", Value::from(id)), ("kind", Value::from(kind))])
    }

    #[test]
    fn a_reply_s_last_group_and_whether_it_ends_the_reply() {
        let said = |blocks: &[Value]| {
            last_group(blocks).map(|g| (text(g.field("id")).unwrap(), g.field("trailing").is_some_and(Value::truthy)))
        };
        let blocks = [block("p1", "text"), block("g:a", "tools"), block("p2", "text"), block("g:b", "tools"), block("p3", "text")];
        assert_eq!(said(&blocks), Some(("g:b".into(), false)));
        assert_eq!(said(&blocks[..4]), Some(("g:b".into(), true)));
        assert_eq!(said(&blocks[..3]), Some(("g:a".into(), false)));
        // A reply's whole work folded (compact's) isn't a group of its own.
        assert_eq!(said(&[block("p1", "text"), block("work", "work")]), None);
        assert_eq!(said(&[]), None);
    }

    #[test]
    fn a_long_settled_reply_says_its_last_group_from_the_blocks_set_aside() {
        let parts: Vec<Json> = (0..80)
            .flat_map(|i| {
                [
                    json!({ "kind": "text", "id": format!("p{i}"), "text": format!("Step {i}.") }),
                    json!({ "kind": "tool", "id": format!("t{i}"), "resolved": true, "call": { "kind": "exec", "command": "ls" } }),
                ]
            })
            .collect();
        let entry = json!({ "id": "a1", "role": "assistant", "status": "complete", "createdAt": 0, "parts": parts });
        let (row, held) = super::super::built_as_shown(&entry, None);
        let row = row.unwrap();
        assert!(row.field("runs").is_some(), "its blocks are set aside");
        assert!(row.field("blocks").is_none());
        // (As `chat.forge_last_group` reads them, while the row is held.)
        let aside = super::super::aside_of("a1").unwrap();
        let last = last_group(&aside.blocks).unwrap();
        drop(held);
        assert_eq!(text(last.field("id")).as_deref(), Some("g:t79"));
        assert!(last.field("trailing").is_some_and(Value::truthy));
    }

    fn tool(id: &str, resolved: bool) -> Json {
        json!({ "kind": "tool", "id": id, "resolved": resolved, "call": { "kind": "exec", "command": "ls" } })
    }

    #[test]
    fn a_closed_group_shows_its_latest_running_call_else_its_last() {
        let said = |group: &[Json], writing: bool| {
            shown(group, writing).map(|(field, id)| {
                assert_eq!(field, "forge_shown");
                text(Some(&id)).unwrap()
            })
        };
        let named = |group: &[Json]| said(group, false);
        // The last is what the scripts show unasked: nothing to say.
        assert_eq!(named(&[tool("a", true), tool("b", true)]), None);
        assert_eq!(named(&[tool("a", true), tool("b", false)]), None);
        assert_eq!(named(&[tool("a", false), tool("b", false)]), None);
        // Calls made together, the later one done first: the one still running.
        assert_eq!(named(&[tool("a", false), tool("b", true)]).as_deref(), Some("a"));
        assert_eq!(named(&[tool("a", false), tool("b", false), tool("c", true)]).as_deref(), Some("b"));
        // A thought after it isn't running unless it's being written.
        let thought = json!({ "kind": "reasoning", "id": "r", "text": "Hm." });
        assert_eq!(named(&[tool("a", false), thought.clone()]).as_deref(), Some("a"));
        assert_eq!(said(&[tool("a", false), thought.clone()], true), None);
        assert_eq!(named(&[tool("a", true), thought]), None);
        // (Written or not, a call that is the last says nothing; one before it does.)
        assert_eq!(said(&[tool("a", false), tool("b", true)], true).as_deref(), Some("a"));
        // An older doc's calls say nothing of it: the last.
        let bare = |id: &str| json!({ "kind": "tool", "id": id, "call": { "kind": "exec", "command": "ls" } });
        assert_eq!(named(&[bare("a"), bare("b")]), None);
        assert_eq!(named(&[bare("a"), tool("b", true)]), None);
        assert_eq!(named(&[]), None);
    }

    /// The block itself carries it (`blocks_of`), and only then.
    #[test]
    fn a_group_s_block_names_the_call_it_shows_when_it_is_not_its_last() {
        let entry = |parts: Vec<Json>| json!({ "id": "a1", "role": "assistant", "status": "streaming", "createdAt": 0, "parts": parts });
        let group = |entry: &Json| {
            let row = super::super::built_entry(entry, "doc", None, None).unwrap();
            row.field("blocks").unwrap().list()[0].clone()
        };
        let together = group(&entry(vec![tool("a", false), tool("b", true)]));
        assert_eq!(text(together.field("forge_shown")).as_deref(), Some("a"));
        let in_turn = group(&entry(vec![tool("a", true), tool("b", false)]));
        assert!(in_turn.field("forge_shown").is_none());
    }
}
