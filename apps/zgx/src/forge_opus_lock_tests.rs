//! Forge: the Opus lock through a chat's view (src/forge_opus_lock.rs), as
//! the GPUI app's `a_locked_chat_shows_and_keeps_opus_4_8` and
//! `the_lock_is_sticky_for_the_selected_chat` stated it.

use super::{CHATS, Open, View, draft_value, text};
use crate::forge_opus_lock::{LABEL, MODEL, NOTICE, forget, locked, pinned};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use zgx_script::{ScriptHost, Value, testing::TestApp};

#[test]
fn a_locked_chat_shows_and_keeps_opus_4_8() {
    let app = TestApp::new(|runtime| ScriptHost::inline(runtime, "app", "return ui.text { \"x\" }"));
    let chat = "forge-opus-view";
    forget(chat);
    let config = json!({ "harness": "cursor", "model": "claude-opus-5-5" });
    CHATS.with(|chats| chats.chats.borrow_mut().insert(chat.into(), json!({ "id": chat, "deviceId": "mac", "config": config })));
    let view = Rc::new(View {
        session: app.host.shared("t.session", Value::Nil),
        messages: app.host.shared("t.messages", Value::List(Rc::from([]))),
        subagents: app.host.shared("t.subagents", Value::List(Rc::from([]))),
        draft: app.host.shared("t.draft", draft_value("", "")),
        rpc: RefCell::default(),
        open: RefCell::new(Some(Open { id: chat.into(), ..Open::default() })),
        pending: RefCell::default(),
        generation: Cell::new(0),
        snapshot: Cell::new(false),
    });
    let said = |field: &str| view.session.signal().with_untracked(|s| s.field(field).map(text));
    let is_locked = || view.session.signal().with_untracked(|s| s.field("forge_opus_locked").is_some_and(Value::truthy));

    // A reply being written, nothing of the notice yet: the chat's own model.
    let prompt = json!({ "id": "u1", "role": "user", "parts": [{ "id": "u1p", "kind": "text", "text": NOTICE }], "createdAt": 1_762_000_000_000_i64 });
    let (head, tail) = NOTICE.split_at(NOTICE.len() / 2);
    let writing = json!({ "id": "a1", "role": "assistant", "status": "streaming", "createdAt": 1_762_000_000_000_i64, "parts": [{ "id": "t1", "kind": "text", "text": head }] });
    view.heard_frame(json!({ "reset": [prompt, writing], "count": 2 }));
    assert_eq!(said("model").as_deref(), Some("cursor/claude-opus-5-5"), "a person quoting the notice locks nothing");
    assert!(!is_locked() && !locked(chat));

    // The rest of the notice arrives as words appended (a frame that changes
    // no rows): the picker is shown again, on the fallback.
    view.heard_frame(json!({ "append": [{ "entry": "a1", "part": "t1", "text": tail, "len": NOTICE.len() }], "count": 2 }));
    assert!(locked(chat));
    assert!(is_locked(), "the session says it is locked");
    assert_eq!(said("model").as_deref(), Some(format!("cursor/{MODEL}").as_str()), "a stale config cannot restore the model");
    assert_eq!(said("model_label").as_deref(), Some(LABEL));

    // Other picks are dropped on their way out.
    let picked = pinned(chat, &config, json!({ "harness": "cursor", "model": "claude-opus-5-5" }));
    assert_eq!(picked["model"], MODEL);

    // A later projection cannot unlock the same conversation.
    view.heard_frame(json!({ "reset": [], "count": 0 }));
    assert!(is_locked());
    assert_eq!(said("model").as_deref(), Some(format!("cursor/{MODEL}").as_str()));

    CHATS.with(|chats| chats.chats.borrow_mut().remove(chat));
    forget(chat);
}
