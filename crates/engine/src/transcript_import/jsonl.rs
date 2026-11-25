//! Cursor agent-transcript JSONL: `{role, message: {content: [{type, text}]}}`.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use zeron_doc::MessageRole;

use super::ParsedMessage;
use super::map::{first_text, parts_from_content, parts_from_text};
use super::state::Lifecycle;

/// Messages plus whatever terminal state the transcript recorded for its last
/// turn. Cursor writes `{"type":"turn_ended","status":…}`; Claude Code flags a
/// failed turn with `isApiErrorMessage`.
pub struct ParsedTranscript {
    pub messages: Vec<ParsedMessage>,
    pub lifecycle: Lifecycle,
    /// The last git branch the transcript recorded.
    pub branch: Option<String>,
}

pub fn parse_file(path: &Path) -> Result<ParsedTranscript, String> {
    let file = File::open(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    parse_reader(BufReader::new(file), path)
}

pub fn parse_reader<R: BufRead>(reader: R, path: &Path) -> Result<ParsedTranscript, String> {
    let mut out = Vec::new();
    let mut lifecycle = Lifecycle::Unknown;
    let mut branch = None;
    for (ix, line) in reader.lines().enumerate() {
        let line = line.map_err(|e| format!("read {}: {e}", path.display()))?;
        if line.trim().is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(&line)
            .map_err(|e| format!("{}:{}: {e}", path.display(), ix + 1))?;
        if let Some(turn) = turn_lifecycle(&value) {
            lifecycle = turn;
        }
        if let Some(recorded) = super::branch::recorded(&value) {
            branch = Some(recorded);
        }
        if let Some(msg) = parse_line(&value, ix) {
            out.push(msg);
        }
    }
    Ok(ParsedTranscript {
        messages: out,
        lifecycle,
        branch,
    })
}

/// Terminal state of one turn, when the line records one. Later lines win, so
/// the transcript's last turn decides the chat's lifecycle.
fn turn_lifecycle(value: &serde_json::Value) -> Option<Lifecycle> {
    let kind = value
        .get("type")
        .or_else(|| value.get("role"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if kind == "turn_ended" {
        return Some(
            match value.get("status").and_then(|v| v.as_str()).unwrap_or("") {
                "error" => Lifecycle::Failed,
                "aborted" | "cancelled" | "canceled" => Lifecycle::Cancelled,
                // `success`, and older transcripts that wrote no status at all.
                _ => Lifecycle::Completed,
            },
        );
    }
    if value.get("isApiErrorMessage").and_then(|v| v.as_bool()) == Some(true) {
        return Some(Lifecycle::Failed);
    }
    None
}

pub fn parse_line(value: &serde_json::Value, ix: usize) -> Option<ParsedMessage> {
    if value.get("isMeta").and_then(|v| v.as_bool()) == Some(true) {
        return None;
    }
    let kind = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match kind {
        "queue-operation" | "attachment" | "last-prompt" | "session_meta" | "turn_ended" => {
            return None;
        }
        _ => {}
    }

    let payload = value.get("payload").unwrap_or(value);
    let role = role_of(value).or_else(|| role_of(payload))?;
    let message = value.get("message").unwrap_or(payload);
    let content = message
        .get("content")
        .or_else(|| payload.get("content"))
        .unwrap_or(message);
    let (mut parts, spawn_child_ids) = parts_from_content(role, content, &format!("jsonl-{ix}"));
    if parts.is_empty() {
        let fallback = first_nonempty([
            message
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            payload
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        ]);
        parts = parts_from_text(role, &fallback, &format!("jsonl-{ix}"));
    }
    if parts.is_empty() {
        return None;
    }
    Some(ParsedMessage {
        id: format!("jsonl-{ix}"),
        role,
        text: first_text(&parts),
        parts,
        created_ms: timestamp_of(value).or_else(|| timestamp_of(payload)),
        spawn_child_ids,
    })
}

fn role_of(value: &serde_json::Value) -> Option<MessageRole> {
    let named = value.get("role").and_then(|v| v.as_str()).unwrap_or("");
    match named {
        "user" => return Some(MessageRole::User),
        "assistant" => return Some(MessageRole::Assistant),
        _ => {}
    }
    match value.get("type").and_then(|v| v.as_str()).unwrap_or("") {
        "user" | "user_message" => Some(MessageRole::User),
        "assistant" | "agent_message" => Some(MessageRole::Assistant),
        "event_msg" => match value
            .get("payload")
            .and_then(|p| p.get("type"))
            .and_then(|v| v.as_str())
        {
            Some("user_message") => Some(MessageRole::User),
            Some("agent_message") => Some(MessageRole::Assistant),
            _ => None,
        },
        _ => None,
    }
}

fn timestamp_of(value: &serde_json::Value) -> Option<i64> {
    value
        .get("createdAt")
        .or_else(|| value.get("timestamp"))
        .and_then(json_ts_ms)
}

fn first_nonempty<const N: usize>(parts: [String; N]) -> String {
    parts
        .into_iter()
        .find(|s| !s.trim().is_empty())
        .unwrap_or_default()
}

fn json_ts_ms(v: &serde_json::Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return Some(if n < 1_000_000_000_000 { n * 1000 } else { n });
    }
    if let Some(s) = v.as_str() {
        return chrono::DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|dt| dt.timestamp_millis());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_doc::MessagePart;

    #[test]
    fn parses_agent_transcript_shape() {
        let body = r#"
{"role":"user","message":{"content":[{"type":"text","text":"Fix the sidebar"}]}}
{"role":"assistant","message":{"content":[{"type":"text","text":"I'll take a look."},{"type":"tool_use","name":"Read","input":{}}]}}
{"role":"turn_ended"}
"#;
        let parsed = parse_reader(body.as_bytes(), Path::new("t.jsonl")).unwrap();
        let msgs = parsed.messages;
        assert_eq!(parsed.lifecycle, Lifecycle::Completed);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, MessageRole::User);
        assert_eq!(msgs[0].text, "Fix the sidebar");
        assert_eq!(msgs[1].role, MessageRole::Assistant);
        assert_eq!(msgs[1].text, "I'll take a look.");
        assert!(
            msgs[1]
                .parts
                .iter()
                .any(|p| matches!(p, MessagePart::Tool { .. }))
        );
    }

    #[test]
    fn parses_claude_code_shape() {
        let body = r#"
{"type":"queue-operation","operation":"enqueue"}
{"type":"user","isMeta":true,"message":{"role":"user","content":"ignore"}}
{"type":"user","timestamp":"2026-08-10T15:16:49.241Z","message":{"role":"user","content":"Ship the importer"}}
{"type":"assistant","timestamp":"2026-08-10T15:16:49.291Z","message":{"role":"assistant","content":[{"type":"text","text":"Shipped."}]}}
"#;
        let msgs = parse_reader(body.as_bytes(), Path::new("claude.jsonl"))
            .unwrap()
            .messages;
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].text, "Ship the importer");
        assert_eq!(msgs[1].text, "Shipped.");
    }

    #[test]
    fn the_last_recorded_branch_wins() {
        let body = r#"
{"type":"user","gitBranch":"main","message":{"role":"user","content":"Branch off"}}
{"type":"assistant","gitBranch":"fix/sidebar","message":{"role":"assistant","content":"Done."}}
{"type":"user","message":{"role":"user","content":"Thanks"}}
"#;
        let parsed = parse_reader(body.as_bytes(), Path::new("claude.jsonl")).unwrap();
        assert_eq!(parsed.branch.as_deref(), Some("fix/sidebar"));
    }

    #[test]
    fn last_turn_decides_the_lifecycle() {
        let cases = [
            (
                r#"{"type":"turn_ended","status":"success"}"#,
                Lifecycle::Completed,
            ),
            (
                r#"{"type":"turn_ended","status":"error"}"#,
                Lifecycle::Failed,
            ),
            (
                r#"{"type":"turn_ended","status":"aborted"}"#,
                Lifecycle::Cancelled,
            ),
        ];
        for (line, want) in cases {
            let body =
                format!("{{\"role\":\"user\",\"message\":{{\"content\":\"hi\"}}}}\n{line}\n");
            let parsed = parse_reader(body.as_bytes(), Path::new("t.jsonl")).unwrap();
            assert_eq!(parsed.lifecycle, want, "{line}");
        }
        let recovered = r#"{"type":"turn_ended","status":"error"}
{"type":"turn_ended","status":"success"}
"#;
        assert_eq!(
            parse_reader(recovered.as_bytes(), Path::new("t.jsonl"))
                .unwrap()
                .lifecycle,
            Lifecycle::Completed,
            "a later successful turn supersedes an earlier failure"
        );
        let never_ended = r#"{"role":"user","message":{"content":"hi"}}"#;
        assert_eq!(
            parse_reader(never_ended.as_bytes(), Path::new("t.jsonl"))
                .unwrap()
                .lifecycle,
            Lifecycle::Unknown
        );
    }

    #[test]
    fn claude_api_error_marks_the_turn_failed() {
        let body = r#"{"type":"user","message":{"role":"user","content":"hi"}}
{"type":"assistant","isApiErrorMessage":true,"error":"authentication_failed","message":{"role":"assistant","content":[{"type":"text","text":"API Error"}]}}
"#;
        let parsed = parse_reader(body.as_bytes(), Path::new("claude.jsonl")).unwrap();
        assert_eq!(parsed.lifecycle, Lifecycle::Failed);
    }

    #[test]
    fn parses_codex_rollout_shape() {
        let body = r#"
{"type":"session_meta","payload":{"id":"t1","cwd":"/tmp"}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"List files"}]}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}}
"#;
        let msgs = parse_reader(body.as_bytes(), Path::new("codex.jsonl"))
            .unwrap()
            .messages;
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, MessageRole::User);
        assert_eq!(msgs[0].text, "List files");
        assert_eq!(msgs[1].text, "done");
    }
}
