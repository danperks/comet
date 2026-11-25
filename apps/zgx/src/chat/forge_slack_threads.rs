//! The Slack threads a chat links to, for the Links pill over its composer
//! and the list it opens (ui/screens/chat/forge_pills.luau), and what the
//! engine says of one. The
//! Forge patch `slack-pills`, ported from the GPUI app (crates/ui
//! `slack_pills.rs`, and `link_unfurl.rs`'s `slack_preview_for`, at
//! `bc422ebff`).
//!
//! A thread is found by its message permalink in the transcript's words
//! (your prompts and the agent's replies; never its thinking or a tool's
//! output), newest mention first: linked again, a thread is the newest. A
//! reply's link and its parent's are one thread, named by the address it
//! was last linked with. The newest [`MOST_THREADS`] are kept.
//!
//! What scripts see, per window:
//!   `forge.slack_threads`  the open chat's threads: { id, urls }, nil with
//!                          no chat open. `urls` are all that are kept,
//!                          newest mention first, each the address to open.
//! Calls:
//!   forge.slack.unfurl(url) → { channel?, message? }, or nil when there's
//!                          nothing to say of it. `channel` is as Slack
//!                          writes it (`#name`), `message` the thread's first
//!                          message (`Author: its first line`). Read by the
//!                          engine through a Slack MCP server you connected
//!                          (`UnfurlSlackLink`); with none it fails, and the
//!                          thread keeps its plain name. Kept by thread, so a
//!                          thread is asked about once. Refused to a template
//!                          in preview.
//!
//! A settled entry keeps no JSON (`Entry`), so a chat's threads are read
//! from its frames as they come ([`note_frame`]) and kept for as long as the
//! app runs: a chat opened again down to its newest few entries still has
//! the threads found before. Frames are read in the transcript's order (a
//! reset's entries oldest first, then what's upserted and patched), each
//! thread they link to becoming the newest: so the transcript whole puts
//! its threads in its order, with those found before and no longer in it
//! older than all of them.

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use serde_json::Value as Json;
use zeron_proto::slack_link::{SlackLinkPreview, UnfurlSlackLinkParams, methods::UNFURL_SLACK_LINK, parse_slack_permalink};
use zgx_script::{ScriptHost, Shared, Value};

use super::{View, text};
use crate::engine;

/// How many threads are kept of one chat: its newest (the oldest goes for
/// one more).
const MOST_THREADS: usize = 32;
/// How many chats' are kept (those opened this run).
const MOST_CHATS: usize = 512;
/// How many threads' answers are kept.
const MOST_ANSWERS: usize = 256;
/// A thread the engine had nothing to say of is asked about again after
/// this long (a Slack server connected since), and only when the UI asks.
const ASK_AGAIN: Duration = Duration::from_secs(5 * 60);
/// A tooltip's worth of a thread's first message.
const MESSAGE_CHARS: usize = 240;

/// A thread: its workspace, its channel and its parent message.
type Key = (String, String, String);

fn key_of(url: &str) -> Option<Key> {
    let link = parse_slack_permalink(url)?;
    let parent = link.lookup_ts().to_owned();
    Some((link.host, link.channel_id, parent))
}

/// `http(s)://` runs in prose, Markdown links (`[t](url)`, `<url>`) and
/// Slack's own `<url|label>`, without trailing sentence punctuation.
fn urls_in(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices("http")
        .map(move |(start, _)| &text[start..])
        .filter(|rest| rest.starts_with("https://") || rest.starts_with("http://"))
        .map(|rest| {
            let end = rest.find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '>' | '<' | '|' | '"' | '\'' | '`')).unwrap_or(rest.len());
            rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?'])
        })
}

/// The distinct threads a chat's words link to, oldest mention first.
#[derive(Debug, Default)]
struct Threads(Vec<(Key, String)>);

impl Threads {
    /// A mention read, in the transcript's order: its thread is the newest
    /// (one known moves there, by the address it's linked with now), the
    /// oldest going when there are too many.
    fn add(&mut self, key: Key, url: String) {
        if let Some(at) = self.0.iter().position(|(known, _)| *known == key) {
            self.0.remove(at);
        } else if self.0.len() >= MOST_THREADS {
            self.0.remove(0);
        }
        self.0.push((key, url));
    }

    fn note(&mut self, text: &str) {
        // (Most words link to nothing of Slack's: not searched for addresses.)
        if !text.contains("slack.com/archives/") {
            return;
        }
        for url in urls_in(text) {
            if let Some(key) = key_of(url) {
                self.add(key, url.to_owned());
            }
        }
    }

    /// A transcript entry read: its words, in order.
    fn note_entry(&mut self, entry: &Json) {
        for part in entry["parts"].as_array().into_iter().flatten() {
            self.note_part(part);
        }
    }

    fn note_part(&mut self, part: &Json) {
        if part["kind"].as_str() == Some("text")
            && let Some(text) = part["text"].as_str()
        {
            self.note(text);
        }
    }

    /// The threads as they're listed: newest mention first.
    fn shown(&self) -> Vec<String> {
        self.0.iter().rev().map(|(_, url)| url.clone()).collect()
    }
}

/// What the engine says of a thread, as its row in the list reads it.
#[derive(Clone, Debug, PartialEq)]
struct Answer {
    /// The channel as Slack writes it (`#name`, or a DM's name).
    channel: Option<String>,
    /// The thread's first message: `Author: its first line`.
    message: Option<String>,
}

impl Answer {
    /// The engine's reply (`SlackLinkPreview`), if it says anything.
    fn of(reply: &Json) -> Option<Answer> {
        let preview: SlackLinkPreview = serde_json::from_value(reply.clone()).ok()?;
        if !preview.is_useful() {
            return None;
        }
        let channel = preview.channel_label();
        // (Its channel is the row's own name: the message is said without it.)
        let message = SlackLinkPreview { channel: None, ..preview }.label();
        let message = (!message.is_empty()).then(|| match message.char_indices().nth(MESSAGE_CHARS) {
            Some((end, _)) => format!("{}…", message[..end].trim_end()),
            None => message,
        });
        Some(Answer { channel, message })
    }

    fn value(&self) -> Value {
        let field = |name: &'static str, said: &Option<String>| said.as_deref().map(|said| (name, Value::from(said)));
        Value::record(field("channel", &self.channel).into_iter().chain(field("message", &self.message)))
    }
}

/// The answers kept, by thread: what the engine said, or that it had
/// nothing to say and when.
#[derive(Default)]
struct Answers(HashMap<Key, (Option<Answer>, Instant)>);

impl Answers {
    /// What's kept of `key` at `now`: `None` when it's to be asked (never
    /// asked, or nothing said long enough ago to ask again).
    fn kept(&self, key: &Key, now: Instant) -> Option<Option<Answer>> {
        let (answer, at) = self.0.get(key)?;
        (answer.is_some() || now.duration_since(*at) < ASK_AGAIN).then(|| answer.clone())
    }

    fn keep(&mut self, key: Key, answer: Option<Answer>, now: Instant) {
        if self.0.len() >= MOST_ANSWERS && !self.0.contains_key(&key) {
            self.0.clear();
        }
        self.0.insert(key, (answer, now));
    }
}

/// A window's `forge.slack_threads`, and the view whose chat it shows.
struct Shown {
    view: Weak<View>,
    threads: Shared,
}

thread_local! {
    /// Each chat's threads: only the chats that link to any.
    static FOUND: RefCell<HashMap<String, Threads>> = RefCell::default();
    static ANSWERS: RefCell<Answers> = RefCell::default();
    static SHOWN: RefCell<Vec<Shown>> = RefCell::default();
}

/// `forge.slack_threads` for the window whose open chat is `view`'s, and
/// `forge.slack.unfurl`.
pub(super) fn install(host: &ScriptHost, view: &Rc<View>) {
    let threads = host.shared("forge.slack_threads", Value::Nil);
    SHOWN.with_borrow_mut(|shown| {
        shown.retain(|s| s.view.strong_count() > 0);
        shown.push(Shown { view: Rc::downgrade(view), threads });
    });
    host.async_action("forge.slack.unfurl", |url| {
        let url = text(&url);
        async move {
            // (It reads Slack as you, through the server you connected.)
            crate::plugins::preview::refuse("forge.slack.unfurl")?;
            unfurl(url).await
        }
    });
}

/// What the engine says of the thread at `url`, asked once a thread.
async fn unfurl(url: String) -> Result<Value, String> {
    answer(url).await.map(|answer| answer.map_or(Value::Nil, |answer| answer.value()))
}

/// `unfurl`'s answer as it's kept: `Ok(None)` when the engine has nothing to
/// say of the thread, an outcome's word when it couldn't be asked.
async fn answer(url: String) -> Result<Option<Answer>, String> {
    let Some(key) = key_of(&url) else { return Err("failed".into()) };
    if let Some(kept) = ANSWERS.with_borrow(|answers| answers.kept(&key, Instant::now())) {
        return Ok(kept);
    }
    let params = serde_json::to_value(UnfurlSlackLinkParams { url }).unwrap_or_default();
    match engine::get().call_soon(UNFURL_SLACK_LINK, params).await {
        Ok(reply) => {
            let answer = Answer::of(&reply);
            ANSWERS.with_borrow_mut(|answers| answers.keep(key, answer.clone(), Instant::now()));
            Ok(answer)
        }
        Err(error) => {
            // No server to read it by, or it couldn't: not asked again for
            // a while. An engine that isn't there is asked next time.
            let outcome = engine::outcome(&error);
            if outcome != "offline" {
                ANSWERS.with_borrow_mut(|answers| answers.keep(key, None, Instant::now()));
            }
            Err(outcome.into())
        }
    }
}

/// Forge (link-previews, src/forge_link_previews.rs): what a draft's chip
/// says of the thread at `url`, by the answers the pills keep (one ask a
/// thread between them): its first message (`Author: its first line`), else
/// its channel. `Ok(None)`: nothing to say (no Slack server, a thread it
/// can't read). `Err`: no engine to ask.
pub(super) async fn chip_label(url: String) -> Result<Option<String>, ()> {
    match answer(url).await {
        Ok(answer) => Ok(answer.and_then(|answer| answer.message.or(answer.channel))),
        Err(outcome) if outcome == "offline" => Err(()),
        Err(_) => Ok(None),
    }
}

/// A frame of chat `chat`'s transcript (`WatchDocMessages`), before it's
/// applied: the words it brings whole are read (`reset`'s entries, each
/// upserted entry, each patched part). Words still being written (`append`)
/// aren't: half an address isn't one, and a finished reply comes whole.
/// Whether the threads, or their order, moved.
fn note_frame(chat: &str, frame: &Json) -> bool {
    let list = |key: &str| frame[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let (reset, upsert, parts) = (list("reset"), list("upsert"), list("parts"));
    // (Most frames are a reply's next words: nothing to read, nothing touched.)
    if reset.is_empty() && upsert.is_empty() && parts.is_empty() {
        return false;
    }
    FOUND.with_borrow_mut(|chats| {
        if chats.len() >= MOST_CHATS && !chats.contains_key(chat) {
            chats.clear();
        }
        // (Nothing kept for a chat that links to none: most.)
        let mut threads = chats.remove(chat).unwrap_or_default();
        let before = threads.shown();
        // A reset's entries in their order, the transcript whole or its
        // opening tail alike: each thread they link to is newer than those
        // before it, and than any found before that it doesn't link to (a
        // transcript since cut short, or entries older than the tail).
        reset.iter().for_each(|entry| threads.note_entry(entry));
        upsert.iter().for_each(|up| threads.note_entry(&up["entry"]));
        parts.iter().for_each(|patch| threads.note_part(&patch["part"]));
        let moved = threads.shown() != before;
        if !threads.0.is_empty() {
            chats.insert(chat.to_string(), threads);
        }
        moved
    })
}

/// A frame of `view`'s chat, before it's applied: threads it links to that
/// weren't known show in every window with the chat open.
pub(super) fn heard(view: &View, frame: &Json) {
    let Some(chat) = view.open_id() else { return };
    if note_frame(&chat, frame) {
        publish(Some(&chat));
    }
}

/// `view` moved to another chat (or none): its threads are that chat's, as
/// they were found if it was open before.
pub(super) fn opened(view: &View) {
    let shown = SHOWN.with_borrow(|shown| shown.iter().find(|s| std::ptr::eq(s.view.as_ptr(), view)).map(|s| s.threads.clone()));
    if let Some(shared) = shown {
        shared.set(value(view.open_id().as_deref()));
    }
}

/// `forge.slack_threads` again, in the windows showing `chat`.
fn publish(chat: Option<&str>) {
    let showing: Vec<Shared> = SHOWN.with_borrow_mut(|shown| {
        shown.retain(|s| s.view.strong_count() > 0);
        shown.iter().filter(|s| s.view.upgrade().is_some_and(|view| view.open_id().as_deref() == chat)).map(|s| s.threads.clone()).collect()
    });
    // (Set with nothing of this module's held: what follows it may ask more.)
    let value = value(chat);
    for shared in &showing {
        shared.set(value.clone());
    }
}

fn value(chat: Option<&str>) -> Value {
    let Some(chat) = chat else { return Value::Nil };
    let urls = FOUND.with_borrow(|chats| chats.get(chat).map(Threads::shown).unwrap_or_default());
    Value::record([("id", Value::from(chat)), ("urls", Value::List(urls.iter().map(|url| Value::from(url.as_str())).collect()))])
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use serde_json::json;
    use zgx_script::testing::TestApp;

    use super::super::CHATS;
    use super::*;

    const THREAD: &str = "https://cursor.slack.com/archives/C08ABCDEF/p1754924820123456";

    fn entry(id: &str, role: &str, text: &str) -> Json {
        json!({ "id": id, "role": role, "status": "done", "parts": [{ "id": "t", "kind": "text", "text": text }] })
    }

    fn threads(entries: &[Json]) -> Vec<String> {
        let mut threads = Threads::default();
        entries.iter().for_each(|entry| threads.note_entry(entry));
        threads.shown()
    }

    fn forget_all() {
        FOUND.with_borrow_mut(HashMap::clear);
        ANSWERS.with_borrow_mut(|answers| answers.0.clear());
    }

    /// A thread of its own, by a number: `https://x.slack.com/archives/C1/p…`.
    fn thread(n: usize) -> String {
        format!("https://x.slack.com/archives/C1/p17000000{n:08}")
    }

    // (The three below are the GPUI app's own, crates/ui slack_pills.rs, in
    // the list's order: newest mention first, none cut.)

    #[test]
    fn finds_threads_in_prose_markdown_and_slack_markup() {
        let entries = [
            entry("u", "user", &format!("Look at {THREAD}.")),
            entry(
                "a",
                "assistant",
                "Replied in [the thread](https://a.slack.com/archives/C1/p1700000000000100) and \
                 <https://b.slack.com/archives/G2/p1700000000000200|this one>, see \
                 https://github.com/o/r/pull/1",
            ),
        ];
        assert_eq!(threads(&entries), ["https://b.slack.com/archives/G2/p1700000000000200", "https://a.slack.com/archives/C1/p1700000000000100", THREAD]);
    }

    #[test]
    fn a_reply_and_its_parent_are_one_thread_and_none_is_cut() {
        let reply = "https://cursor.slack.com/archives/C08ABCDEF/p1754924900000200?thread_ts=1754924820.123456&cid=C08ABCDEF";
        let entries = [entry(
            "u",
            "user",
            &format!(
                "{THREAD} {reply} https://x.slack.com/archives/C1/p1700000000000001 \
                 https://x.slack.com/archives/C1/p1700000000000002 \
                 https://x.slack.com/archives/C1/p1700000000000003"
            ),
        )];
        // More than the three pills there once were, the newest first; the
        // one thread by the address it was last linked with.
        assert_eq!(
            threads(&entries),
            [
                "https://x.slack.com/archives/C1/p1700000000000003",
                "https://x.slack.com/archives/C1/p1700000000000002",
                "https://x.slack.com/archives/C1/p1700000000000001",
                reply,
            ]
        );
    }

    #[test]
    fn a_thread_linked_again_is_the_newest() {
        let (a, b, c) = (thread(1), thread(2), thread(3));
        let mut entries = vec![entry("u1", "user", &format!("{a} then {b}")), entry("a1", "assistant", &format!("and {c}"))];
        assert_eq!(threads(&entries), [c.clone(), b.clone(), a.clone()]);
        entries.push(entry("u2", "user", &format!("back to {a}")));
        assert_eq!(threads(&entries), [a.clone(), c.clone(), b.clone()]);
        // By a reply's link: its thread, at that address now.
        let reply = format!("{}?thread_ts=1700000000.000002&cid=C1", thread(9));
        entries.push(entry("a2", "assistant", &format!("Replied: {reply}")));
        assert_eq!(threads(&entries), [reply, a, c]);
    }

    #[test]
    fn the_oldest_thread_goes_when_there_are_too_many() {
        let entries: Vec<Json> = (1..=MOST_THREADS + 2).map(|n| entry(&format!("u{n}"), "user", &thread(n))).collect();
        let kept = threads(&entries);
        assert_eq!(kept.len(), MOST_THREADS);
        assert_eq!(kept[0], thread(MOST_THREADS + 2), "the newest leads");
        assert_eq!(kept[MOST_THREADS - 1], thread(3), "the two oldest went");
        // One of those kept, linked again: it moves, and none goes for it.
        let mut again = entries;
        again.push(entry("z", "user", &thread(3)));
        let kept = threads(&again);
        assert_eq!(kept.len(), MOST_THREADS);
        assert_eq!((kept[0].clone(), kept[MOST_THREADS - 1].clone()), (thread(3), thread(4)));
    }

    #[test]
    fn no_permalinks_no_pills() {
        let entries = [entry("u", "user", "https://cursor.slack.com/archives/C08ABCDEF and https://app.slack.com/client/T1/C1")];
        assert!(threads(&entries).is_empty());
    }

    /// Only what was said: a link in the agent's thinking or a tool's output
    /// (a search's results, a page read) is no thread of the chat's.
    #[test]
    fn only_the_chat_s_words_are_read() {
        let entry = json!({ "id": "a", "role": "assistant", "status": "done", "parts": [
            { "id": "r", "kind": "reasoning", "text": format!("They may mean {THREAD}") },
            { "id": "c", "kind": "tool", "call": { "kind": "shell" }, "output": format!("{THREAD}\n") },
        ] });
        assert!(threads(&[entry]).is_empty());
    }

    #[test]
    fn a_chat_s_threads_are_read_as_its_frames_come() {
        forget_all();
        let shown = |chat: &str| FOUND.with_borrow(|chats| chats.get(chat).map(Threads::shown).unwrap_or_default());
        let (b, c, d) = ("https://x.slack.com/archives/C1/p1700000000000002", "https://x.slack.com/archives/C1/p1700000000000003", "https://x.slack.com/archives/C1/p1700000000000004");
        // The opening tail: its newest few entries.
        assert!(note_frame("c", &json!({ "reset": [entry("u9", "user", &format!("and {c}"))], "historyPending": true })));
        assert_eq!(shown("c"), [c]);
        // A reply being written: its words aren't read (half an address).
        let writing = json!({ "id": "a", "role": "assistant", "status": "streaming", "parts": [{ "id": "t", "kind": "text", "text": "" }] });
        assert!(!note_frame("c", &json!({ "upsert": [{ "after": "u9", "entry": writing }] })));
        assert!(!note_frame("c", &json!({ "append": [{ "entry": "a", "part": "t", "text": "https://x.slack.com/archives/C1/p17000" }] })));
        assert_eq!(shown("c"), [c]);
        // Finished, it comes whole; a part patched is read too.
        assert!(note_frame("c", &json!({ "upsert": [{ "after": "u9", "entry": entry("a", "assistant", &format!("Posted in <{d}|the thread>.")) }] })));
        assert!(!note_frame("c", &json!({ "parts": [{ "entry": "a", "at": 0, "part": { "id": "t", "kind": "text", "text": format!("Posted in {d}") } }] })), "the same thread: nothing moved");
        assert_eq!(shown("c"), [d, c]);
        // The whole transcript: its order, the newest mention first, all of them.
        let whole = json!({ "reset": [
            entry("u1", "user", &format!("The brief: {THREAD}")),
            entry("a1", "assistant", &format!("Also {b}")),
            entry("u9", "user", &format!("and {c}")),
            entry("a", "assistant", &format!("Posted in {d}")),
        ] });
        assert!(note_frame("c", &whole));
        assert_eq!(shown("c"), [d, c, b, THREAD]);
        assert!(!note_frame("c", &whole), "the same again: nothing moved");
        // Opened again down to its newest few: what was found stays.
        assert!(!note_frame("c", &json!({ "reset": [entry("z", "assistant", "Done.")], "historyPending": true })));
        assert_eq!(shown("c"), [d, c, b, THREAD]);
        // A thread linked again is the newest.
        assert!(note_frame("c", &json!({ "upsert": [{ "after": "z", "entry": entry("u10", "user", &format!("back to {b}")) }] })));
        assert_eq!(shown("c"), [b, d, c, THREAD]);
        // The transcript whole, since cut short: its threads in its order,
        // those found before and no longer in it older than them all.
        assert!(note_frame("c", &json!({ "reset": [entry("u9", "user", &format!("and {c}")), entry("u10", "user", &format!("back to {b}"))] })));
        assert_eq!(shown("c"), [b, c, d, THREAD]);
        assert!(shown("other").is_empty(), "each chat its own");
        forget_all();
    }

    /// The window's `forge.slack_threads` is its open chat's, as frames come
    /// and as another chat opens.
    #[test]
    fn a_window_is_told_its_open_chat_s_threads() {
        forget_all();
        let app = TestApp::new(|runtime| ScriptHost::inline(runtime, "app", "return ui.text { \"x\" }"));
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
        install(&app.host, &view);
        let told = || -> Json { app.host.shared("forge.slack_threads", Value::Nil).with_untracked(|value| serde_json::from_str(&value.to_json()).unwrap()) };
        assert_eq!(told(), Json::Null, "no chat open");
        CHATS.with(|chats| chats.made("slack-chat", json!({ "id": "slack-chat" })));
        view.open_chat(Some("slack-chat".into()));
        assert_eq!(told(), json!({ "id": "slack-chat", "urls": [] }));
        view.heard_frame(json!({ "reset": [entry("u", "user", &format!("See {THREAD}"))] }));
        assert_eq!(told(), json!({ "id": "slack-chat", "urls": [THREAD] }));
        // Another chat: its own (none); back, the first's as they were found.
        CHATS.with(|chats| chats.made("slack-other", json!({ "id": "slack-other" })));
        view.open_chat(Some("slack-other".into()));
        assert_eq!(told(), json!({ "id": "slack-other", "urls": [] }));
        view.open_chat(Some("slack-chat".into()));
        assert_eq!(told(), json!({ "id": "slack-chat", "urls": [THREAD] }));
        view.open_chat(None);
        assert_eq!(told(), Json::Null);
        forget_all();
    }

    /// The engine's preview as a thread's row reads it (the GPUI app's
    /// `pill_names_the_channel_and_tooltips_the_message`, the host's half).
    #[test]
    fn an_answer_names_the_channel_and_the_first_message() {
        let answer = Answer::of(&json!({ "author": "Dan", "text": "can we use the slack mcp", "channel": "help-uo-support" })).unwrap();
        assert_eq!(answer.channel.as_deref(), Some("#help-uo-support"));
        assert_eq!(answer.message.as_deref(), Some("Dan: can we use the slack mcp"));
        assert_eq!(serde_json::from_str::<Json>(&answer.value().to_json()).unwrap(), json!({ "channel": "#help-uo-support", "message": "Dan: can we use the slack mcp" }));
        // A message but no channel: the row keeps its plain name.
        let unnamed = Answer::of(&json!({ "author": "Dan", "text": "can we use the slack mcp" })).unwrap();
        assert_eq!((unnamed.channel, unnamed.message.as_deref()), (None, Some("Dan: can we use the slack mcp")));
        // A channel alone names it, with no message to say.
        let quiet = Answer::of(&json!({ "text": "", "channel": "#incidents" })).unwrap();
        assert_eq!((quiet.channel.as_deref(), quiet.message), (Some("#incidents"), None));
        // A DM's name is as reported.
        assert_eq!(Answer::of(&json!({ "text": "hi", "channel": "@dan" })).unwrap().channel.as_deref(), Some("@dan"));
        // A long first message is cut, on a character.
        let long = Answer::of(&json!({ "text": "é".repeat(MESSAGE_CHARS + 20) })).unwrap().message.unwrap();
        assert_eq!(long.chars().count(), MESSAGE_CHARS + 1);
        assert!(long.ends_with('…'));
        // Nothing said, or not a preview: nothing.
        assert_eq!(Answer::of(&json!({ "text": "  " })), None);
        assert_eq!(Answer::of(&json!({ "error": "no Slack server" })), None);
    }

    #[test]
    fn a_thread_is_asked_about_once_and_a_miss_again_later() {
        let mut answers = Answers::default();
        let now = Instant::now();
        let key = key_of(THREAD).unwrap();
        assert_eq!(answers.kept(&key, now), None, "never asked");
        // A reply's link is its parent's thread: one answer for both.
        let reply = "https://cursor.slack.com/archives/C08ABCDEF/p1754924900000200?thread_ts=1754924820.123456&cid=C08ABCDEF";
        assert_eq!(key_of(reply), Some(key.clone()));
        let named = Answer { channel: Some("#help".into()), message: None };
        answers.keep(key.clone(), Some(named.clone()), now);
        assert_eq!(answers.kept(&key_of(reply).unwrap(), now + ASK_AGAIN * 4), Some(Some(named)), "an answer stands");
        // Nothing said (no Slack server connected): not asked again at once.
        let other = key_of("https://x.slack.com/archives/C1/p1700000000000001").unwrap();
        answers.keep(other.clone(), None, now);
        assert_eq!(answers.kept(&other, now + ASK_AGAIN / 2), Some(None));
        assert_eq!(answers.kept(&other, now + ASK_AGAIN), None, "asked again once a while has passed");
        // Not a message's permalink: no thread to ask about.
        assert_eq!(key_of("https://cursor.slack.com/archives/C08ABCDEF"), None);
        assert_eq!(key_of("https://example.com/archives/C1/p1700000000000100"), None);
    }

    /// It reads Slack as the person: a template in preview may not.
    #[test]
    fn a_preview_may_not_ask() {
        assert!(crate::plugins::preview::blocked("forge.slack.unfurl"));
    }
}
