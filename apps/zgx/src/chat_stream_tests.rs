//! A streaming reply's frames, fed through the view as the engine sends them.

use super::*;
use zgx_script::testing::TestApp;

fn open_chat() -> (TestApp, Rc<View>) {
    let app = TestApp::new(|runtime| {
        ScriptHost::new(
            runtime,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/activity_fixture.luau"),
        )
    });
    let view = Rc::new(View {
        session: app.host.shared("test.session", Value::Nil),
        messages: app.host.shared("test.messages", Value::Nil),
        draft: app.host.shared("test.draft", Value::Nil),
        rpc: RefCell::default(),
        open: RefCell::default(),
        pending: RefCell::default(),
        subagents: app.host.shared("test.subagents", Value::Nil),
        generation: Cell::new(0),
        snapshot: Cell::new(false),
    });
    CHATS.with(|chats| chats.made("stream-chat", json!({ "id": "stream-chat" })));
    view.open_chat(Some("stream-chat".into()));
    (app, view)
}

fn json_of(state: &Shared) -> Json {
    state.with_untracked(|value| serde_json::from_str(&value.to_json()).unwrap())
}

/// The reply row's text blocks: (id, its words).
fn text_blocks(view: &View) -> Vec<(String, String)> {
    let messages = json_of(&view.messages);
    let reply = messages.as_array().unwrap().iter().find(|m| m["id"] == "a").expect("the reply has a row");
    reply["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["kind"] == "text")
        .map(|b| (b["id"].as_str().unwrap().to_owned(), b["text"].as_str().unwrap().to_owned()))
        .collect()
}

/// A text part the engine wrote empty (an empty text delta folded after a
/// thought, say) whose words then come as appends: its block shows them as
/// they come, not only once the reply settles.
#[test]
fn a_text_part_that_begins_empty_shows_its_words_while_they_stream() {
    let (_app, view) = open_chat();
    let user = json!({ "id": "u", "role": "user", "createdAt": 1000,
        "parts": [{ "id": "p", "kind": "text", "text": "hi" }] });
    let reply = json!({ "id": "a", "role": "assistant", "status": "streaming", "createdAt": 2000, "parts": [
        { "kind": "reasoning", "id": "r0", "text": "Thinking it over." },
        { "kind": "text", "id": "t1", "text": "" },
    ] });
    view.heard_frame(json!({ "reset": [user, reply] }));
    assert!(text_blocks(&view).is_empty(), "an empty text part has no block yet");

    let append = |text: &str, len: usize| {
        json!({ "upsert": [], "remove": [], "append": [{ "entry": "a", "part": "t1", "text": text, "len": len }], "count": 2 })
    };
    view.heard_frame(append("Hello", 5));
    assert_eq!(text_blocks(&view), vec![("t1".to_owned(), "Hello".to_owned())], "its first words make its block");
    let draft = json_of(&view.draft);
    assert_eq!((draft["part"].as_str(), draft["part_text"].as_str()), (Some("t1"), Some("Hello")));

    // More words are the draft's alone (the row isn't rebuilt per word).
    let before = json_of(&view.messages);
    view.heard_frame(append(" there", 11));
    assert_eq!(json_of(&view.messages), before);
    assert_eq!(json_of(&view.draft)["part_text"], "Hello there");
}

/// A pull request the chat's agent names is the one its checkout's watch
/// asks about (`pr_watch_load`): found as the transcript's frames come (a
/// tool's output as a part patch, the reply whole), and the plugins told
/// once, when it's new.
#[test]
fn a_pull_request_the_transcript_names_is_found_as_its_frames_come() {
    use crate::pr_watch_load::{detected, on_change};
    let (_app, view) = open_chat();
    CHATS.with(|chats| chats.views.borrow_mut().push(Rc::downgrade(&view)));
    assert_eq!(crate::chat::open_ids(), ["stream-chat"], "open: watched however quiet");
    let told = Rc::new(Cell::new(0));
    on_change({
        let told = told.clone();
        move || told.set(told.get() + 1)
    });
    let user = json!({ "id": "u", "role": "user", "createdAt": 1000,
        "parts": [{ "id": "p", "kind": "text", "text": "Open a PR like https://github.com/acme/zeron/pull/4" }] });
    let reply = json!({ "id": "a", "role": "assistant", "status": "streaming", "createdAt": 2000, "parts": [
        { "kind": "tool", "id": "c1", "call": { "kind": "shell", "command": "gh pr create" }, "status": "running" },
    ] });
    view.heard_frame(json!({ "reset": [user, reply] }));
    // Yours, quoted: the chat's until its agent names one.
    assert_eq!(detected("stream-chat", Some("acme/zeron")).as_deref(), Some("https://github.com/acme/zeron/pull/4"));
    assert_eq!(told.get(), 1);
    let done = json!({ "kind": "tool", "id": "c1", "call": { "kind": "shell", "command": "gh pr create" }, "status": "done",
        "output": "Creating pull request for zeron/x into main in acme/zeron\n\nhttps://github.com/acme/zeron/pull/90\n" });
    view.heard_frame(json!({ "upsert": [], "remove": [], "append": [], "parts": [{ "entry": "a", "at": 0, "part": done.clone(), "len": 1 }], "count": 2 }));
    assert_eq!(detected("stream-chat", Some("acme/zeron")).as_deref(), Some("https://github.com/acme/zeron/pull/90"));
    assert_eq!(told.get(), 2);
    // The reply finished, sent whole with the same address: nothing new.
    let whole = json!({ "id": "a", "role": "assistant", "status": "done", "createdAt": 2000, "parts": [
        done, { "kind": "text", "id": "t1", "text": "Opened [#90](https://github.com/acme/zeron/pull/90)." },
    ] });
    view.heard_frame(json!({ "upsert": [{ "after": "u", "entry": whole }], "remove": [], "append": [], "count": 2 }));
    assert_eq!(told.get(), 2);
    assert_eq!(detected("stream-chat", Some("other/repo")), None, "another repository's chat: not its pull request");
    // Another chat in the view: the first's is still its own.
    CHATS.with(|chats| chats.made("next-chat", json!({ "id": "next-chat" })));
    view.open_chat(Some("next-chat".into()));
    assert_eq!(told.get(), 3, "a chat opened: which are watched, again");
    assert_eq!(crate::chat::open_ids(), ["next-chat"]);
    assert_eq!(detected("next-chat", None), None);
    assert_eq!(detected("stream-chat", None).as_deref(), Some("https://github.com/acme/zeron/pull/90"));
}
