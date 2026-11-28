//! `computer_use`: an agent asks to control this Mac (screenshots, the
//! pointer, the keyboard), and the person at it says yes or no. (The GPUI
//! app's crates/ui/src/computer_use.rs; the engine's half is
//! crates/engine/src/computer_use.)
//!
//! Saying yes is the one thing here no script of the main window can do.
//! The engine keeps approval off every RPC (an agent's own shell can dial
//! the IPC port) and takes it only on its desktop socket, from the app's own
//! process. In this app that process also runs the main window's scripts,
//! which plugins and templates may stand in for, so Approve lives in a
//! window of its own (`ui/computer_use_consent.luau`, as installing a
//! template does: src/plugins/template_consent.rs): a host with no plugins
//! and no templates, the only one holding `fork.computer_use.decide`. The
//! main window can open it (`fork.computer_use.review`) and take power away
//! (Deny, Revoke), but never grant it.
//!
//! Main windows:
//!   shared `fork.computer_use`   { pending = { { id, chat, reason, at } },
//!                  approved = { chat ids } }, as this device's engine
//!                  lists them (`WatchComputerUse`; it isn't forwarded: only
//!                  the host's own desktop approves)
//!   action `fork.computer_use.review`  (request id) the consent window for
//!                  that request, if it's still waiting
//!   action `fork.computer_use.answer`  ({ op = "deny" | "revoke", chat,
//!                  request? }) → true. Errors: "not_here" (no longer
//!                  waiting, or the engine wouldn't take it from this app),
//!                  "failed"; refused to a template in preview
//!
//! The consent window:
//!   shared `fork.computer_use.consent`  { request = { id, chat, title,
//!                  reason }?, busy, error? ("not_here") }: the request it
//!                  was opened for, its chat's title as the engine has it
//!   action `fork.computer_use.decide`   ({ allow }) the answer for that
//!                  request, and no other: which request is kept here, not
//!                  passed by the script. Taken, the window closes
//!   actions `appearance`, `close`
//!
//! The answer goes over `{data dir}/computer-use.sock`, one JSON line
//! (`{"op","chatId","requestId"}` → `{"ok"}`), which the engine answers only
//! for a peer that is the app: the same user, an executable beside its own,
//! not one of its descendants. A development build beside no engine
//! (`apps/zgx/target` against the workspace's) is refused, rightly: run it
//! with the engine copied beside it (`ZERON_ZGX_ENGINE_BIN`) to try this.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde_json::{Value as Json, json};
use zgx_desktop::{WindowContext, WindowFactory, WindowHandle, WindowOptions};
use zgx_script::{ScriptHost, Shared, Value};

use super::{Published, field, list};
use crate::auth::text;
use crate::engine::{self, rpc::Watch};

/// The consent window, in points.
const SIZE: (f64, f64) = (460., 400.);
const SOCKET: &str = "computer-use.sock";
/// How long the engine has to answer (its own client's patience).
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone, Debug, Default, PartialEq)]
struct Request {
    id: String,
    chat: String,
    reason: String,
    at: f64,
}

#[derive(Default)]
struct Heard {
    pending: Vec<Request>,
    approved: Vec<String>,
}

struct Open {
    window: WindowHandle,
    /// The request the window answers.
    request: Rc<RefCell<Request>>,
    shown: Rc<RefCell<Option<Shared>>>,
}

struct State {
    published: Published,
    heard: RefCell<Heard>,
    watch: RefCell<Option<Watch>>,
    windows: RefCell<Option<WindowFactory>>,
    open: RefCell<Option<Open>>,
}

thread_local! {
    static STATE: Rc<State> = Rc::new(State {
        published: Published::new("fork.computer_use", shown(&Heard::default())),
        heard: RefCell::default(),
        watch: RefCell::default(),
        windows: RefCell::default(),
        open: RefCell::default(),
    });
}

pub fn install(cx: &mut WindowContext, host: &ScriptHost) {
    let state = STATE.with(Rc::clone);
    *state.windows.borrow_mut() = Some(cx.windows.clone());
    if state.published.install(host) {
        let weak = Rc::downgrade(&state);
        engine::get().on_connect(move |rpc| {
            let Some(state) = weak.upgrade() else { return };
            let (on_item, on_end) = (weak.clone(), weak.clone());
            let watch = rpc.watch_ending(
                "WatchComputerUse",
                json!({}),
                move |frame| {
                    if let Some(state) = on_item.upgrade() {
                        state.heard(heard(&frame));
                    }
                },
                // (Its engine gone: nothing waits on this desktop until the
                // next connection lists it again.)
                move |_| {
                    if let Some(state) = on_end.upgrade() {
                        state.heard(Heard::default());
                    }
                },
            );
            *state.watch.borrow_mut() = Some(watch);
        });
    }
    let reviewing = state.clone();
    host.action("fork.computer_use.review", move |request| reviewing.review(&text(&request)));
    host.async_action("fork.computer_use.answer", |args| {
        let refused = crate::plugins::preview::refuse("fork.computer_use.answer");
        let (op, chat, request) = (field(&args, "op"), field(&args, "chat"), field(&args, "request"));
        async move {
            refused?;
            // (Never the word that approves: that is the consent window's
            // alone.)
            let op = match op.as_deref() {
                Some("deny") => "deny",
                Some("revoke") => "revoke",
                _ => return Err("failed".to_string()),
            };
            let chat = chat.ok_or("failed")?;
            match answer(op, chat, request.unwrap_or_default()).await {
                true => Ok(Value::Bool(true)),
                false => Err("not_here".to_string()),
            }
        }
    });
}

/// The engine's frame as this module keeps it.
fn heard(frame: &Json) -> Heard {
    let text = |value: &Json| value.as_str().unwrap_or("").to_owned();
    let pending = frame["pending"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| Request {
            id: text(&r["requestId"]),
            chat: text(&r["chatId"]),
            reason: text(&r["reason"]).trim().to_owned(),
            at: r["requestedAtMs"].as_f64().unwrap_or(0.),
        })
        .filter(|r| !r.id.is_empty() && !r.chat.is_empty())
        .collect();
    let approved = frame["approved"].as_array().into_iter().flatten().map(text).filter(|chat| !chat.is_empty()).collect();
    Heard { pending, approved }
}

/// What the main windows' scripts are shown.
fn shown(heard: &Heard) -> Value {
    Value::record([
        (
            "pending",
            list(heard.pending.iter().map(|r| {
                Value::record([
                    ("id", Value::from(r.id.as_str())),
                    ("chat", Value::from(r.chat.as_str())),
                    ("reason", Value::from(r.reason.as_str())),
                    ("at", Value::Num(r.at)),
                ])
            })),
        ),
        ("approved", list(heard.approved.iter().map(|chat| Value::from(chat.as_str())))),
    ])
}

/// What the consent window's script is shown.
fn sheet(request: Option<&Request>, busy: bool, error: Option<&str>) -> Value {
    let mut fields = vec![("busy", Value::from(busy))];
    if let Some(r) = request {
        let title = crate::chat::title_of(&r.chat).unwrap_or_default();
        fields.push((
            "request",
            Value::record([
                ("id", Value::from(r.id.as_str())),
                ("chat", Value::from(r.chat.as_str())),
                ("title", Value::from(title.as_str())),
                ("reason", Value::from(r.reason.as_str())),
            ]),
        ));
    }
    if let Some(error) = error {
        fields.push(("error", Value::from(error)));
    }
    Value::record(fields)
}

impl State {
    fn heard(&self, next: Heard) {
        self.published.set(shown(&next));
        // The request the consent window shows answered elsewhere, or
        // withdrawn: nothing is left for it to decide.
        let gone = self.open.borrow().as_ref().is_some_and(|open| !next.pending.contains(&open.request.borrow()));
        *self.heard.borrow_mut() = next;
        if gone {
            // (Let go before it closes: its closing looks here too.)
            let open = self.open.borrow_mut().take();
            if let Some(open) = open {
                open.window.close();
            }
        }
    }

    /// The consent window for waiting request `id`: the one there is, shown
    /// that request, else a new one.
    fn review(self: &Rc<Self>, id: &str) {
        let Some(request) = self.heard.borrow().pending.iter().find(|r| r.id == id).cloned() else {
            return;
        };
        if let Some(open) = &*self.open.borrow() {
            *open.request.borrow_mut() = request.clone();
            if let Some(shared) = &*open.shown.borrow() {
                shared.set(sheet(Some(&request), false, None));
            }
            open.window.set_visible(true);
            open.window.request_focus();
            return;
        }
        let Some(windows) = self.windows.borrow().clone() else { return };
        let request = Rc::new(RefCell::new(request));
        let slot: Rc<RefCell<Option<Shared>>> = Rc::default();
        let (weak, asked, shown) = (Rc::downgrade(self), request.clone(), slot.clone());
        let options = WindowOptions { resizable: false, ..crate::zeron_window(SIZE.0, SIZE.1) };
        let window = windows.open(options, move |cx| {
            let host = consent_host(cx, asked.clone(), shown.clone());
            // (`ZERON_ZGX_COMPUTER_USE_REVIEW`, development: devtools are
            // this window's.)
            crate::serve_sheet(cx, host, "computer_use_consent.luau", crate::dev::switch("ZERON_ZGX_COMPUTER_USE_REVIEW").is_some());
            let weak = weak.clone();
            cx.on_closed(move || {
                if let Some(state) = weak.upgrade() {
                    state.open.borrow_mut().take();
                }
            });
        });
        *self.open.borrow_mut() = Some(Open { window, request, shown: slot });
    }
}

/// The consent window's host: Zeron's own scripts alone, and the one
/// action that approves.
fn consent_host(cx: &mut WindowContext, request: Rc<RefCell<Request>>, slot: Rc<RefCell<Option<Shared>>>) -> ScriptHost {
    let host = ScriptHost::new(&cx.ui.runtime, crate::ui_dir().join("computer_use_consent.luau")).app_id(crate::APP_ID);
    host.window_chrome(cx.window_info.titlebar_area.clone(), cx.window_info.controls.clone());
    host.window_zoom(&cx.ui);
    crate::transparency::install(cx, &host);
    let shared = host.shared("fork.computer_use.consent", sheet(Some(&request.borrow()), false, None));
    *slot.borrow_mut() = Some(shared.clone());
    let window = cx.window.clone();
    host.action("appearance", move |value| {
        crate::set_appearance(
            &window,
            match value {
                Value::Bool(dark) => Some(dark),
                _ => None,
            },
        )
    });
    let window = cx.window.clone();
    host.action("close", move |_| window.close());

    // The person's answer, for the request this window was opened for (kept
    // here: the script says only yes or no). Taken, the window closes; the
    // chat's page follows the engine's list.
    let window = cx.window.clone();
    host.action("fork.computer_use.decide", move |arg| {
        let allow = arg.field("allow").is_some_and(Value::truthy);
        let asked = request.borrow().clone();
        eprintln!("zeron-zgx: computer use: chat {} {}", asked.chat, if allow { "approved" } else { "denied" });
        shared.set(sheet(Some(&asked), true, None));
        let (window, out) = (window.clone(), shared.clone());
        engine::get().spawn(async move {
            match answer(if allow { "approve" } else { "deny" }, asked.chat.clone(), asked.id.clone()).await {
                true => window.close(),
                false => {
                    out.set(sheet(Some(&asked), false, Some("not_here")));
                }
            }
        });
    });
    host
}

/// One answer to this app's engine, off the interface's thread. False when
/// the engine refused it, has no such request, or can't be reached.
async fn answer(op: &'static str, chat: String, request: String) -> bool {
    let Some(dir) = engine::data_dir() else { return false };
    let (tx, mut rx) = zgx::task::latest();
    std::thread::spawn(move || {
        let taken = send(&socket_path(&dir), op, &chat, &request);
        if let Err(error) = &taken {
            eprintln!("zeron-zgx: computer use: the engine's desktop socket: {error}");
        }
        tx.send(taken.unwrap_or(false));
    });
    rx.recv().await.unwrap_or(false)
}

fn socket_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SOCKET)
}

/// The engine's desktop socket protocol (crates/engine/src/computer_use/
/// desktop_socket.rs `send`): one request a connection. Blocking.
fn send(socket: &Path, op: &str, chat: &str, request: &str) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use std::io::{BufRead, BufReader, Write};
        let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(PATIENCE))?;
        stream.set_write_timeout(Some(PATIENCE))?;
        let mut line = serde_json::to_vec(&json!({ "op": op, "chatId": chat, "requestId": request }))?;
        line.push(b'\n');
        stream.write_all(&line)?;
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply)?;
        Ok(serde_json::from_str::<Json>(&reply).is_ok_and(|reply| reply["ok"] == true))
    }
    #[cfg(not(unix))]
    {
        let _ = (socket, op, chat, request, PATIENCE);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(value: &Value, key: &str) -> String {
        value.field(key).map(text).unwrap_or_default()
    }

    /// The engine's list as the scripts see it: each waiting request with
    /// its chat and reason, and the chats approved.
    #[test]
    fn the_engines_list_reads_as_requests_and_approved_chats() {
        let frame = json!({
            "pending": [
                { "requestId": "r-1", "chatId": "c-1", "reason": " Check the login page renders. ", "requestedAtMs": 7 },
                { "requestId": "", "chatId": "c-9", "reason": "no id", "requestedAtMs": 8 },
            ],
            "approved": ["c-2", ""],
        });
        let heard = heard(&frame);
        assert_eq!(heard.pending.len(), 1);
        assert_eq!(heard.approved, ["c-2"]);
        let shown = shown(&heard);
        let pending = shown.field("pending").unwrap().list();
        assert_eq!(get(&pending[0], "id"), "r-1");
        assert_eq!(get(&pending[0], "chat"), "c-1");
        assert_eq!(get(&pending[0], "reason"), "Check the login page renders.");
        assert_eq!(pending[0].field("at").and_then(Value::as_f64), Some(7.));
        let approved: Vec<String> = shown.field("approved").unwrap().list().iter().map(text).collect();
        assert_eq!(approved, ["c-2"]);
        // An engine that's gone lists nothing.
        let none = super::shown(&super::heard(&json!(null)));
        assert!(none.field("pending").unwrap().list().is_empty());
        assert!(none.field("approved").unwrap().list().is_empty());
    }

    /// The consent sheet shows the request it was opened for; an answer the
    /// engine didn't take says so.
    #[test]
    fn the_sheet_shows_its_request_and_what_went_wrong() {
        let request = Request { id: "r-1".into(), chat: "c-1".into(), reason: "Check it.".into(), at: 1. };
        let asked = sheet(Some(&request), false, None);
        assert!(matches!(asked.field("busy"), Some(Value::Bool(false))));
        assert_eq!(get(asked.field("request").unwrap(), "id"), "r-1");
        assert_eq!(get(asked.field("request").unwrap(), "reason"), "Check it.");
        assert!(asked.field("error").is_none());
        let refused = sheet(Some(&request), false, Some("not_here"));
        assert_eq!(get(&refused, "error"), "not_here");
    }

    /// The main window's action never approves: only "deny" and "revoke"
    /// are words it knows.
    #[test]
    fn the_main_windows_action_has_no_approve() {
        let source = include_str!("computer_use.rs");
        let action = &source[source.find("host.async_action(\"fork.computer_use.answer\"").unwrap()..];
        let action = &action[..action.find("\n    });").unwrap()];
        assert!(action.contains("Some(\"deny\") => \"deny\"") && action.contains("Some(\"revoke\") => \"revoke\""));
        assert!(!action.contains("\"approve\""), "the main window's action can approve");
        assert!(action.contains("preview::refuse(\"fork.computer_use.answer\")"));
    }

    /// The engine's socket, spoken as its own client speaks it: one JSON
    /// line out, `{"ok"}` back; an engine that refuses, or isn't there, is
    /// an answer not taken.
    #[cfg(unix)]
    #[test]
    fn an_answer_is_one_line_on_the_engines_desktop_socket() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let path = socket_path(dir.path());
        assert_eq!(path, dir.path().join("computer-use.sock"));
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for ok in [true, false] {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                asked.push(serde_json::from_str::<Json>(&line).unwrap());
                (&stream).write_all(format!("{{\"ok\":{ok}}}\n").as_bytes()).unwrap();
            }
            asked
        });
        assert!(send(&path, "approve", "c-1", "r-1").unwrap());
        assert!(!send(&path, "revoke", "c-1", "").unwrap());
        let asked = server.join().unwrap();
        assert_eq!(asked[0], json!({ "op": "approve", "chatId": "c-1", "requestId": "r-1" }));
        assert_eq!(asked[1], json!({ "op": "revoke", "chatId": "c-1", "requestId": "" }));
        // No engine listening: an error, which `answer` reads as not taken.
        assert!(send(&dir.path().join("nothing.sock"), "deny", "c-1", "r-1").is_err());
    }
}
