//! Per-provider transcript mapping.
//!
//! Cursor App (IDE / Glass composer + agent JSONL) is the complete mapping:
//! user_query unwrap, tool cards, reasoning. Bookkeeping wrappers
//! (timestamps, skills, user_info, …) are dropped — the entry's `created_at`
//! already carries the time. Other providers keep their existing extractors;
//! this module is the hook they extend later.

use std::path::Path;
use zeron_doc::{MessagePart, MessageRole, sanitize_tool_call};
use zeron_proto::{TodoItem, TodoStatus, ToolCall};

use super::{ImportSource, ParsedMessage};

pub fn finalize(source: ImportSource, messages: Vec<ParsedMessage>) -> Vec<ParsedMessage> {
    match source {
        ImportSource::CursorIde | ImportSource::CursorGlass => {
            merge_assistant_runs(drop_subagent_side_turns(messages))
        }
        ImportSource::CursorCli | ImportSource::ClaudeCode | ImportSource::Codex => messages,
    }
}

/// Cursor injects a synthetic user ping after each Task/subagent finishes.
/// The following assistant turn is a parent-side digest of that other thread.
/// Keep the Task tool chip on the real turn; drop this Q&A.
fn drop_subagent_side_turns(messages: Vec<ParsedMessage>) -> Vec<ParsedMessage> {
    let mut out = Vec::new();
    let mut skip_following_assistant = false;
    for msg in messages {
        if msg.role == MessageRole::User && is_subagent_completion_nudge(&msg.text) {
            skip_following_assistant = true;
            continue;
        }
        if skip_following_assistant && msg.role == MessageRole::Assistant {
            skip_following_assistant = false;
            continue;
        }
        skip_following_assistant = false;
        out.push(msg);
    }
    out
}

pub(crate) fn is_subagent_completion_nudge(text: &str) -> bool {
    text.contains(
        "Perform any necessary follow-up actions in response to the subagent completion above",
    )
}

/// Collapse consecutive assistant bubbles/lines into one turn so imported
/// Cursor chats match the one-turn UI (tools + thinking + text interleaved).
pub fn merge_assistant_runs(messages: Vec<ParsedMessage>) -> Vec<ParsedMessage> {
    let mut out: Vec<ParsedMessage> = Vec::new();
    for msg in messages {
        if msg.role == MessageRole::Assistant
            && let Some(last) = out.last_mut()
            && last.role == MessageRole::Assistant
        {
            last.parts.extend(msg.parts);
            last.spawn_child_ids.extend(msg.spawn_child_ids);
            if last.text.trim().is_empty() {
                last.text = msg.text;
            } else if !msg.text.trim().is_empty() {
                last.text.push_str("\n\n");
                last.text.push_str(&msg.text);
            }
            last.created_ms = last.created_ms.or(msg.created_ms);
            continue;
        }
        out.push(msg);
    }
    out
}

pub fn first_text(parts: &[MessagePart]) -> String {
    parts
        .iter()
        .find_map(|p| match p {
            MessagePart::Text { text, .. } if !text.trim().is_empty() => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

pub fn text_part(id: impl Into<String>, text: impl Into<String>) -> MessagePart {
    MessagePart::Text {
        id: id.into(),
        text: text.into(),
    }
}

pub fn thinking_part(id: impl Into<String>, text: impl Into<String>) -> MessagePart {
    MessagePart::Reasoning {
        id: id.into(),
        text: text.into(),
    }
}

/// The one line a missing / unsupported image attachment degrades to.
fn unavailable_images_part(id: impl Into<String>, n: usize) -> MessagePart {
    let text = if n == 1 {
        "Attached image unavailable".to_string()
    } else {
        format!("{n} attached images unavailable")
    };
    text_part(id, text)
}

/// Split Cursor App user text (`<timestamp>`, `<user_query>`, …) into
/// structured parts. Unknown / bookkeeping wrappers are dropped; leftover
/// prose stays as text. Returns `None` when the string has no Cursor wrappers
/// so other providers keep their raw text.
pub fn cursor_user_parts(raw: &str, id_prefix: &str) -> Option<Vec<MessagePart>> {
    if !looks_like_cursor_user(raw) {
        return None;
    }
    let parts = split_cursor_wrappers(raw, id_prefix);
    if parts.is_empty() { None } else { Some(parts) }
}

fn looks_like_cursor_user(raw: &str) -> bool {
    raw.contains("<timestamp>")
        || raw.contains("<user_query>")
        || raw.contains("<image_files>")
        || raw.contains("<manually_attached_skills>")
        || raw.contains("<user_info>")
}

#[derive(Clone, Copy)]
enum Wrapper {
    Query,
    Files,
    Drop,
}

fn wrapper_of(name: &str) -> Option<Wrapper> {
    Some(match name {
        "user_query" => Wrapper::Query,
        "image_files" => Wrapper::Files,
        "timestamp"
        | "manually_attached_skills"
        | "user_info"
        | "git_status"
        | "system_reminder"
        | "system_notification"
        | "system_message"
        | "agent_transcripts"
        | "open_and_recently_viewed_files"
        | "available_subagent_types"
        | "available_subagent_models"
        | "dynamic_tool_catalog"
        | "dynamic_tool_namespaces"
        | "mcp_meta_tools"
        | "mcp_meta_tool_servers"
        | "skills_instructions"
        | "contexts"
        | "open_subagent_context" => Wrapper::Drop,
        _ => return None,
    })
}

fn split_cursor_wrappers(raw: &str, id_prefix: &str) -> Vec<MessagePart> {
    let mut parts = Vec::new();
    let mut image_paths = Vec::new();
    let mut leftover = String::new();
    let mut ix = 0usize;
    let mut i = 0usize;
    while i < raw.len() {
        if !raw[i..].starts_with('<') {
            let ch = raw[i..].chars().next().unwrap();
            leftover.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let rest = &raw[i..];
        let Some(end_name) = rest[1..].find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        else {
            leftover.push_str(rest);
            break;
        };
        let name = &rest[1..1 + end_name];
        let after_name = &rest[1 + end_name..];
        if !after_name.starts_with('>') {
            leftover.push('<');
            i += 1;
            continue;
        }
        let Some(action) = wrapper_of(name) else {
            leftover.push('<');
            i += 1;
            continue;
        };
        let close = format!("</{name}>");
        let inner_start = i + 1 + end_name + 1;
        let Some(rel) = raw[inner_start..].find(&close) else {
            leftover.push_str(&raw[i..]);
            break;
        };
        let inner = raw[inner_start..inner_start + rel].trim();
        flush_text(&mut leftover, &mut parts, id_prefix, &mut ix);
        match action {
            Wrapper::Query if !inner.is_empty() => {
                parts.push(text_part(format!("{id_prefix}-q{ix}"), inner));
                ix += 1;
            }
            Wrapper::Files => {
                let listed = numbered_paths(inner);
                let mut fallback = 0usize;
                let mut found = 0usize;
                for path in listed {
                    if path.is_file() && is_supported_image(&path) {
                        image_paths.push(path.to_string_lossy().to_string());
                        found += 1;
                    } else {
                        fallback += 1;
                    }
                }
                if fallback > 0 || found == 0 {
                    parts.push(unavailable_images_part(
                        format!("{id_prefix}-img{ix}"),
                        fallback.max(1),
                    ));
                    ix += 1;
                }
            }
            Wrapper::Query | Wrapper::Drop => {}
        }
        i = inner_start + rel + close.len();
    }
    flush_text(&mut leftover, &mut parts, id_prefix, &mut ix);
    if !image_paths.is_empty() {
        let has_body = parts
            .iter()
            .any(|part| matches!(part, MessagePart::Text { text, .. } if !text.trim().is_empty()));
        parts.push(text_part(
            format!("{id_prefix}-attachments{ix}"),
            attachment_transport(&image_paths, has_body),
        ));
    }
    parts
}

fn numbered_paths(inner: &str) -> Vec<std::path::PathBuf> {
    inner
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let digits = line.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return None;
            }
            let rest = line[digits..].trim_start();
            let rest = rest
                .strip_prefix('.')
                .or_else(|| rest.strip_prefix(')'))?
                .trim();
            (!rest.is_empty()).then(|| std::path::PathBuf::from(rest))
        })
        .collect()
}

fn is_supported_image(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png"
                    | "jpg"
                    | "jpeg"
                    | "gif"
                    | "webp"
                    | "svg"
                    | "bmp"
                    | "tif"
                    | "tiff"
                    | "avif"
                    | "heic"
            )
        })
}

const ATTACHMENT_ONLY_TEXT: &str = "See the attached image(s).";
const ATTACHMENT_MARKER: &str = "Attached images (local files — open them to view):";

fn attachment_transport(paths: &[String], has_body: bool) -> String {
    let refs = paths
        .iter()
        .map(|path| format!("- {path}"))
        .collect::<Vec<_>>()
        .join("\n");
    if has_body {
        // This rides as its own Text part. Desktop joins user text parts with
        // two newlines, while iOS joins with one; the leading newline keeps the
        // blank-line marker contract valid on both.
        format!("\n{ATTACHMENT_MARKER}\n{refs}")
    } else {
        format!("{ATTACHMENT_ONLY_TEXT}\n\n{ATTACHMENT_MARKER}\n{refs}")
    }
}

pub(crate) fn materialize_import_attachments(
    parts: &[MessagePart],
    uploads: &crate::uploads::Uploads,
    source: &str,
) -> Vec<MessagePart> {
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        let MessagePart::Text { id, text } = part else {
            out.push(part.clone());
            continue;
        };
        if !id.contains("-attachments") {
            out.push(part.clone());
            continue;
        }
        let paths: Vec<&str> = text
            .lines()
            .filter_map(|line| line.trim_start().strip_prefix("- ").map(str::trim))
            .filter(|path| !path.is_empty())
            .collect();
        let mut durable = Vec::new();
        let mut failed = 0usize;
        for path in paths {
            let src = Path::new(path);
            let imported = src.parent().ok_or(()).and_then(|root| {
                uploads
                    .import_generated_image(src, root, &format!("import\0{source}\0{path}"))
                    .map_err(|_| ())
            });
            match imported {
                Ok(image) => durable.push(image.path),
                Err(()) => failed += 1,
            }
        }
        if !durable.is_empty() {
            out.push(text_part(
                id.clone(),
                attachment_transport(&durable, !text.starts_with(ATTACHMENT_ONLY_TEXT)),
            ));
        }
        if failed > 0 {
            out.push(unavailable_images_part(format!("{id}-missing"), failed));
        }
    }
    out
}

fn flush_text(buf: &mut String, parts: &mut Vec<MessagePart>, id_prefix: &str, ix: &mut usize) {
    let text = std::mem::take(buf);
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    parts.push(text_part(format!("{id_prefix}-t{ix}"), text));
    *ix += 1;
}

enum AssistantPiece {
    Text(String),
    Thinking(String),
}

/// Pull explicit `<thinking>` / `<think>` wrappers out of assistant prose.
fn split_assistant_marks(raw: &str) -> Vec<AssistantPiece> {
    let mut out = Vec::new();
    let mut leftover = String::new();
    let mut i = 0usize;
    while i < raw.len() {
        if !raw[i..].starts_with('<') {
            let ch = raw[i..].chars().next().unwrap();
            leftover.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let rest = &raw[i..];
        let Some(end_name) = rest[1..].find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        else {
            leftover.push_str(rest);
            break;
        };
        let name = &rest[1..1 + end_name];
        let after_name = &rest[1 + end_name..];
        if !after_name.starts_with('>') || !matches!(name, "thinking" | "think") {
            leftover.push('<');
            i += 1;
            continue;
        }
        let close = format!("</{name}>");
        let inner_start = i + 1 + end_name + 1;
        let Some(rel) = raw[inner_start..].find(&close) else {
            leftover.push_str(&raw[i..]);
            break;
        };
        let inner = raw[inner_start..inner_start + rel].trim();
        let leftover_text = std::mem::take(&mut leftover);
        if !leftover_text.trim().is_empty() {
            out.push(AssistantPiece::Text(leftover_text.trim().to_string()));
        }
        if !inner.is_empty() {
            out.push(AssistantPiece::Thinking(inner.to_string()));
        }
        i = inner_start + rel + close.len();
    }
    if !leftover.trim().is_empty() {
        out.push(AssistantPiece::Text(leftover.trim().to_string()));
    }
    out
}

/// Map a Cursor / ACP tool name + JSON input onto a renderable [`ToolCall`].
pub fn tool_call_from_name(name: &str, input: &serde_json::Value) -> ToolCall {
    let s = |keys: &[&str]| -> String {
        keys.iter()
            .find_map(|k| {
                input
                    .get(*k)
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .or_else(|| {
                        input.get(*k).and_then(|v| {
                            v.as_i64()
                                .map(|n| n.to_string())
                                .or_else(|| v.as_bool().map(|b| b.to_string()))
                        })
                    })
            })
            .unwrap_or_default()
    };
    let opt = |keys: &[&str]| -> Option<String> {
        let v = s(keys);
        if v.is_empty() { None } else { Some(v) }
    };
    let call = match name {
        "Read" | "ReadFile" | "read_file_v2" => ToolCall::ReadFile {
            path: s(&["path", "targetFile", "target_file", "file"]),
        },
        "Write" | "WriteFile" | "write_file" => ToolCall::WriteFile {
            path: s(&["path", "targetFile", "target_file", "file"]),
            content: None,
        },
        "StrReplace" | "EditFile" | "edit_file_v2" | "Delete" | "delete_file" => {
            ToolCall::EditFile {
                path: s(&["path", "targetFile", "target_file", "file"]),
                old_string: None,
                new_string: None,
            }
        }
        "ApplyPatch" => ToolCall::ApplyPatch {
            path: opt(&["path"]),
        },
        "Grep" | "rg" | "ripgrep_raw_search" => ToolCall::Search {
            pattern: s(&["pattern", "query"]),
            path: opt(&["path"]),
        },
        "Glob" | "glob_file_search" => ToolCall::Glob {
            pattern: s(&["pattern", "glob_pattern", "globPattern"]),
        },
        "Shell" | "run_terminal_command_v2" => ToolCall::Exec {
            command: s(&["command", "cmd"]),
        },
        "WebSearch" | "web_search" => ToolCall::WebSearch {
            query: s(&["query", "search_term", "searchTerm"]),
        },
        "WebFetch" | "web_fetch" => ToolCall::WebFetch {
            url: s(&["url"]),
            prompt: None,
        },
        "TodoWrite" | "todo_write" => ToolCall::Todo {
            items: todo_items(input),
        },
        name if is_spawn_tool(name) => {
            let description = s(&["description", "title"]);
            let description = if description.is_empty() {
                first_line(&s(&["prompt"]))
            } else {
                description
            };
            // The `Agent[: …]` spelling is what `ToolCall::is_subagent_spawn`
            // keys on; the sanitizer keeps only the model/type keys of input.
            ToolCall::Unknown {
                name: if description.is_empty() {
                    "Agent".to_string()
                } else {
                    format!("Agent: {description}")
                },
                input: Some(input.clone()),
            }
        }
        other => ToolCall::Unknown {
            name: other.to_string(),
            input: None,
        },
    };
    sanitize_tool_call(&call)
}

fn is_spawn_tool(name: &str) -> bool {
    matches!(name, "Task" | "TaskV2" | "task" | "Agent")
}

/// The child thread a spawn tool's input names, when it names one. Kept off
/// the call (the doc never sees it) — only pairing uses it.
pub fn spawn_child_id(name: &str, input: &serde_json::Value) -> Option<String> {
    if !is_spawn_tool(name) {
        return None;
    }
    [
        "composer_id",
        "composerId",
        "bcId",
        "resume",
        "subagent_id",
        "subagentId",
    ]
    .iter()
    .find_map(|k| input.get(*k).and_then(|v| v.as_str()))
    .map(str::trim)
    .filter(|id| !id.is_empty())
    .map(str::to_string)
}

fn first_line(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

fn todo_items(input: &serde_json::Value) -> Vec<TodoItem> {
    let Some(items) = input
        .get("todos")
        .or_else(|| input.get("items"))
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let text = item
                .get("content")
                .or_else(|| item.get("text"))
                .and_then(|v| v.as_str())?
                .to_string();
            let status = match item.get("done").and_then(|v| v.as_bool()) {
                Some(true) => TodoStatus::Completed,
                _ => TodoStatus::parse(item.get("status").and_then(|v| v.as_str()).unwrap_or("")),
            };
            Some(TodoItem::new(text, status))
        })
        .collect()
}

pub fn tool_part(id: impl Into<String>, name: &str, input: &serde_json::Value) -> MessagePart {
    MessagePart::Tool {
        id: id.into(),
        call: tool_call_from_name(name, input),
        is_error: false,
        resolved: true,
        output: None,
        diff: None,
        output_ref: None,
        output_bytes: None,
        diff_ref: None,
        diff_stats: None,
        subagent_ref: None,
        subagent_status: None,
        subagent_tail: None,
        exit_code: None,
        output_truncated: false,
        output_lines: None,
        preview_paths: Vec::new(),
        review: None,
        chats: Vec::new(),
    }
}

/// Tool part id → child thread id, for spawn tools whose input names one.
pub type SpawnChildIds = Vec<(String, String)>;

/// Walk a Cursor / ACP `message.content` array into ordered parts, plus the
/// child ids any spawn tools named.
pub fn parts_from_content(
    role: MessageRole,
    content: &serde_json::Value,
    id_prefix: &str,
) -> (Vec<MessagePart>, SpawnChildIds) {
    let mut spawns = SpawnChildIds::new();
    if let Some(s) = content.as_str() {
        return (parts_from_text(role, s, id_prefix), spawns);
    }
    let Some(items) = content.as_array() else {
        return (Vec::new(), spawns);
    };
    let mut parts = Vec::new();
    let mut pending_text = String::new();
    let mut ix = 0usize;
    let flush = |buf: &mut String, parts: &mut Vec<MessagePart>, ix: &mut usize| {
        let text = std::mem::take(buf);
        if text.trim().is_empty() {
            return;
        }
        if role == MessageRole::User {
            if let Some(mapped) = cursor_user_parts(&text, &format!("{id_prefix}-{ix}")) {
                parts.extend(mapped);
            } else {
                push_assistant_or_plain(&text, role, id_prefix, ix, parts);
            }
        } else {
            push_assistant_or_plain(&text, role, id_prefix, ix, parts);
        }
        *ix += 1;
    };
    for item in items {
        let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("text");
        match kind {
            "text" | "input_text" | "output_text" => {
                if let Some(text) = item.get("text").and_then(|v| v.as_str())
                    && !text.is_empty()
                {
                    if !pending_text.is_empty() {
                        pending_text.push_str("\n\n");
                    }
                    pending_text.push_str(text);
                }
            }
            "tool_use" => {
                flush(&mut pending_text, &mut parts, &mut ix);
                let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("tool");
                let input = item.get("input").cloned().unwrap_or(serde_json::json!({}));
                let id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{id_prefix}-tool{ix}"));
                if let Some(child) = spawn_child_id(name, &input) {
                    spawns.push((id.clone(), child));
                }
                parts.push(tool_part(id, name, &input));
                ix += 1;
            }
            "thinking" | "reasoning" | "redacted_thinking" => {
                flush(&mut pending_text, &mut parts, &mut ix);
                if let Some(body) = thinking_body(item) {
                    parts.push(thinking_part(format!("{id_prefix}-th{ix}"), body));
                    ix += 1;
                }
            }
            _ => {}
        }
    }
    flush(&mut pending_text, &mut parts, &mut ix);
    (parts, spawns)
}

fn thinking_body(item: &serde_json::Value) -> Option<String> {
    let body = item
        .get("thinking")
        .or_else(|| item.get("reasoning"))
        .or_else(|| item.get("text"))
        .and_then(|v| {
            v.as_str().map(str::to_string).or_else(|| {
                v.get("text")
                    .and_then(|inner| inner.as_str())
                    .map(str::to_string)
            })
        })
        .unwrap_or_default();
    let body = body.trim();
    if body.is_empty() {
        None
    } else {
        Some(body.to_string())
    }
}

fn push_assistant_or_plain(
    text: &str,
    role: MessageRole,
    id_prefix: &str,
    ix: &usize,
    parts: &mut Vec<MessagePart>,
) {
    if role == MessageRole::Assistant {
        let mut local = *ix;
        append_assistant_pieces(parts, text, id_prefix, &mut local);
    } else if !text.trim().is_empty() {
        parts.push(text_part(format!("{id_prefix}-t{ix}"), text.trim()));
    }
}

fn append_assistant_pieces(
    parts: &mut Vec<MessagePart>,
    text: &str,
    id_prefix: &str,
    ix: &mut usize,
) {
    for piece in split_assistant_marks(text) {
        match piece {
            AssistantPiece::Text(body) => {
                parts.push(text_part(format!("{id_prefix}-t{ix}"), body));
                *ix += 1;
            }
            AssistantPiece::Thinking(body) => {
                parts.push(thinking_part(format!("{id_prefix}-th{ix}"), body));
                *ix += 1;
            }
        }
    }
}

pub fn parts_from_text(role: MessageRole, text: &str, id_prefix: &str) -> Vec<MessagePart> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    if role == MessageRole::User {
        if let Some(mapped) = cursor_user_parts(text, id_prefix) {
            return mapped;
        }
    } else {
        let mut parts = Vec::new();
        let mut ix = 0usize;
        append_assistant_pieces(&mut parts, text, id_prefix, &mut ix);
        return parts;
    }
    vec![text_part(format!("{id_prefix}-t"), text.trim())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_timestamp_drops_and_query_becomes_text() {
        let raw = "<timestamp>Monday, Aug 10, 2026, 5:13 PM (UTC+1)</timestamp>\n<user_query>\nRename the sidebar\n</user_query>";
        let parts = cursor_user_parts(raw, "u").unwrap();
        assert_eq!(parts.len(), 1, "{parts:?}");
        assert!(matches!(
            &parts[0],
            MessagePart::Text { text, .. } if text == "Rename the sidebar"
        ));
        assert!(!parts.iter().any(|p| match p {
            MessagePart::Text { text, .. } => text.contains("<timestamp>"),
            _ => false,
        }));
    }

    #[test]
    fn existing_image_file_becomes_live_attachment_transport() {
        let tmp = tempfile::tempdir().unwrap();
        let image = tmp.path().join("saved screenshot.png");
        std::fs::write(&image, b"\x89PNG\r\n\x1a\nreal-on-disk-image-bytes").unwrap();
        let raw = format!(
            "<timestamp>now</timestamp>\n<image_files>\n1. {}\n</image_files>\n<user_query>What is shown?</user_query>",
            image.display()
        );
        let parts = cursor_user_parts(&raw, "u").unwrap();
        assert!(parts.iter().any(|part| matches!(
            part,
            MessagePart::Text { id, text }
                if id.contains("-attachments")
                    && text.contains("Attached images (local files")
                    && text.contains(image.to_string_lossy().as_ref())
        )));
        assert!(!parts.iter().any(|part| matches!(
            part,
            MessagePart::Text { text, .. } if text.contains("unavailable")
        )));
        let ios_joined = parts
            .iter()
            .filter_map(|part| match part {
                MessagePart::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            ios_joined.contains("\n\nAttached images (local files"),
            "{ios_joined:?}"
        );
        assert!(matches!(
            &parts[0],
            MessagePart::Text { text, .. } if text == "What is shown?"
        ));
    }

    #[test]
    fn missing_image_file_becomes_one_text_line() {
        let missing =
            std::env::temp_dir().join(format!("zeron-missing-import-{}.png", uuid::Uuid::new_v4()));
        let raw = format!(
            "<image_files>\n1. {}\n</image_files>\n<user_query>What is shown?</user_query>",
            missing.display()
        );
        let parts = cursor_user_parts(&raw, "u").unwrap();
        assert!(parts.iter().any(|part| matches!(
            part,
            MessagePart::Text { text, .. } if text == "Attached image unavailable"
        )));
        assert!(!parts.iter().any(|part| matches!(
            part,
            MessagePart::Text { id, .. } if id.contains("-attachments")
        )));
    }

    #[test]
    fn drops_internal_wrappers() {
        let raw =
            "<timestamp>now</timestamp>\n<user_info>os</user_info>\n<user_query>Hi</user_query>";
        let parts = cursor_user_parts(raw, "u").unwrap();
        assert_eq!(parts.len(), 1);
        assert!(matches!(&parts[0], MessagePart::Text { text, .. } if text == "Hi"));
    }

    #[test]
    fn drops_subagent_completion_nudge_turns() {
        let msgs = vec![
            ParsedMessage {
                id: "u".into(),
                role: MessageRole::User,
                text: "Hide the archive button".into(),
                parts: vec![text_part("t", "Hide the archive button")],
                created_ms: None,
                spawn_child_ids: Vec::new(),
            },
            ParsedMessage {
                id: "a".into(),
                role: MessageRole::Assistant,
                text: "Done.".into(),
                parts: vec![
                    text_part("t1", "Done."),
                    tool_part(
                        "task",
                        "Task",
                        &serde_json::json!({"description": "Pairing QR"}),
                    ),
                ],
                created_ms: None,
                spawn_child_ids: Vec::new(),
            },
            ParsedMessage {
                id: "nudge".into(),
                role: MessageRole::User,
                text: "Perform any necessary follow-up actions in response to the subagent completion above. If no follow-up work is needed, no further action is required.".into(),
                parts: vec![text_part("tn", "Perform any necessary follow-up actions in response to the subagent completion above. If no follow-up work is needed, no further action is required.")],
                created_ms: None,
                spawn_child_ids: Vec::new(),
            },
            ParsedMessage {
                id: "digest".into(),
                role: MessageRole::Assistant,
                text: "Pairing QR is in via [Pairing](bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb).".into(),
                parts: vec![text_part(
                    "td",
                    "Pairing QR is in via [Pairing](bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb).",
                )],
                created_ms: None,
                spawn_child_ids: Vec::new(),
            },
        ];
        let out = finalize(ImportSource::CursorIde, msgs);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].text, "Hide the archive button");
        assert_eq!(out[1].text, "Done.");
        assert!(
            out[1]
                .parts
                .iter()
                .any(|p| matches!(p, MessagePart::Tool { .. }))
        );
        assert!(!out.iter().any(|m| is_subagent_completion_nudge(&m.text)));
    }

    #[test]
    fn merges_consecutive_assistants() {
        let msgs = vec![
            ParsedMessage {
                id: "a".into(),
                role: MessageRole::User,
                text: "q".into(),
                parts: vec![text_part("t", "q")],
                created_ms: None,
                spawn_child_ids: Vec::new(),
            },
            ParsedMessage {
                id: "b".into(),
                role: MessageRole::Assistant,
                text: "one".into(),
                parts: vec![text_part("t1", "one")],
                created_ms: None,
                spawn_child_ids: Vec::new(),
            },
            ParsedMessage {
                id: "c".into(),
                role: MessageRole::Assistant,
                text: String::new(),
                parts: vec![tool_part(
                    "tool",
                    "Read",
                    &serde_json::json!({"path": "/x.rs"}),
                )],
                created_ms: None,
                spawn_child_ids: Vec::new(),
            },
            ParsedMessage {
                id: "d".into(),
                role: MessageRole::User,
                text: "again".into(),
                parts: vec![text_part("t2", "again")],
                created_ms: None,
                spawn_child_ids: Vec::new(),
            },
        ];
        let merged = merge_assistant_runs(msgs);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[1].parts.len(), 2);
        assert_eq!(merged[1].text, "one");
    }

    #[test]
    fn thinking_blocks_are_not_assistant_text() {
        let content = serde_json::json!([
            {"type":"thinking","thinking":"Look at refunds first."},
            {"type":"text","text":"Refunds run through processRefund."},
            {"type":"tool_use","id":"t1","name":"Read","input":{"path":"a.rs"}}
        ]);
        let (parts, _) = parts_from_content(MessageRole::Assistant, &content, "a");
        assert!(matches!(
            &parts[0],
            MessagePart::Reasoning { text, .. } if text == "Look at refunds first."
        ));
        assert!(matches!(
            &parts[1],
            MessagePart::Text { text, .. } if text == "Refunds run through processRefund."
        ));
        assert!(matches!(&parts[2], MessagePart::Tool { .. }));
        assert!(!parts.iter().any(|p| match p {
            MessagePart::Text { text, .. } => text.contains("Look at refunds"),
            _ => false,
        }));
    }

    #[test]
    fn thinking_wrappers_split_out_of_assistant_text() {
        let parts = parts_from_text(
            MessageRole::Assistant,
            "<thinking>Check the handler.</thinking>\nRefunds are in processRefund.",
            "a",
        );
        assert!(matches!(
            &parts[0],
            MessagePart::Reasoning { text, .. } if text == "Check the handler."
        ));
        assert!(matches!(
            &parts[1],
            MessagePart::Text { text, .. } if text == "Refunds are in processRefund."
        ));
    }

    #[test]
    fn task_becomes_an_agent_spawn_chip_and_keeps_child_id_off_the_call() {
        let content = serde_json::json!([
            {"type":"tool_use","id":"t1","name":"Task","input":{
                "description":"Pairing QR","prompt":"secret prompt","subagentId":"child-1","model":"fast"}},
            {"type":"tool_use","id":"t2","name":"Task","input":{"prompt":"Hide archive\nmore"}},
            {"type":"tool_use","id":"t3","name":"Read","input":{"path":"a.rs","subagentId":"x"}}
        ]);
        let (parts, spawns) = parts_from_content(MessageRole::Assistant, &content, "a");
        let calls: Vec<&ToolCall> = parts
            .iter()
            .filter_map(|p| match p {
                MessagePart::Tool { call, .. } => Some(call),
                _ => None,
            })
            .collect();
        assert!(calls[0].is_subagent_spawn());
        assert_eq!(
            calls[0],
            &ToolCall::Unknown {
                name: "Agent: Pairing QR".into(),
                input: Some(serde_json::json!({"model": "fast"})),
            }
        );
        assert_eq!(calls[0].subagent_model(), Some("fast"));
        assert!(
            matches!(calls[1], ToolCall::Unknown { name, input: None } if name == "Agent: Hide archive")
        );
        assert!(!calls[2].is_subagent_spawn());
        assert_eq!(spawns, vec![("t1".to_string(), "child-1".to_string())]);
    }

    #[test]
    fn maps_read_and_shell_tools() {
        let read = tool_call_from_name("Read", &serde_json::json!({"path": "a.rs"}));
        assert_eq!(
            read,
            ToolCall::ReadFile {
                path: "a.rs".into()
            }
        );
        let sh = tool_call_from_name("Shell", &serde_json::json!({"command": "cargo test"}));
        assert_eq!(
            sh,
            ToolCall::Exec {
                command: "cargo test".into()
            }
        );
    }
}
