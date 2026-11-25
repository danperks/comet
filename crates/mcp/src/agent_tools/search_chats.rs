//! `search_chats`: find chats by words in their title or transcript, across
//! every device that hosts one.
//!
//! The same request goes to each host device in parallel (`SearchChats`, with
//! `targetDeviceId` for all but the local engine) and the answers merge newest
//! first. A device that does not answer in time is not a miss: its chats are
//! still matched by title from the registry, flagged `transcriptUnavailable`,
//! and the device is named in the reply.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::{Value, json};
use zeron_proto::Chat;
use zeron_proto::chat_search::{
    ChatSearchHit, SearchChatsRequest, SearchChatsResult, matches_all_terms,
};
use zeron_rpc::methods;

use crate::tools::{ToolDef, Tools};

pub const NAME: &str = "search_chats";

/// Per-device reply deadline; the engine's own scan budget is 8s.
const DEVICE_TIMEOUT: Duration = Duration::from_secs(12);

pub fn def() -> ToolDef {
    ToolDef {
        name: NAME,
        description: "Search the user's Zeron chat history (titles and full transcripts) across all their devices. Use it when the user mentions a past discussion, decision, bug, file, error message or topic you have no context for ('we discussed this before', 'the refund bug', 'that stack trace from Tuesday'). A message matches when it contains every whitespace-separated term (case-insensitive); quote a phrase to match it exactly. Each hit gives the chat id, whether the title matched, and matching messages newest first, each with the read_chat offset that returns it as the newest message of the window. Transcripts on an offline device cannot be searched; the reply names those devices and still matches their chat titles. To give the user a clickable link to a chat, write `[title](zeron-chat:<id>)` in your reply. Zeron opens that chat when they click it. Do not invent a zeron:// URL.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Terms to find; all must appear in one message. \"quoted phrase\" matches the phrase."
                },
                "project": {
                    "type": "string",
                    "description": "Only chats in this project (id, path or name from list_projects)."
                },
                "include_archived": { "type": "boolean", "default": false },
                "limit": {
                    "type": "integer", "minimum": 1, "maximum": 100, "default": 20,
                    "description": "Most chats to return, most recently active first."
                },
                "hits_per_chat": {
                    "type": "integer", "minimum": 1, "maximum": 25, "default": 5,
                    "description": "Matching messages to quote per chat. The total count is always reported."
                }
            },
            "required": ["query"]
        }),
    }
}

/// The engine request, minus the project (resolved separately).
pub fn parse_args(args: &Value) -> Result<(SearchChatsRequest, Option<String>), String> {
    let get = |snake: &str, camel: &str| args.get(snake).or_else(|| args.get(camel));
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .ok_or("query is required")?;
    let count = |snake, camel| {
        get(snake, camel)
            .and_then(Value::as_u64)
            .map(|n| n as usize)
    };
    let request = SearchChatsRequest {
        query: query.to_owned(),
        space_id: None,
        include_archived: get("include_archived", "includeArchived")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        limit: count("limit", "limit"),
        hits_per_chat: count("hits_per_chat", "hitsPerChat"),
    };
    request.validate()?;
    let project = get("project", "projectId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned);
    Ok((request, project))
}

pub async fn call(tools: &Tools, args: Value) -> Result<Value, String> {
    let (mut request, project) = parse_args(&args)?;
    let zeron = &tools.zeron;
    if let Some(project) = project {
        let space = zeron
            .resolve_space(&project)
            .await
            .map_err(|e| e.to_string())?;
        request.space_id = Some(space.id);
    }
    let (chats, local) =
        tokio::try_join!(zeron.chats(), zeron.local_device_id()).map_err(|e| e.to_string())?;
    let candidates: Vec<Chat> = chats
        .into_iter()
        .filter(|chat| request.include_archived || !chat.archived)
        .filter(|chat| {
            request
                .space_id
                .as_deref()
                .is_none_or(|space| chat.space_id.as_deref() == Some(space))
        })
        .collect();
    let mut remotes: Vec<String> = candidates
        .iter()
        .map(|chat| chat.device_id.clone())
        .filter(|device| *device != local)
        .collect();
    remotes.sort_unstable();
    remotes.dedup();

    let params = serde_json::to_value(&request).map_err(|e| e.to_string())?;
    let targets = std::iter::once(local.clone()).chain(remotes);
    let answers = futures::future::join_all(targets.map(|device| {
        let mut params = params.clone();
        let local = device == local;
        async move {
            if !local {
                params["targetDeviceId"] = json!(device);
            }
            let reply =
                tokio::time::timeout(DEVICE_TIMEOUT, zeron.call(methods::SEARCH_CHATS, params))
                    .await;
            let parsed = match reply {
                Ok(Ok(value)) => {
                    serde_json::from_value::<SearchChatsResult>(value).map_err(|e| e.to_string())
                }
                Ok(Err(err)) => Err(err.to_string()),
                Err(_) => Err("timed out".into()),
            };
            (device, parsed)
        }
    }))
    .await;
    Ok(serde_json::to_value(merge(&request, &candidates, answers)).unwrap_or(Value::Null))
}

/// Merge per-device answers, add title-only hits for chats on devices that
/// did not answer, and order newest first.
pub fn merge(
    request: &SearchChatsRequest,
    candidates: &[Chat],
    answers: Vec<(String, Result<SearchChatsResult, String>)>,
) -> SearchChatsResult {
    let mut merged = SearchChatsResult::default();
    let mut by_chat: HashMap<String, ChatSearchHit> = HashMap::new();
    for (device, answer) in answers {
        match answer {
            Ok(result) => {
                merged.chats_searched += result.chats_searched;
                merged.truncated |= result.truncated;
                for hit in result.hits {
                    by_chat.entry(hit.chat_id.clone()).or_insert(hit);
                }
            }
            Err(error) => {
                tracing::warn!(%device, %error, "search_chats: device did not answer");
                merged.unreachable_devices.push(device);
            }
        }
    }
    let terms = request.terms();
    for chat in candidates {
        if by_chat.contains_key(&chat.id) || !merged.unreachable_devices.contains(&chat.device_id) {
            continue;
        }
        if !chat
            .title
            .as_deref()
            .is_some_and(|title| matches_all_terms(title, &terms))
        {
            continue;
        }
        by_chat.insert(
            chat.id.clone(),
            ChatSearchHit {
                chat_id: chat.id.clone(),
                title: chat.title.clone(),
                device_id: chat.device_id.clone(),
                space_id: chat.space_id.clone(),
                updated_at: Some(
                    chat.last_message_at
                        .unwrap_or(chat.created_at)
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                ),
                archived: chat.archived,
                title_match: true,
                matches: Vec::new(),
                total_matches: 0,
                total_messages: 0,
                transcript_unavailable: true,
            },
        );
    }
    let mut hits: Vec<ChatSearchHit> = by_chat.into_values().collect();
    hits.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.chat_id.cmp(&b.chat_id))
    });
    hits.truncate(request.chat_limit());
    merged.hits = hits;
    merged
}
