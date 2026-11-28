//! `sleep`: hand a wake-up time to Zeron and end the turn.
//!
//! The description is long on purpose. A model's instinct after scheduling a
//! wait is to wait, which holds the process this tool exists to release, so
//! the "end your turn" instruction appears here and again in the reply. The
//! same goes for the reply-cancels-it rule: a sleep looks like a promise kept
//! unconditionally, and a model that answers a follow-up mid-wait goes on
//! planning around a wake that was dropped the moment the user typed.
//!
//! The grammar (`2h`, RFC 3339, …) is parsed here; the clock is not. A
//! duration goes to the engine as milliseconds and is measured from the moment
//! the record is written, not from whenever this process read its clock.

use serde_json::{Value, json};
use zeron_proto::chat_wait::ChatWait;
use zeron_proto::sleep::{
    MAX_REASON_CHARS, MAX_WAKE_PROMPT_CHARS, SleepResult, parse_duration_ms, parse_until_ms,
    sanitize_note,
};
use zeron_rpc::methods;

use crate::tools::{ToolDef, Tools};

pub const NAME: &str = "sleep";

pub fn def() -> ToolDef {
    ToolDef {
        name: NAME,
        description: "Sleep for a while and have Zeron wake you up. Use this for ANY wait longer than a few seconds: a deploy or CI run to finish, a rate limit to reset, a nightly job, a scheduled check, another chat finishing its work (untilChats), or the user asking you to do something later. Do NOT use a shell sleep, a polling loop, or a long-running command to wait: those hold the whole agent process open for the entire wait and die if the machine sleeps or Zeron restarts. This tool holds nothing. Zeron stores the wake time on disk, you end your turn, your process is freed, and at that time Zeron sends you a new prompt containing your reason and any note you leave, including after a reboot (you are told how late the wake is). AFTER CALLING THIS, END YOUR TURN: say what you are waiting for and stop. Do not poll or keep working; nothing makes the wake arrive sooner. With untilChats, Zeron wakes you as soon as any of those chats ends a turn, with its last message, or at the backstop (duration/until, default 2h) if none does; use this instead of polling get_chat or blocking in wait_for_turn. Replies you asked for with send_message or create_chat (reply: push) arrive on their own and need no sleep. One sleep per chat: calling it again replaces the pending one, and cancel: true drops it. A reply from the user also drops it: their message is the next thing to do, so the pending wake is cancelled silently and will NEVER arrive. Never assume a sleep survived a reply; if you still want the timer after answering them, call this again. If you need the human NOW, use notify_user; sleeping is for waits that resolve on their own.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "duration": {
                    "type": "string",
                    "description": "How long to sleep: 30s, 5m, 2h, 1d, or 1h30m. A bare number means seconds. Max 7 days. Use this unless you need a specific clock time."
                },
                "until": {
                    "type": "string",
                    "description": "Absolute wake time instead of duration: RFC 3339 (2026-08-16T18:30:00Z), a local timestamp (2026-08-16 18:30), or epoch milliseconds."
                },
                "untilChats": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Wake when any of these chats (id, unique prefix, or exact title) ends a turn. duration/until then sets the backstop; it defaults to 2h."
                },
                "reason": {
                    "type": "string",
                    "description": "One line on what you are waiting for (e.g. \"the staging deploy to finish\"). Shown to the user while you sleep and handed back to you on waking."
                },
                "wakePrompt": {
                    "type": "string",
                    "description": "A note to your future self, delivered verbatim when you wake: the state and next step you would otherwise have to rediscover. Alias: note."
                },
                "cancel": {
                    "type": "boolean",
                    "description": "Set true to cancel this chat's pending sleep instead of scheduling one. Takes no other arguments."
                }
            }
        }),
    }
}

/// The chat references in `untilChats` (or its aliases): an array, or one
/// string.
pub fn chat_refs(args: &Value) -> Vec<String> {
    let value = ["untilChats", "until_chats", "untilChat", "chats"]
        .iter()
        .find_map(|key| args.get(*key));
    let refs: Vec<&str> = match value {
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect(),
        Some(Value::String(one)) => vec![one.as_str()],
        _ => Vec::new(),
    };
    refs.into_iter()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The engine's `Sleep` params: the grammar resolved, the clock left to the
/// engine (`untilMs` is absolute, so it is safe to resolve here).
pub fn params(args: &Value, chat_id: &str, until_chats: Vec<ChatWait>) -> Result<Value, String> {
    let text = |keys: &[&str]| -> Option<String> {
        keys.iter()
            .find_map(|key| args.get(*key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    if args.get("cancel").and_then(Value::as_bool) == Some(true) {
        return Ok(json!({ "chatId": chat_id, "cancel": true }));
    }
    let duration_ms = text(&["duration", "for", "sleep"])
        .map(|raw| parse_duration_ms(&raw))
        .transpose()?;
    let until_ms = text(&["until", "at", "wakeAt", "wake_at"])
        .map(|raw| parse_until_ms(&raw))
        .transpose()?;
    if duration_ms.is_none() && until_ms.is_none() && until_chats.is_empty() {
        return Err(
            "duration, until, or untilChats is required (e.g. duration: \"2h\"), or cancel: true"
                .into(),
        );
    }
    // A chat wait with no reason says what it waits on: the user sees the
    // reason while the chat sleeps.
    let default_reason = (!until_chats.is_empty()).then(|| {
        let labels: Vec<String> = until_chats.iter().map(ChatWait::label).collect();
        format!("{} to finish", labels.join(" or "))
    });
    let reason = text(&["reason", "why", "waitingFor", "waiting_for"])
        .or(default_reason)
        .map(|raw| sanitize_note(&raw, "reason", MAX_REASON_CHARS))
        .transpose()?;
    let wake_prompt = text(&["wakePrompt", "wake_prompt", "note", "prompt"])
        .map(|raw| sanitize_note(&raw, "wakePrompt", MAX_WAKE_PROMPT_CHARS))
        .transpose()?;
    let mut params = json!({ "chatId": chat_id });
    if let Some(ms) = duration_ms {
        params["durationMs"] = json!(ms);
    } else if let Some(ms) = until_ms {
        params["untilMs"] = json!(ms);
    }
    if let Some(reason) = reason {
        params["reason"] = json!(reason);
    }
    if let Some(prompt) = wake_prompt {
        params["wakePrompt"] = json!(prompt);
    }
    if !until_chats.is_empty() {
        params["untilChats"] = json!(until_chats);
    }
    Ok(params)
}

/// Replies with prose, not JSON: the "end your turn" line has to be the thing
/// the model reads.
pub async fn call(tools: &Tools, args: Value) -> Result<Value, String> {
    let chat_id = tools.zeron.origin().chat_id.as_deref().ok_or(
        "sleep needs the chat it runs in (ZERON_CHAT_ID), which only a server Zeron starts for a chat has",
    )?;
    let mut until_chats = Vec::new();
    if args.get("cancel").and_then(Value::as_bool) != Some(true) {
        for chat_ref in chat_refs(&args) {
            until_chats.push(
                tools
                    .chat_wait(&chat_ref)
                    .await
                    .map_err(|e| format!("untilChats: {e}"))?,
            );
        }
    }
    let params = params(&args, chat_id, until_chats)?;
    let reply = tools
        .zeron
        .call(methods::SLEEP, params)
        .await
        .map_err(|e| e.to_string())?;
    let result: SleepResult =
        serde_json::from_value(reply).map_err(|e| format!("unexpected Sleep reply: {e}"))?;
    let now = chrono::Utc::now().timestamp_millis();
    Ok(Value::String(result.to_tool_text(now)))
}
