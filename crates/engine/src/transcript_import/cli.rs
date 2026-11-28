//! Cursor CLI sessions: `~/.cursor/chats/{cwdHash}/{sessionId}/`.
//!
//! Sidecar `meta.json` has title, cwd, timestamps. `store.db` holds a blob
//! store — plaintext JSON `{role, content}` messages plus encrypted merkle
//! nodes we skip (the plaintext copies already have user/assistant text).

use std::fs;
use std::path::Path;

use rusqlite::Connection;
use serde::Deserialize;
use zeron_doc::MessageRole;

use super::ParsedMessage;
use super::map::{first_text, parts_from_content};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliMeta {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub created_at_ms: Option<i64>,
    #[serde(default)]
    pub updated_at_ms: Option<i64>,
    #[serde(default)]
    pub has_conversation: Option<bool>,
    #[serde(default)]
    pub is_subagent: Option<bool>,
}

pub fn read_meta(session_dir: &Path) -> Option<CliMeta> {
    let path = session_dir.join("meta.json");
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn load_session(session_dir: &Path) -> Result<Vec<ParsedMessage>, String> {
    let db_path = session_dir.join("store.db");
    if !db_path.is_file() {
        return Err(format!("missing {}", db_path.display()));
    }
    let uri = format!("file:{}?mode=ro", db_path.display());
    let conn = Connection::open_with_flags(
        &uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| format!("open {}: {e}", db_path.display()))?;
    let mut stmt = conn
        .prepare("SELECT data FROM blobs")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| row.get::<_, Vec<u8>>(0))
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (ix, row) in rows.enumerate() {
        let bytes = row.map_err(|e| e.to_string())?;
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        if let Some(msg) = parse_blob(&value, ix) {
            out.push(msg);
        }
    }
    Ok(out)
}

fn parse_blob(value: &serde_json::Value, ix: usize) -> Option<ParsedMessage> {
    let role = value.get("role").and_then(|v| v.as_str())?;
    let role = match role {
        "user" => MessageRole::User,
        "assistant" => MessageRole::Assistant,
        _ => return None,
    };
    let content = value.get("content")?;
    let (parts, spawn_child_ids) = parts_from_content(role, content, &format!("cli-{ix}"));
    if parts.is_empty() {
        return None;
    }
    Some(ParsedMessage {
        id: format!("cli-{ix}"),
        role,
        text: first_text(&parts),
        parts,
        created_ms: value.get("createdAt").and_then(|v| v.as_i64()),
        spawn_child_ids,
    })
}

/// Drop the CLI's injected `<user_info>` / timestamp wrappers so imported
/// chats keep the human prompt.
#[cfg(test)]
fn strip_cli_wrappers(text: &str) -> String {
    let mut s = text.to_string();
    for tag in ["user_info", "timestamp", "system_notification"] {
        while let Some(start) = s.find(&format!("<{tag}>")) {
            let close = format!("</{tag}>");
            if let Some(end) = s[start..].find(&close) {
                let end = start + end + close.len();
                s.replace_range(start..end, "");
            } else {
                break;
            }
        }
    }
    s.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_wrappers_and_keeps_prompt() {
        let raw = "<user_info>\nOS: darwin\n</user_info>\n\nPlease fix the flaky test.";
        assert_eq!(strip_cli_wrappers(raw), "Please fix the flaky test.");
    }

    #[test]
    fn parses_user_and_assistant_blobs() {
        let user = serde_json::json!({"role":"user","content":[{"type":"text","text":"ship it"}]});
        let asst = serde_json::json!({"role":"assistant","content":[{"type":"reasoning"},{"type":"text","text":"Done."}]});
        let sys = serde_json::json!({"role":"system","content":"You are Auto"});
        assert_eq!(parse_blob(&user, 0).unwrap().text, "ship it");
        assert_eq!(parse_blob(&asst, 1).unwrap().text, "Done.");
        assert!(parse_blob(&sys, 2).is_none());
    }
}
