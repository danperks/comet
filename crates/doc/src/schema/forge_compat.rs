//! Forge-written transcripts, read as this schema's parts.
//!
//! Forge (the Comet-lineage fork) shares this doc layout but writes some
//! parts in its own shape: `thinking` where this schema has `reasoning`,
//! `tag` and `secureInput` kinds, `task` tool calls, images with no `name`
//! and their caption in `text`, and `comet-` link schemes. Read as-is,
//! thinking renders as prose, tags as stray words, captioned images as
//! errors and subagent spawns not at all.
//!
//! [`normalize_entry`] rewrites those parts in an entry's JSON before the
//! strict parse, so a chat hosted by a Forge engine renders as if this build
//! had written it. Only the decoded copy changes: the doc keeps Forge's
//! shape, and the Forge host keeps reading and writing it. None of these
//! shapes are ever written by this build, so its own entries pass through
//! untouched.

use std::collections::HashMap;

use loro::{LoroDoc, LoroValue, ToJson};
use serde_json::{Value, json};

use crate::parts::{MessagePart, SubagentStatus};
use crate::schema::SessionMessageEntry;

/// Rewrite the Forge-shaped parts of one `messages` entry.
pub(super) fn normalize_entry(mut entry: Value) -> Value {
    let Some(parts) = entry.get_mut("parts").and_then(Value::as_array_mut) else {
        return entry;
    };
    if parts.iter().any(is_forge_shaped) {
        *parts = std::mem::take(parts).into_iter().flat_map(part).collect();
    }
    entry
}

fn is_forge_shaped(part: &Value) -> bool {
    match kind(part) {
        "thinking" | "tag" | "secureInput" => true,
        "image" => part.get("name").is_none(),
        "tool" => is_task(part),
        "text" => string(part, "text").is_some_and(has_comet_link),
        _ => false,
    }
}

fn part(raw: Value) -> Vec<Value> {
    let id = string(&raw, "id").unwrap_or_default().to_string();
    match kind(&raw) {
        "thinking" => vec![json!({
            "id": id,
            "kind": "reasoning",
            "reasoning": string(&raw, "text").unwrap_or_default(),
        })],
        "tag" => Vec::new(),
        "secureInput" => vec![text(id, secure_input_note(&raw))],
        "image" if raw.get("name").is_none() => image(&raw, id),
        "tool" if is_task(&raw) => vec![spawn_chip(raw)],
        "text" => {
            let body = string(&raw, "text").unwrap_or_default();
            if has_comet_link(body) {
                vec![text(id, relink(body))]
            } else {
                vec![raw]
            }
        }
        _ => vec![raw],
    }
}

fn is_task(part: &Value) -> bool {
    part.get("call").map(kind) == Some("task")
}

/// A Forge `task` call is this schema's subagent spawn: an `Agent` call.
/// Forge keeps the child's transcript on the parent doc rather than in a
/// subagent doc, so the chip carries no `subagentRef`.
fn spawn_chip(mut raw: Value) -> Value {
    let name = match raw
        .get("call")
        .and_then(|call| string(call, "description"))
        .map(str::trim)
    {
        Some(description) if !description.is_empty() => format!("Agent: {description}"),
        _ => "Agent".to_string(),
    };
    raw["call"] = json!({ "kind": "unknown", "name": name });
    raw
}

/// Forge keeps each helper's lifecycle on the doc's `children` list, keyed by
/// the task call that spawned or last resumed it, not on the chip. Stamp it
/// onto the spawn chips, so a helper still out reads as running. A resumed
/// helper's earlier chips read as done, or one helper would count twice.
/// This build's own docs have no `children` list, and chips that already
/// carry a status keep it.
pub(super) fn stamp_child_status(doc: &LoroDoc, entries: &mut [SessionMessageEntry]) {
    // `get_list` alone registers the root and changes the doc's snapshot, so
    // only a doc that already holds the list is read.
    let has_children = match doc.get_value() {
        LoroValue::Map(roots) => roots.contains_key("children"),
        _ => false,
    };
    if !has_children {
        return;
    }
    let children = doc.get_list("children");
    let mut by_tool = HashMap::new();
    for child in children
        .get_deep_value()
        .to_json_value()
        .as_array()
        .into_iter()
        .flatten()
    {
        let mut links: Vec<&str> = string(child, "toolId").into_iter().collect();
        links.extend(
            child
                .get("resumeToolIds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        );
        let Some((latest, earlier)) = links.split_last() else {
            continue;
        };
        for tool in earlier {
            by_tool.insert(tool.to_string(), SubagentStatus::Done);
        }
        let status = child_status(string(child, "status").unwrap_or_default());
        by_tool.insert(latest.to_string(), status);
    }
    for part in entries.iter_mut().flat_map(|entry| entry.parts.iter_mut()) {
        if let MessagePart::Tool {
            id,
            call,
            subagent_status: status @ None,
            ..
        } = part
            && call.is_subagent_spawn()
            && let Some(found) = by_tool.get(id.as_str())
        {
            *status = Some(*found);
        }
    }
}

fn child_status(raw: &str) -> SubagentStatus {
    match raw {
        "running" | "starting" | "working" | "in_progress" => SubagentStatus::Running,
        "error" | "errored" | "failed" => SubagentStatus::Failed,
        _ => SubagentStatus::Done,
    }
}

/// Forge images carry no file name and may carry a caption in `text`; the
/// name here is the file's, and the caption follows as its own text part.
/// Formats the transcript cannot draw (Forge showed SVGs) become a note
/// with the path.
fn image(raw: &Value, id: String) -> Vec<Value> {
    let Some(path) = string(raw, "path") else {
        return Vec::new();
    };
    let caption = relink(string(raw, "text").unwrap_or_default().trim());
    let mime_type = match string(raw, "mimeType") {
        Some("image/jpg") => "image/jpeg",
        Some(mime) => mime,
        None => "image/png",
    };
    if !matches!(
        mime_type,
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    ) {
        let note = format!("`{path}`");
        let body = if caption.is_empty() {
            note
        } else {
            format!("{caption}\n\n{note}")
        };
        return vec![text(id, body)];
    }
    let name = std::path::Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".into());
    let mut parts = vec![json!({
        "id": id,
        "kind": "image",
        "path": path,
        "name": name,
        "mimeType": mime_type,
    })];
    if !caption.is_empty() {
        parts.push(text(format!("{id}-caption"), caption));
    }
    parts
}

/// What a secure-input request left in the transcript. The secret itself
/// never entered the doc.
fn secure_input_note(raw: &Value) -> String {
    let request = raw.get("secureInput");
    let label = request
        .and_then(|r| string(r, "label").or_else(|| string(r, "envVar")))
        .unwrap_or("a secret");
    let outcome = match (
        raw.get("provided").and_then(Value::as_bool),
        raw.get("resolved").and_then(Value::as_bool),
    ) {
        (Some(true), _) => "provided",
        (_, Some(true)) => "not provided",
        _ => "waiting on the host",
    };
    format!("_Secure input requested: {label} ({outcome})_")
}

fn has_comet_link(text: &str) -> bool {
    text.contains("](comet-file:") || text.contains("](comet-chat:")
}

fn relink(text: &str) -> String {
    text.replace("](comet-file:", "](zeron-file:")
        .replace("](comet-chat:", "](zeron-chat:")
}

fn text(id: String, body: String) -> Value {
    json!({ "id": id, "kind": "text", "text": body })
}

fn kind(part: &Value) -> &str {
    string(part, "kind").unwrap_or_default()
}

fn string<'a>(raw: &'a Value, key: &str) -> Option<&'a str> {
    raw.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zeron_proto::ToolCall;

    use crate::parts::MessagePart;
    use crate::schema::decode_entry_json;

    fn parts(parts: serde_json::Value) -> Vec<MessagePart> {
        decode_entry_json(json!({
            "id": "m1",
            "role": "assistant",
            "createdAt": 5,
            "deviceId": "forge-host",
            "status": "streaming",
            "parts": parts,
        }))
        .expect("entry")
        .parts
    }

    #[test]
    fn thinking_becomes_reasoning_and_tags_are_dropped() {
        assert_eq!(
            parts(json!([
                {"id": "model0", "kind": "tag", "tag": "model", "text": "Grok"},
                {"id": "th0", "kind": "thinking", "text": "hmm", "durationMs": 2},
            ])),
            vec![MessagePart::Reasoning {
                id: "th0".into(),
                text: "hmm".into()
            }]
        );
    }

    #[test]
    fn task_calls_render_as_subagent_spawns() {
        let parts = parts(json!([{
            "id": "tc1",
            "kind": "tool",
            "isError": false,
            "call": {"kind": "task", "description": "Scout the repo", "childId": "c1"},
        }]));
        let [MessagePart::Tool { call, resolved, .. }] = parts.as_slice() else {
            panic!("one tool part: {parts:?}");
        };
        assert!(resolved);
        assert!(call.is_subagent_spawn(), "{call:?}");
        assert!(matches!(call, ToolCall::Unknown { name, .. } if name == "Agent: Scout the repo"));
    }

    #[test]
    fn task_chips_take_their_childs_status_from_the_children_list() {
        use crate::SessionDoc;
        use crate::parts::SubagentStatus;

        let doc = SessionDoc::from_doc(loro::LoroDoc::new());
        let entry = doc
            .doc()
            .get_list("messages")
            .push_container(loro::LoroMap::new())
            .unwrap();
        entry.insert("id", "m1").unwrap();
        entry.insert("role", "assistant").unwrap();
        entry.insert("createdAt", 5).unwrap();
        entry.insert("deviceId", "forge-host").unwrap();
        entry.insert("status", "streaming").unwrap();
        let parts = entry
            .insert_container("parts", loro::LoroList::new())
            .unwrap();
        for id in ["t1", "t2", "t3", "t4"] {
            let part = parts.push_container(loro::LoroMap::new()).unwrap();
            part.insert("id", id).unwrap();
            part.insert("kind", "tool").unwrap();
            part.insert("isError", false).unwrap();
            part.insert(
                "call",
                crate::schema::loro_value_from_json(&json!({"kind": "task"})),
            )
            .unwrap();
        }
        let children = doc.doc().get_list("children");
        for (tool, resumes, status) in [
            ("t1", vec![], "running"),
            ("t2", vec![], "done"),
            ("t3", vec!["t4"], "running"),
        ] {
            let child = children.push_container(loro::LoroMap::new()).unwrap();
            child.insert("id", format!("child-{tool}")).unwrap();
            child.insert("toolId", tool).unwrap();
            child.insert("status", status).unwrap();
            child
                .insert(
                    "resumeToolIds",
                    crate::schema::loro_value_from_json(&json!(resumes)),
                )
                .unwrap();
        }
        doc.doc().commit();

        let statuses: Vec<_> = doc.read_entries().unwrap()[0]
            .parts
            .iter()
            .map(|part| match part {
                MessagePart::Tool {
                    subagent_status, ..
                } => *subagent_status,
                other => panic!("{other:?}"),
            })
            .collect();
        use SubagentStatus::*;
        assert_eq!(
            statuses,
            [Some(Running), Some(Done), Some(Done), Some(Running)],
            "a resumed child runs on its latest chip only"
        );
        let tail = doc.read_opening_tail(10).unwrap();
        assert!(matches!(
            tail[0].parts[0],
            MessagePart::Tool {
                subagent_status: Some(Running),
                ..
            }
        ));
    }

    #[test]
    fn images_get_a_name_and_their_caption() {
        assert_eq!(
            parts(json!([{
                "id": "img1",
                "kind": "image",
                "mimeType": "image/jpg",
                "path": "/Users/me/.comet-native/uploads/shown-ab-shot.jpg",
                "text": "The [settings](comet-file:/src/settings.rs) page",
            }])),
            vec![
                MessagePart::Image {
                    id: "img1".into(),
                    path: "/Users/me/.comet-native/uploads/shown-ab-shot.jpg".into(),
                    name: "shown-ab-shot.jpg".into(),
                    mime_type: "image/jpeg".into(),
                },
                MessagePart::Text {
                    id: "img1-caption".into(),
                    text: "The [settings](zeron-file:/src/settings.rs) page".into(),
                },
            ]
        );
    }

    #[test]
    fn images_the_transcript_cannot_draw_leave_their_path() {
        assert_eq!(
            parts(json!([{
                "id": "img2",
                "kind": "image",
                "mimeType": "image/svg+xml",
                "path": "/u/logo.svg",
                "text": "Logo",
            }])),
            vec![MessagePart::Text {
                id: "img2".into(),
                text: "Logo\n\n`/u/logo.svg`".into(),
            }]
        );
    }

    #[test]
    fn secure_input_leaves_a_note_without_the_secret() {
        let note = |provided: bool, resolved: bool| {
            parts(json!([{
                "id": "si1",
                "kind": "secureInput",
                "provided": provided,
                "resolved": resolved,
                "secureInput": {"envVar": "GH_TOKEN", "command": "gh auth"},
            }]))
        };
        let text = |s: &str| {
            vec![MessagePart::Text {
                id: "si1".into(),
                text: format!("_Secure input requested: GH_TOKEN ({s})_"),
            }]
        };
        assert_eq!(note(true, true), text("provided"));
        assert_eq!(note(false, true), text("not provided"));
        assert_eq!(note(false, false), text("waiting on the host"));
    }

    #[test]
    fn mention_links_take_this_builds_schemes() {
        assert_eq!(
            parts(json!([{
                "id": "t0",
                "kind": "text",
                "text": "see [a.rs](comet-file:/src/a.rs) and [Plan](comet-chat:c-1)",
            }])),
            vec![MessagePart::Text {
                id: "t0".into(),
                text: "see [a.rs](zeron-file:/src/a.rs) and [Plan](zeron-chat:c-1)".into(),
            }]
        );
    }

    #[test]
    fn this_builds_own_parts_pass_through() {
        let own = json!([
            {"id": "r0", "kind": "reasoning", "reasoning": "hmm"},
            {"id": "t0", "kind": "text", "text": "comet-chat: is just text here"},
            {"id": "i0", "kind": "image", "path": "/u/a.png", "name": "a.png", "mimeType": "image/png"},
            {"id": "x0", "kind": "tool", "call": {"kind": "exec", "command": "ls"}},
        ]);
        let decoded = parts(own.clone());
        assert_eq!(decoded.len(), 4);
        assert_eq!(
            super::normalize_entry(json!({ "parts": own.clone() })),
            json!({ "parts": own })
        );
        assert!(matches!(&decoded[2], MessagePart::Image { name, .. } if name == "a.png"));
    }
}
