//! Forge (`cursor-auth-errors`): a run refused because its agent is signed
//! out shows a sign-in card in the transcript instead of the raw error: the
//! agent's mark, where the login is missing, and a Sign in that runs the
//! login right there (on the chat's device, its page opening in this Mac's
//! browser) and waits until it lands. The GPUI app's
//! crates/ui/src/transcript/sign_in_card.rs.
//!
//! Which errors: `zeron_proto::run_errors::provider_problem` says (Cursor's
//! "Invalid User API Key", ACP's "Authentication required", …; an agent's
//! stderr tail or a timeout never counts). src/chat.rs draws such an error
//! part as a block of kind `forge_sign_in` (`block`), which
//! ui/screens/chat/forge_sign_in.luau draws as the card.
//!
//!   shared `forge.sign_in`       { [chat] = { step = "waiting" | "done" |
//!                                "failed", page = bool, code?, why? } }:
//!                                each chat's sign-in, while there is one
//!                                (none: the card offers Sign in). `page`:
//!                                its page is known, to open again; `code`:
//!                                a device code the page asks to check;
//!                                `why` it failed: "start", "lost",
//!                                "offline", "timeout" or "failed"
//!   forge.sign_in_subject(chat)  (a function) whose login it is, and
//!                                where: { harness, name, mark?, place =
//!                                "here" | "cloud" | "device", device? }
//!                                (`device`: the other device's id); nil
//!                                for a chat the engine hasn't listed
//!   forge.sign_in_start(chat)    starts it: a promise of "done",
//!                                "cancelled", or "settings" (a login that
//!                                asks for a pasted code: Settings →
//!                                Providers has the field for it); rejects
//!                                with `why`
//!   forge.sign_in_reopen(chat)   its page again
//!   forge.sign_in_cancel(chat)   given up: the card offers Sign in again
//!
//! One sign-in a chat, so every card in it shows the same one. Where it
//! runs is the chat's (`login_target`), read from the engine's own list of
//! chats, never from the script. The page's address stays here: it goes to
//! the browser, not to the scripts, a state or a log, and neither does the
//! engine's wording of a failure. Starting one (and opening its page) acts
//! for the person, so a template that's only a preview is refused.

use std::{
    cell::RefCell,
    collections::HashMap,
    time::{Duration, Instant},
};

use serde_json::{Value as Json, json};
use zeron_proto::run_errors::{ProviderProblem, provider_problem};
use zgx_script::{ScriptHost, Shared, Value};

use crate::agents::{addressed_to, login_provider, openable};
use crate::auth::text;
use crate::engine;

/// How often a sign-in under way is asked after, and how long it's waited
/// on (src/agents.rs's, the same logins).
const POLL: Duration = Duration::from_millis(1500);
const WAIT: Duration = Duration::from_secs(15 * 60);

/// The kind of block a signed-out error is drawn as.
pub(crate) const BLOCK: &str = "forge_sign_in";

#[derive(Clone, Debug, Default, PartialEq)]
enum Step {
    /// None under way: the card offers Sign in.
    #[default]
    Idle,
    Waiting,
    Done,
    /// Why, as a word.
    Failed(&'static str),
}

/// The engine's login a sign-in started: the SDK's (`StartAgentLogin`, by
/// its id) or, for a chat on the `cursor-agent` CLI, the CLI's own (one a
/// device, `StartCursorCliLogin`).
#[derive(Clone, Debug, PartialEq)]
enum Login {
    Agent(String),
    CursorCli,
}

#[derive(Default)]
struct Flow {
    step: Step,
    /// Counts the chat's sign-ins: an older one's news is dropped.
    attempt: u64,
    /// The engine's login, once it has started, and the device it's on.
    login: Option<Login>,
    target: Option<String>,
    /// Its page, kept to open again. Never published.
    page: Option<String>,
    /// A device code its page asks to check.
    code: Option<String>,
}

#[derive(Default)]
struct Flows(HashMap<String, Flow>);

thread_local! {
    static FLOWS: RefCell<Flows> = RefCell::default();
    static SHARED: RefCell<Vec<Shared>> = RefCell::default();
}

pub(crate) fn install(host: &ScriptHost) {
    let value = FLOWS.with(|flows| flows.borrow().value());
    SHARED.with(|shared| shared.borrow_mut().push(host.shared("forge.sign_in", value)));
    host.function("forge.sign_in_subject", |chat| {
        crate::chat::forge_agent_of(&text(&chat)).map_or(Value::Nil, |(harness, name, device, here)| subject(&harness, &name, &device, here.as_deref()))
    });
    host.async_action("forge.sign_in_start", |chat| {
        let chat = text(&chat);
        async move {
            crate::plugins::preview::refuse("forge.sign_in_start")?;
            start(chat).await.map(Value::from).map_err(String::from)
        }
    });
    host.async_action("forge.sign_in_reopen", |chat| {
        let chat = text(&chat);
        async move {
            crate::plugins::preview::refuse("forge.sign_in_reopen")?;
            let page = FLOWS.with(|flows| flows.borrow().page(&chat));
            if let Some(page) = &page {
                // (Whether the browser opened isn't said: the card stays.)
                let _ = crate::auth::open_sign_in(page);
            }
            Ok(Value::Bool(page.is_some()))
        }
    });
    host.action("forge.sign_in_cancel", |chat| {
        let cancelled = FLOWS.with(|flows| flows.borrow_mut().cancel(&text(&chat)));
        publish();
        if let Some((login, target)) = cancelled {
            cancel_login(login, target);
        }
    });
}

/// Whether an error's message says its agent is signed out.
pub(crate) fn signed_out(message: &str) -> bool {
    provider_problem(message) == Some(ProviderProblem::SignedOut)
}

/// An error part as the transcript's sign-in card, if it says its agent is
/// signed out (`text`: the error as it came, for the card's tooltip).
pub(crate) fn block(part: &Json) -> Option<Value> {
    let message = part["message"].as_str().filter(|message| signed_out(message))?;
    Some(Value::record([
        ("id", Value::from(part["id"].as_str().unwrap_or_default())),
        ("kind", Value::from(BLOCK)),
        ("text", Value::from(message)),
    ]))
}

/// Where the chat's login lives: `None` = this device.
fn login_target(chat_device: &str, local: Option<&str>) -> Option<String> {
    if zeron_proto::is_cloud_device(chat_device, "") {
        Some(zeron_proto::CLOUD_ACCOUNTS_DEVICE.to_string())
    } else if local == Some(chat_device) {
        None
    } else {
        Some(chat_device.to_string())
    }
}

/// Whose login a chat's card asks for, and where it lives.
fn subject(harness: &str, name: &str, device: &str, here: Option<&str>) -> Value {
    let (place, other) = match login_target(device, here) {
        None => ("here", None),
        Some(target) if target == zeron_proto::CLOUD_ACCOUNTS_DEVICE => ("cloud", None),
        Some(target) => ("device", Some(target)),
    };
    Value::record([
        ("harness", Value::from(harness)),
        ("name", Value::from(name)),
        ("mark", crate::agents::mark(harness).map_or(Value::Nil, Value::from)),
        ("place", Value::from(place)),
        ("device", other.as_deref().map_or(Value::Nil, Value::from)),
    ])
}

/// What starts `harness`'s login on `target`: an agent signing into several
/// providers starts its first.
fn start_params(harness: &str, target: Option<&str>) -> Json {
    let mut params = json!({ "harness": harness });
    if let Some(provider) = login_provider(harness) {
        params["provider"] = json!(provider);
    }
    addressed_to(target, params)
}

impl Flows {
    /// A new sign-in for `chat` on `target`: its attempt.
    fn begin(&mut self, chat: &str, target: Option<String>) -> u64 {
        let flow = self.0.entry(chat.to_owned()).or_default();
        *flow = Flow { step: Step::Waiting, attempt: flow.attempt + 1, target, ..Flow::default() };
        flow.attempt
    }

    /// `chat`'s flow, if `attempt` is still its sign-in.
    fn current(&mut self, chat: &str, attempt: u64) -> Option<&mut Flow> {
        self.0.get_mut(chat).filter(|flow| flow.attempt == attempt)
    }

    /// Records `step` if `attempt` is still the chat's sign-in. One that's
    /// over keeps nothing of its login.
    fn set(&mut self, chat: &str, attempt: u64, step: Step) -> bool {
        let Some(flow) = self.current(chat, attempt) else {
            return false;
        };
        if step != Step::Waiting {
            (flow.login, flow.page, flow.code) = (None, None, None);
        }
        flow.step = step;
        true
    }

    /// Gives `chat`'s sign-in up: the engine's login to cancel, if one had
    /// started. (Its attempt is kept, so what the old one says is dropped.)
    fn cancel(&mut self, chat: &str) -> Option<(Login, Option<String>)> {
        let flow = self.0.get_mut(chat)?;
        let waiting = flow.step == Step::Waiting;
        let login = flow.login.take().filter(|_| waiting).map(|login| (login, flow.target.clone()));
        *flow = Flow { attempt: flow.attempt + 1, ..Flow::default() };
        login
    }

    fn page(&self, chat: &str) -> Option<String> {
        self.0.get(chat).filter(|flow| flow.step == Step::Waiting).and_then(|flow| flow.page.clone())
    }

    /// What the scripts see: nothing of a page's address.
    fn value(&self) -> Value {
        Value::record(self.0.iter().filter(|(_, flow)| flow.step != Step::Idle).map(|(chat, flow)| {
            let (step, why) = match &flow.step {
                Step::Idle | Step::Waiting => ("waiting", None),
                Step::Done => ("done", None),
                Step::Failed(why) => ("failed", Some(*why)),
            };
            let waiting = flow.step == Step::Waiting;
            let row = Value::record([
                ("step", Value::from(step)),
                ("page", Value::Bool(waiting && flow.page.is_some())),
                ("code", flow.code.as_deref().filter(|_| waiting).map_or(Value::Nil, Value::from)),
                ("why", why.map_or(Value::Nil, Value::from)),
            ]);
            (chat.as_str(), row)
        }))
    }
}

fn publish() {
    let value = FLOWS.with(|flows| flows.borrow().value());
    SHARED.with(|shared| {
        for shared in shared.borrow().iter() {
            shared.set(value.clone());
        }
    });
}

/// Records `step`, and says whether `attempt` was still the chat's.
fn set(chat: &str, attempt: u64, step: Step) -> bool {
    let kept = FLOWS.with(|flows| flows.borrow_mut().set(chat, attempt, step));
    if kept {
        publish();
    }
    kept
}

/// The engine's login given up, on the device it runs on.
fn cancel_login(login: Login, target: Option<String>) {
    engine::get().spawn(async move {
        let (method, params) = match login {
            Login::Agent(id) => ("CancelAgentLogin", json!({ "loginId": id })),
            Login::CursorCli => ("CancelCursorCliLogin", json!({})),
        };
        // (Gone already, or out of reach: nothing to say.)
        let _ = engine::get().call(method, addressed_to(target.as_deref(), params)).await;
    });
}

/// Whether a Cursor chat runs on the `cursor-agent` CLI, whose login is its
/// own: the session it resumes says (the SDK's are `agent-<uuid>`, as
/// crates/harness cursor_source.rs tells them apart), else the source its
/// device starts new chats on: the CLI unless it says the SDK, as a device
/// that hasn't answered defaults.
fn cursor_uses_cli(session_id: Option<&str>, configured_source: Option<&str>) -> bool {
    match session_id.filter(|s| !s.is_empty()) {
        Some(id) => !id.starts_with("agent-"),
        None => configured_source != Some("sdk"),
    }
}

/// Why a call failed, as the card's word (`rest`, unless it's the device
/// being out of reach). The engine's own words go nowhere.
fn why(error: &str, rest: &'static str) -> &'static str {
    match engine::outcome(error) {
        "offline" => "offline",
        _ => rest,
    }
}

/// A sign-in page the browser may open, once: a new one is kept for the
/// card's Open again.
fn open(chat: &str, attempt: u64, url: Option<&str>) {
    let Some(url) = url.filter(|url| !url.is_empty() && openable(url)) else {
        return;
    };
    let fresh = FLOWS.with(|flows| match flows.borrow_mut().current(chat, attempt) {
        Some(flow) if flow.page.as_deref() != Some(url) => {
            flow.page = Some(url.to_owned());
            true
        }
        _ => false,
    });
    if fresh {
        let _ = crate::auth::open_sign_in(url);
        publish();
    }
}

async fn start(chat: String) -> Result<&'static str, &'static str> {
    let (harness, _, device, here) = crate::chat::forge_agent_of(&chat).ok_or("failed")?;
    let target = login_target(&device, here.as_deref());
    let attempt = FLOWS.with(|flows| flows.borrow_mut().begin(&chat, target.clone()));
    publish();
    let fail = |word: &'static str| {
        set(&chat, attempt, Step::Failed(word));
        Err(word)
    };
    if harness == "cursor" && target.as_deref() != Some(zeron_proto::CLOUD_ACCOUNTS_DEVICE) {
        let session_id = crate::chat::forge_cursor_session_of(&chat);
        let use_cli = if session_id.is_some() {
            cursor_uses_cli(session_id.as_deref(), None)
        } else {
            let reply = engine::get().call("GetCursorSource", addressed_to(target.as_deref(), json!({}))).await.ok();
            cursor_uses_cli(None, reply.as_ref().and_then(|reply| reply["source"].as_str()))
        };
        if use_cli {
            return start_cli(&chat, attempt, target, &harness).await;
        }
    }
    let started = match engine::get().call("StartAgentLogin", start_params(&harness, target.as_deref())).await {
        Ok(started) => started,
        Err(error) => return fail(why(&error, "start")),
    };
    let id = started["loginId"].as_str().unwrap_or_default().to_owned();
    let login = Login::Agent(id.clone());
    let kept = FLOWS.with(|flows| match flows.borrow_mut().current(&chat, attempt) {
        Some(flow) => {
            flow.login = Some(login.clone());
            true
        }
        None => false,
    });
    if !kept {
        // Cancelled while it started: the engine's side goes too.
        cancel_login(login, target);
        return Ok("cancelled");
    }
    if started["mode"].as_str() == Some("paste-code") {
        // A pasted code needs Settings → Providers' field: this one goes,
        // and the card is as it was.
        FLOWS.with(|flows| flows.borrow_mut().cancel(&chat));
        publish();
        cancel_login(login, target);
        return Ok("settings");
    }
    open(&chat, attempt, started["url"].as_str());
    let until = Instant::now() + WAIT;
    loop {
        zgx::timer::sleep(POLL).await;
        if FLOWS.with(|flows| flows.borrow_mut().current(&chat, attempt).is_none()) {
            return Ok("cancelled");
        }
        if Instant::now() >= until {
            cancel_login(login, target);
            return fail("timeout");
        }
        let poll = match engine::get().call("PollAgentLogin", addressed_to(target.as_deref(), json!({ "loginId": id }))).await {
            Ok(poll) => poll,
            Err(error) => return fail(why(&error, "lost")),
        };
        match poll["status"].as_str() {
            Some("done") => {
                if !set(&chat, attempt, Step::Done) {
                    return Ok("cancelled");
                }
                // Its accounts, and the models it now lists, looked at again.
                crate::agents::reload();
                crate::chat::accounts_changed(target.as_deref().unwrap_or_default(), &harness);
                return Ok("done");
            }
            Some("error") => return fail("failed"),
            // Pending: a page learned late opens once, and a device code
            // to check is said.
            _ => {
                open(&chat, attempt, poll["url"].as_str());
                let code = poll["code"].as_str().filter(|code| !code.is_empty()).map(str::to_owned);
                let changed = FLOWS.with(|flows| match flows.borrow_mut().current(&chat, attempt) {
                    Some(flow) if flow.code != code => {
                        flow.code = code;
                        true
                    }
                    _ => false,
                });
                if changed {
                    publish();
                }
            }
        }
    }
}

/// A Cursor chat on the `cursor-agent` CLI: the CLI's own login, on the
/// chat's device, its page (cursor.com's alone) opened here.
async fn start_cli(chat: &str, attempt: u64, target: Option<String>, harness: &str) -> Result<&'static str, &'static str> {
    let fail = |word: &'static str| {
        set(chat, attempt, Step::Failed(word));
        Err(word)
    };
    let started = match engine::get().call("StartCursorCliLogin", addressed_to(target.as_deref(), json!({}))).await {
        Ok(started) => started,
        Err(error) => return fail(why(&error, "start")),
    };
    let Some(url) = started["url"].as_str().filter(|url| crate::forge_cursor::cursor_page(url)) else {
        cancel_login(Login::CursorCli, target);
        return fail("start");
    };
    let kept = FLOWS.with(|flows| match flows.borrow_mut().current(chat, attempt) {
        Some(flow) => {
            flow.login = Some(Login::CursorCli);
            true
        }
        None => false,
    });
    if !kept {
        cancel_login(Login::CursorCli, target);
        return Ok("cancelled");
    }
    open(chat, attempt, Some(url));
    let until = Instant::now() + WAIT;
    loop {
        zgx::timer::sleep(POLL).await;
        if FLOWS.with(|flows| flows.borrow_mut().current(chat, attempt).is_none()) {
            return Ok("cancelled");
        }
        if Instant::now() >= until {
            cancel_login(Login::CursorCli, target);
            return fail("timeout");
        }
        let poll = match engine::get().call("GetCursorCliLogin", addressed_to(target.as_deref(), json!({}))).await {
            Ok(poll) => poll,
            Err(error) => return fail(why(&error, "lost")),
        };
        if poll["pending"].as_bool() == Some(true) {
            continue;
        }
        if poll["signedIn"].as_bool() != Some(true) {
            return fail("failed");
        }
        if !set(chat, attempt, Step::Done) {
            return Ok("cancelled");
        }
        crate::agents::reload();
        crate::chat::accounts_changed(target.as_deref().unwrap_or_default(), harness);
        return Ok("done");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(flows: &Flows, chat: &str) -> Option<Value> {
        flows.value().field(chat).cloned()
    }

    fn field(row: &Option<Value>, name: &str) -> Value {
        row.as_ref().and_then(|row| row.field(name)).cloned().unwrap_or(Value::Nil)
    }

    /// The GPUI app's test of the same name.
    #[test]
    fn the_login_runs_where_the_chat_does() {
        assert_eq!(login_target("mac", Some("mac")), None);
        assert_eq!(login_target("srv", Some("mac")), Some("srv".into()));
        assert_eq!(login_target("srv", None), Some("srv".into()));
        // A Cloud machine's logins are Cloud's (the vault's), whichever it is.
        let machine = format!("{}abc", zeron_proto::CLOUD_DEVICE_PREFIX);
        assert_eq!(login_target(&machine, Some("mac")), Some("cloud".into()));
    }

    /// crates/proto/src/run_errors.rs classifies; these are its cases as the
    /// transcript meets them.
    #[test]
    fn a_signed_out_error_is_a_sign_in_card_and_any_other_stays_an_error() {
        for message in [
            "[unknown] Invalid User API Key: the key is not valid",
            "harness protocol error: session/new: Authentication required (code -32000): sign in first",
            r#"harness protocol error: session/new: Internal error (code -32603): {"message":"Failed to initialize session services"}"#,
            r#"harness protocol error: Cursor could not restore session 6112710f-3399-42c0-a355-3170f93805db; the next message tries again: harness protocol error: session/load: Internal error (code -32603): {"message":"Failed to initialize session services"}"#,
        ] {
            let part = json!({ "id": "p1", "kind": "error", "message": message });
            let card = block(&part).unwrap_or_else(|| panic!("{message}"));
            assert_eq!(card.field("kind"), Some(&Value::from(BLOCK)));
            assert_eq!(card.field("id"), Some(&Value::from("p1")));
            assert_eq!(card.field("text"), Some(&Value::from(message)));
        }
        for message in [
            "",
            "the model is overloaded",
            // Billing/usage limits keep their error text on desktop (forge_sign_in
            // replaces the message with "Sign in to {name}" only for SignedOut).
            "Grok: API error (status 402 Payment Required): Grok Build usage balance exhausted",
            "Add a payment method to continue",
            // What an agent's stderr happened to end on is not the cause.
            "agent exited with status 1; stderr: Authentication required",
            // Nor is a timeout.
            "session/new did not finish within 60s: Authentication required",
        ] {
            assert!(block(&json!({ "id": "p1", "kind": "error", "message": message })).is_none(), "{message}");
        }
        assert!(block(&json!({ "id": "p1", "kind": "error" })).is_none());
    }

    /// Through src/chat.rs: the card stands where the error was, in a reply
    /// laid out in full and compact; any other error is still its words.
    #[test]
    fn the_transcript_draws_the_card_where_the_error_was() {
        let entry = |parts: Vec<Json>| json!({ "id": "a1", "role": "assistant", "status": "complete", "durationMs": 2000, "parts": parts });
        let kinds = |blocks: Option<&Value>| -> Vec<String> { blocks.map(|blocks| blocks.list().iter().map(|b| text(b.field("kind").unwrap())).collect()).unwrap_or_default() };
        let row = |parts: Vec<Json>| crate::chat::built_whole(|| crate::chat::message(&entry(parts), None)).unwrap();
        let full = |parts: Vec<Json>| kinds(row(parts).field("blocks"));
        let compact = |parts: Vec<Json>| kinds(crate::chat::compact_blocks(&entry(parts)).as_ref());
        let said = json!({ "kind": "text", "id": "t1", "text": "On it." });
        let ran = json!({ "kind": "tool", "id": "x1", "resolved": true, "isError": false, "call": { "kind": "exec", "command": "ls" } });
        let signed_out = json!({ "kind": "error", "id": "e1", "message": "[unknown] Invalid User API Key [requestId=4be2257a]" });
        let other = json!({ "kind": "error", "id": "e2", "message": "Claude is overloaded right now" });

        let refused = row(vec![said.clone(), signed_out.clone()]);
        assert_eq!(kinds(refused.field("blocks")), ["text", BLOCK]);
        let card = &refused.field("blocks").unwrap().list()[1];
        assert_eq!(card.field("id"), Some(&Value::from("e1")));
        assert_eq!(card.field("text"), Some(&Value::from("[unknown] Invalid User API Key [requestId=4be2257a]")));
        assert_eq!(full(vec![said, other.clone()]), ["text", "text"]);

        assert_eq!(full(vec![ran.clone(), signed_out.clone()]), ["tools", BLOCK]);
        assert_eq!(compact(vec![ran.clone(), signed_out]), ["work", BLOCK]);
        assert_eq!(compact(vec![ran, other]), ["work", "text"]);
    }

    #[test]
    fn the_card_says_whose_login_and_where() {
        let here = subject("cursor", "Cursor", "mac", Some("mac"));
        assert_eq!(here.field("name"), Some(&Value::from("Cursor")));
        assert_eq!(here.field("mark"), Some(&Value::from("cursor")));
        assert_eq!(here.field("place"), Some(&Value::from("here")));
        assert_eq!(here.field("device"), Some(&Value::Nil));
        let there = subject("acp.gemini", "Gemini CLI", "srv", Some("mac"));
        assert_eq!(there.field("mark"), Some(&Value::Nil));
        assert_eq!(there.field("place"), Some(&Value::from("device")));
        assert_eq!(there.field("device"), Some(&Value::from("srv")));
        let machine = format!("{}abc", zeron_proto::CLOUD_DEVICE_PREFIX);
        let cloud = subject("codex", "Codex", &machine, Some("mac"));
        assert_eq!(cloud.field("place"), Some(&Value::from("cloud")));
        assert_eq!(cloud.field("device"), Some(&Value::Nil));
    }

    #[test]
    fn a_login_starts_for_the_chat_s_agent_on_its_device() {
        assert_eq!(start_params("cursor", None), json!({ "harness": "cursor" }));
        assert_eq!(start_params("cursor", Some("srv")), json!({ "harness": "cursor", "targetDeviceId": "srv" }));
        // An agent with a login per provider starts its first.
        assert_eq!(start_params("pi", Some("cloud")), json!({ "harness": "pi", "provider": "openai-codex", "targetDeviceId": "cloud" }));
    }

    #[test]
    fn one_sign_in_a_chat_and_only_its_latest_is_heard() {
        let mut flows = Flows::default();
        assert!(row(&flows, "c1").is_none());
        let first = flows.begin("c1", Some("srv".into()));
        assert_eq!(field(&row(&flows, "c1"), "step"), Value::from("waiting"));
        assert_eq!(field(&row(&flows, "c1"), "page"), Value::Bool(false));
        // Started again: the first one's news is dropped.
        let second = flows.begin("c1", Some("srv".into()));
        assert!(!flows.set("c1", first, Step::Failed("lost")));
        assert_eq!(field(&row(&flows, "c1"), "step"), Value::from("waiting"));
        assert!(flows.set("c1", second, Step::Done));
        assert_eq!(field(&row(&flows, "c1"), "step"), Value::from("done"));
        // Another chat's is its own.
        assert!(row(&flows, "c2").is_none());
        let other = flows.begin("c2", None);
        assert!(flows.set("c2", other, Step::Failed("start")));
        assert_eq!(field(&row(&flows, "c2"), "step"), Value::from("failed"));
        assert_eq!(field(&row(&flows, "c2"), "why"), Value::from("start"));
        assert_eq!(field(&row(&flows, "c1"), "step"), Value::from("done"));
    }

    #[test]
    fn cancelling_gives_the_engine_s_login_up_and_the_card_back() {
        let mut flows = Flows::default();
        // Before the engine has answered: nothing of its to cancel yet.
        let attempt = flows.begin("c1", Some("srv".into()));
        assert_eq!(flows.cancel("c1"), None);
        assert!(row(&flows, "c1").is_none());
        // What the start then says is no longer this chat's.
        assert!(flows.current("c1", attempt).is_none());
        // Once it has: that login, on its device.
        let attempt = flows.begin("c1", Some("srv".into()));
        flows.current("c1", attempt).unwrap().login = Some(Login::Agent("l1".into()));
        assert_eq!(flows.cancel("c1"), Some((Login::Agent("l1".into()), Some("srv".into()))));
        assert!(row(&flows, "c1").is_none());
        assert!(!flows.set("c1", attempt, Step::Done));
        // One that's over has none to cancel.
        let attempt = flows.begin("c1", None);
        flows.current("c1", attempt).unwrap().login = Some(Login::Agent("l2".into()));
        assert!(flows.set("c1", attempt, Step::Done));
        assert_eq!(flows.cancel("c1"), None);
        assert_eq!(flows.cancel("never"), None);
    }

    /// A Cursor chat's CLI login is the CLI's to give up, on its device;
    /// once over, there's none.
    #[test]
    fn cancelling_a_cursor_cli_sign_in_gives_the_cli_s_login_up() {
        let mut flows = Flows::default();
        let attempt = flows.begin("c1", Some("srv".into()));
        flows.current("c1", attempt).unwrap().login = Some(Login::CursorCli);
        assert_eq!(flows.cancel("c1"), Some((Login::CursorCli, Some("srv".into()))));
        assert!(!flows.set("c1", attempt, Step::Done));
        let attempt = flows.begin("c1", None);
        flows.current("c1", attempt).unwrap().login = Some(Login::CursorCli);
        assert!(flows.set("c1", attempt, Step::Failed("failed")));
        assert_eq!(flows.cancel("c1"), None);
    }

    /// crates/harness cursor_source.rs's `of_session`: a resumed session
    /// says its source; a fresh chat's is the device's choice.
    #[test]
    fn a_cursor_chat_signs_in_where_it_runs() {
        assert!(!cursor_uses_cli(Some("agent-18990d21-31ee-4e10-8280-69b0371e1e48"), Some("cli")));
        assert!(cursor_uses_cli(Some("6112710f-3399-42c0-a355-3170f93805db"), Some("sdk")));
        assert!(cursor_uses_cli(None, Some("cli")));
        assert!(cursor_uses_cli(Some(""), Some("cli")));
        assert!(!cursor_uses_cli(None, Some("sdk")));
        assert!(cursor_uses_cli(None, None));
    }

    /// The page has the login's secret in its address: the scripts are told
    /// there is one, and a code to check, and nothing else.
    #[test]
    fn the_page_s_address_never_reaches_the_scripts() {
        let mut flows = Flows::default();
        let attempt = flows.begin("c1", None);
        let flow = flows.current("c1", attempt).unwrap();
        flow.login = Some(Login::Agent("login-id-secret".into()));
        flow.page = Some("https://auth.example.com/authorize?state=secret-state".into());
        flow.code = Some("ABCD-1234".into());
        let shown = row(&flows, "c1");
        assert_eq!(field(&shown, "page"), Value::Bool(true));
        assert_eq!(field(&shown, "code"), Value::from("ABCD-1234"));
        let said = format!("{:?}", flows.value());
        assert!(!said.contains("secret"), "{said}");
        assert!(!said.contains("https://"), "{said}");
        assert_eq!(flows.page("c1").as_deref(), Some("https://auth.example.com/authorize?state=secret-state"));
        // Over, it's forgotten here too.
        assert!(flows.set("c1", attempt, Step::Failed("failed")));
        assert_eq!(flows.page("c1"), None);
        assert_eq!(field(&row(&flows, "c1"), "page"), Value::Bool(false));
        assert_eq!(field(&row(&flows, "c1"), "code"), Value::Nil);
    }

    #[test]
    fn a_failure_is_a_word_never_the_engine_s_text() {
        assert_eq!(why("offline", "start"), "offline");
        assert_eq!(why("device unreachable", "lost"), "offline");
        assert_eq!(why("login failed: token sk-secret rejected", "start"), "start");
        assert_eq!(why("no such login", "lost"), "lost");
    }
}
