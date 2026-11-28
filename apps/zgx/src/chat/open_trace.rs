//! Forge (open-chat-trace): where opening a chat spends its time. A
//! developer's knob (the GPUI app's `ZERON_TRACE_OPEN_CHAT`, crates/ui
//! state.rs `trace_open_*`): with `ZERON_TRACE_OPEN_CHAT=1` each phase of
//! opening a chat is a line on stderr, with the milliseconds since the
//! click that asked for it:
//!
//! ```text
//! zeron-zgx: open-chat: select 0.0 ms (chat 4f2a…)
//! zeron-zgx: open-chat: rpc_subscribe 0.4 ms
//! zeron-zgx: open-chat: first_frame 38.2 ms
//! zeron-zgx: open-chat: messages_published 41.9 ms (212 rows)
//! zeron-zgx: open-chat: first_paint 58.3 ms
//! ```
//!
//! The phases are this app's pipeline, not the GPUI transcript's:
//! - `select`: `chat.open` reached the host for another chat (the click,
//!   as near as the host sees it);
//! - `rpc_subscribe`: its `WatchDocMessages` went out on the engine's
//!   connection (later, if there was none yet);
//! - `first_frame`: the watch's first frame came back;
//! - `messages_published`: its rows were first given to the window's
//!   scripts (`chat.messages`), and how many. A chat opened before has its
//!   kept rows published at once, ahead of `rpc_subscribe`;
//! - `first_paint`: the frame after the scripts took those rows
//!   (ui/screens/chat/forge_open_trace.luau, `chat.trace.painted`): they
//!   have been laid out and drawn. zgx has no paint hook to hear the draw
//!   itself, so this is at most a frame late.
//!
//! Each phase is said once an open, for the window's open chat (a lane's
//! chat isn't traced), and a new `select` starts over. Off, nothing here
//! runs past one read of a flag.

use std::cell::RefCell;
use std::time::Instant;

use zgx_script::ScriptHost;

const ENV: &str = "ZERON_TRACE_OPEN_CHAT";
/// The state the window's scripts read to know to report their paint.
const SHARED: &str = "forge.trace.open_chat";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    RpcSubscribe,
    FirstFrame,
    MessagesPublished,
    FirstPaint,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::RpcSubscribe => "rpc_subscribe",
            Phase::FirstFrame => "first_frame",
            Phase::MessagesPublished => "messages_published",
            Phase::FirstPaint => "first_paint",
        }
    }
}

/// One chat's opening, from its `select`.
struct Trace {
    chat: String,
    started: Instant,
    said: [bool; 4],
}

impl Trace {
    /// A chat asked for at `now`, and its first line.
    fn begin(chat: &str, now: Instant) -> (Self, String) {
        let line = format!("select 0.0 ms (chat {chat})");
        (Self { chat: chat.to_owned(), started: now, said: [false; 4] }, line)
    }

    /// `phase` reached at `now` for `chat` (none: whichever is open), and
    /// its line: once each, for the chat being traced, and a paint only once
    /// there are rows to have painted. `rows`: how many were published.
    fn reach(&mut self, phase: Phase, chat: Option<&str>, rows: Option<usize>, now: Instant) -> Option<String> {
        if chat.is_some_and(|chat| chat != self.chat) || self.said[phase as usize] {
            return None;
        }
        if phase == Phase::FirstPaint && !self.said[Phase::MessagesPublished as usize] {
            return None;
        }
        self.said[phase as usize] = true;
        let ms = now.saturating_duration_since(self.started).as_secs_f64() * 1000.;
        Some(match rows {
            Some(rows) => format!("{} {ms:.1} ms ({rows} rows)", phase.name()),
            None => format!("{} {ms:.1} ms", phase.name()),
        })
    }

    fn waits_for(&self, phase: Phase) -> bool {
        !self.said[phase as usize]
    }
}

thread_local! {
    /// The opening being traced (the window's thread's; none while the knob
    /// is off).
    static TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) };
}

/// Whether the knob is set (to anything but nothing or `0`), read once.
fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| knob(std::env::var_os(ENV).as_deref().and_then(|v| v.to_str())))
}

fn knob(value: Option<&str>) -> bool {
    value.is_some_and(|v| !v.is_empty() && v != "0")
}

fn say(line: String) {
    eprintln!("zeron-zgx: open-chat: {line}");
}

pub(super) fn install(host: &ScriptHost) {
    if !enabled() {
        return;
    }
    host.shared(SHARED, true);
    host.action("chat.trace.painted", |_| reached(Phase::FirstPaint, || None, None));
}

/// `chat.open` asked for `chat` (none: no chat), not the one open.
pub(super) fn select(chat: Option<&str>) {
    if !enabled() {
        return;
    }
    let trace = chat.map(|chat| {
        let (trace, line) = Trace::begin(chat, Instant::now());
        say(line);
        trace
    });
    TRACE.with(|slot| *slot.borrow_mut() = trace);
}

/// `phase` reached for the chat `chat()` says (asked only while a trace
/// still waits for that phase; none: the traced chat itself).
pub(super) fn reached(phase: Phase, chat: impl FnOnce() -> Option<String>, rows: Option<usize>) {
    if !enabled() {
        return;
    }
    let line = TRACE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let trace = slot.as_mut().filter(|trace| trace.waits_for(phase))?;
        let chat = chat();
        trace.reach(phase, chat.as_deref(), rows, Instant::now())
    });
    if let Some(line) = line {
        say(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn each_phase_is_said_once_with_the_milliseconds_since_the_click() {
        let t0 = Instant::now();
        let (mut trace, line) = Trace::begin("chat-1", t0);
        assert_eq!(line, "select 0.0 ms (chat chat-1)");
        assert_eq!(trace.reach(Phase::RpcSubscribe, Some("chat-1"), None, at(t0, 1)).as_deref(), Some("rpc_subscribe 1.0 ms"));
        assert_eq!(trace.reach(Phase::FirstFrame, Some("chat-1"), None, at(t0, 38)).as_deref(), Some("first_frame 38.0 ms"));
        assert_eq!(
            trace.reach(Phase::MessagesPublished, Some("chat-1"), Some(212), at(t0, 42)).as_deref(),
            Some("messages_published 42.0 ms (212 rows)")
        );
        assert_eq!(trace.reach(Phase::FirstPaint, None, None, at(t0, 58)).as_deref(), Some("first_paint 58.0 ms"));
        // Once each: a watch made again, the frames after the first, every
        // publish and frame from then on say nothing.
        for phase in [Phase::RpcSubscribe, Phase::FirstFrame, Phase::MessagesPublished, Phase::FirstPaint] {
            assert!(!trace.waits_for(phase));
            assert_eq!(trace.reach(phase, Some("chat-1"), Some(3), at(t0, 900)), None);
        }
    }

    #[test]
    fn another_chat_s_frames_and_rows_are_not_this_open_s() {
        let t0 = Instant::now();
        let (mut trace, _) = Trace::begin("chat-1", t0);
        // A lane's chat, watched beside it.
        assert_eq!(trace.reach(Phase::RpcSubscribe, Some("side"), None, at(t0, 1)), None);
        assert_eq!(trace.reach(Phase::MessagesPublished, Some("side"), Some(9), at(t0, 2)), None);
        assert!(trace.waits_for(Phase::RpcSubscribe));
        assert!(trace.waits_for(Phase::MessagesPublished));
        assert!(trace.reach(Phase::RpcSubscribe, Some("chat-1"), None, at(t0, 3)).is_some());
    }

    #[test]
    fn a_paint_counts_only_once_there_are_rows_to_have_painted() {
        let t0 = Instant::now();
        let (mut trace, _) = Trace::begin("chat-1", t0);
        // (The chat before it still showing, a frame drawn meanwhile.)
        assert_eq!(trace.reach(Phase::FirstPaint, None, None, at(t0, 5)), None);
        assert!(trace.waits_for(Phase::FirstPaint));
        // A chat opened before: its kept rows go out ahead of the watch.
        assert_eq!(
            trace.reach(Phase::MessagesPublished, Some("chat-1"), Some(40), at(t0, 6)).as_deref(),
            Some("messages_published 6.0 ms (40 rows)")
        );
        assert_eq!(trace.reach(Phase::FirstPaint, None, None, at(t0, 20)).as_deref(), Some("first_paint 20.0 ms"));
        assert_eq!(trace.reach(Phase::RpcSubscribe, Some("chat-1"), None, at(t0, 21)).as_deref(), Some("rpc_subscribe 21.0 ms"));
    }

    #[test]
    fn the_knob_is_on_for_anything_but_nothing_or_zero() {
        assert!(knob(Some("1")));
        assert!(knob(Some("true")));
        assert!(!knob(Some("0")));
        assert!(!knob(Some("")));
        assert!(!knob(None));
    }

    /// Off (as every test runs), nothing is kept and nothing asked.
    #[test]
    fn off_nothing_is_traced() {
        assert!(!enabled());
        select(Some("chat-1"));
        TRACE.with(|slot| assert!(slot.borrow().is_none()));
        reached(Phase::FirstFrame, || panic!("asked for the open chat while off"), None);
    }
}
