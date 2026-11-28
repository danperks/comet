//! Forge (`running-subagents-card`): what a side chat at work says of
//! itself, for the card under its parent's latest message
//! (ui/screens/chat/forge_running_children.luau): when its turn began, what
//! it is doing, its task's tag and its title apart.
//!
//! The rule is the GPUI app's `running_children.rs`: the activity is
//! `zeron_proto::view::live_activity` (live terminal work, else the reply it
//! is writing, never its brief), one line, clipped for a row. Which chats
//! are listed, their order and the card's words are the script's
//! (ui/screens/chat/forge_running_rules.luau), over the rows `sessions`
//! publishes: `src/sessions.rs` `child_row` puts this on a working one as
//! `forge_running`.

use serde_json::Value as Json;
use zeron_proto::Session;
use zgx_script::Value;

/// How much of its activity a row shows, in characters.
const ACTIVITY_CHARS: usize = 96;

/// A working side chat, as its row in the card reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Running {
    /// When its turn began, in Unix seconds, where its session says.
    started: Option<i64>,
    /// What it is doing, one line; empty when there's nothing to show yet.
    activity: String,
}

impl Running {
    /// `chat` (its entry in the chats list) and its session row, read once
    /// it's known to be working.
    pub(crate) fn of(chat: &Json, session: Option<&Session>) -> Self {
        Running {
            started: session.and_then(|s| s.started_at).map(|at| at.timestamp()),
            activity: activity_line(chat, session),
        }
    }

    /// Its record on the row: `{ started?, activity, tag?, title }`. `title`
    /// is the row's own; `start_worker`'s `t-NN` tag goes apart, so titles
    /// fit.
    pub(crate) fn value(&self, title: &str) -> Value {
        let (tag, rest) = zeron_proto::view::split_task_tag(title);
        Value::record([
            ("started", self.started.map_or(Value::Nil, |at| Value::Num(at as f64))),
            ("activity", Value::from(self.activity.as_str())),
            ("tag", tag.map_or(Value::Nil, Value::from)),
            ("title", Value::from(rest)),
        ])
    }
}

/// `zeron_proto::view::live_activity`, clipped for one row. (A chat entry
/// the engine's own type can't read says nothing, as one with nothing to
/// show.)
fn activity_line(chat: &Json, session: Option<&Session>) -> String {
    let Ok(chat) = serde_json::from_value::<zeron_proto::Chat>(chat.clone()) else {
        return String::new();
    };
    let Some(line) = zeron_proto::view::live_activity(&chat, session) else {
        return String::new();
    };
    match line.char_indices().nth(ACTIVITY_CHARS) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn chat(author: Option<&str>, preview: Option<&str>) -> Json {
        json!({
            "id": "kid",
            "deviceId": "dev",
            "title": "t-12: Fix the test",
            "archived": false,
            "parentChatId": "parent",
            "lastMessagePreview": preview,
            "lastMessageAuthor": author,
            "createdAt": "2026-07-19T12:00:00Z",
        })
    }

    fn session(started: Option<&str>, terminal: Option<Json>) -> Session {
        serde_json::from_value(json!({
            "chatId": "kid",
            "deviceId": "dev",
            "status": "working",
            "startedAt": started,
            "updatedAt": "2026-07-19T12:00:00Z",
            "terminalActivity": terminal,
        }))
        .expect("a session row")
    }

    fn field(value: &Value, name: &str) -> Option<String> {
        value.field(name).filter(|v| !matches!(v, Value::Nil)).map(crate::auth::text)
    }

    #[test]
    fn activity_is_never_the_prompt() {
        // Its brief alone so far: nothing to show.
        let brief = chat(Some("user"), Some("Fix the flaky test in ci.yml"));
        assert_eq!(Running::of(&brief, Some(&session(None, None))).activity, "");
        // A row an older engine wrote, without who said it: nothing either.
        let untagged = chat(None, Some("Fix the flaky test in ci.yml"));
        assert_eq!(Running::of(&untagged, None).activity, "");
        // What it is writing: its reply, on one line.
        let reply = chat(Some("assistant"), Some("Reading the\n  workflow file"));
        assert_eq!(Running::of(&reply, None).activity, "Reading the workflow file");
    }

    #[test]
    fn live_terminal_work_wins() {
        let terminal = json!({
            "terminalId": "t1",
            "report": { "id": "p1", "state": "working", "title": "cargo test", "message": "412 of 900" },
            "updatedAt": "2026-07-19T12:00:00Z",
        });
        let reply = chat(Some("assistant"), Some("Running the tests"));
        let running = Running::of(&reply, Some(&session(None, Some(terminal))));
        assert_eq!(running.activity, "cargo test · 412 of 900");
    }

    #[test]
    fn a_long_activity_is_clipped_for_its_row() {
        let long = "x".repeat(200);
        let running = Running::of(&chat(Some("assistant"), Some(&long)), None);
        assert_eq!(running.activity.chars().count(), ACTIVITY_CHARS + 1);
        assert!(running.activity.ends_with('…'));
        // (Cut at a word's end, the space before the mark goes.)
        let words = format!("{} tail of it", "y".repeat(ACTIVITY_CHARS - 1));
        let running = Running::of(&chat(Some("assistant"), Some(&words)), None);
        assert_eq!(running.activity, format!("{}…", "y".repeat(ACTIVITY_CHARS - 1)));
        // One that fits is whole.
        let short = Running::of(&chat(Some("assistant"), Some("Short.")), None);
        assert_eq!(short.activity, "Short.");
    }

    #[test]
    fn its_turn_s_start_and_its_tag_are_on_the_row() {
        let started = session(Some("2026-07-19T12:00:00Z"), None);
        let running = Running::of(&chat(None, None), Some(&started));
        let row = running.value("t-12: Fix the test");
        assert_eq!(row.field("started").and_then(Value::as_f64), Some(1_784_462_400.));
        assert_eq!(field(&row, "tag").as_deref(), Some("t-12"));
        assert_eq!(field(&row, "title").as_deref(), Some("Fix the test"));
        // No session yet, a title of its own: no start, no tag, the title whole.
        let row = Running::of(&chat(None, None), None).value("Look into the flake");
        assert_eq!(row.field("started").and_then(Value::as_f64), None);
        assert_eq!(field(&row, "tag"), None);
        assert_eq!(field(&row, "title").as_deref(), Some("Look into the flake"));
    }
}
