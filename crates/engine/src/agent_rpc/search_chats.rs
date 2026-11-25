//! The engine half of `search_chats`: titles and transcripts of the chats this
//! device hosts, most recently active first.
//!
//! Transcripts are read without opening the chats
//! (`DocHost::read_entries_snapshot`) and the walk stops at [`SEARCH_BUDGET`],
//! newest chats first, so a long history costs bounded time and the reply says
//! what it did not reach. Messages are counted the way `read_chat` counts them
//! (continuations folded into the message they continue), so each match's
//! `offset` lands `read_chat` on it.

use std::time::{Duration, Instant};

use zeron_doc::{MessagePart, MessageRole, SessionMessageEntry, join_continuation_entries};
use zeron_proto::Chat;
use zeron_proto::chat_search::{
    ChatMessageMatch, ChatSearchHit, SearchChatsRequest, SearchChatsResult, match_snippet,
    matches_all_terms,
};

use crate::EngineError;
use crate::doc_host::DocHost;
use crate::workspace_host::WorkspaceHost;

/// Wall-clock ceiling on one scan. Newest chats are read first, so what the
/// budget cuts off is the oldest history, and the reply says so.
const SEARCH_BUDGET: Duration = Duration::from_secs(8);

pub async fn search_hosted_chats(
    workspace: &WorkspaceHost,
    doc_host: &DocHost,
    request: SearchChatsRequest,
) -> Result<SearchChatsResult, String> {
    request.validate()?;
    let mut chats: Vec<Chat> = workspace
        .read_chats()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|chat| request.include_archived || !chat.archived)
        .filter(|chat| {
            request
                .space_id
                .as_deref()
                .is_none_or(|space| chat.space_id.as_deref() == Some(space))
        })
        .filter(|chat| chat.device_id == workspace.device_id())
        .collect();
    chats.sort_by_key(|chat| std::cmp::Reverse(activity_at(chat)));
    let doc_host = doc_host.clone();
    let device_id = workspace.device_id().to_owned();
    tokio::task::spawn_blocking(move || {
        search_chat_rows(&request, chats, &device_id, SEARCH_BUDGET, |chat_id| {
            doc_host.read_entries_snapshot(chat_id)
        })
    })
    .await
    .map_err(|e| format!("chat search worker: {e}"))
}

fn activity_at(chat: &Chat) -> chrono::DateTime<chrono::Utc> {
    chat.last_message_at.unwrap_or(chat.created_at)
}

/// Scan `chats` (already filtered, newest first) reading each transcript
/// through `entries`. Pure apart from the clock.
fn search_chat_rows(
    request: &SearchChatsRequest,
    chats: Vec<Chat>,
    device_id: &str,
    budget: Duration,
    entries: impl Fn(&str) -> Result<Option<Vec<SessionMessageEntry>>, EngineError>,
) -> SearchChatsResult {
    let terms = request.terms();
    let hits_limit = request.hits_limit();
    let started = Instant::now();
    let mut result = SearchChatsResult::default();
    for chat in chats {
        if result.hits.len() >= request.chat_limit() {
            break;
        }
        if started.elapsed() > budget {
            result.truncated = true;
            break;
        }
        let title_match = chat
            .title
            .as_deref()
            .is_some_and(|title| matches_all_terms(title, &terms));
        let messages = match entries(&chat.id) {
            Ok(entries) => {
                result.chats_searched += 1;
                join_continuation_entries(entries.unwrap_or_default())
            }
            Err(err) => {
                tracing::warn!(chat = %chat.id, error = %err, "chat search skipped a transcript");
                Vec::new()
            }
        };
        let total_messages = messages.len();
        let mut matches = Vec::new();
        let mut total_matches = 0;
        for (index, message) in messages.iter().enumerate().rev() {
            let text = searchable_text(message);
            if !matches_all_terms(&text, &terms) {
                continue;
            }
            total_matches += 1;
            if matches.len() < hits_limit {
                matches.push(ChatMessageMatch {
                    offset: total_messages - 1 - index,
                    message_id: message.id.clone(),
                    role: role_name(message.role).into(),
                    text: match_snippet(&text, &terms),
                });
            }
        }
        if !title_match && total_matches == 0 {
            continue;
        }
        result.hits.push(ChatSearchHit {
            updated_at: Some(activity_at(&chat).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
            chat_id: chat.id,
            title: chat.title,
            device_id: device_id.to_owned(),
            space_id: chat.space_id,
            archived: chat.archived,
            title_match,
            matches,
            total_matches,
            total_messages,
            transcript_unavailable: false,
        });
    }
    result
}

/// What a message says, one line per prose line and one per tool call (in
/// the words the transcript's tool chips use).
fn searchable_text(message: &SessionMessageEntry) -> String {
    let mut lines: Vec<String> = Vec::new();
    for part in &message.parts {
        match part {
            MessagePart::Text { text, .. } => lines.push(text.clone()),
            MessagePart::Tool { call, .. } => {
                let (label, detail) = zeron_proto::view::tool_chip_content(call);
                lines.push(format!("{label}: {detail}"));
            }
            _ => {}
        }
    }
    lines.join("\n")
}

fn role_name(role: MessageRole) -> &'static str {
    match role {
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::System => "system",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(id: &str, title: &str) -> Chat {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "deviceId": "dev-a",
            "title": title,
            "archived": false,
            "cwd": null,
            "branch": null,
            "checkoutId": null,
            "config": null,
            "lastMessagePreview": null,
            "lastMessageAt": null,
            "createdAt": "2026-09-01T00:00:00Z",
        }))
        .expect("chat row")
    }

    fn entry(
        id: &str,
        role: MessageRole,
        text: &str,
        continues: Option<&str>,
    ) -> SessionMessageEntry {
        SessionMessageEntry {
            id: id.into(),
            role,
            parts: vec![MessagePart::Text {
                id: format!("{id}-t"),
                text: text.into(),
            }],
            created_at: 0,
            device_id: "dev-a".into(),
            status: None,
            continuation_of: continues.map(str::to_owned),
            duration_ms: None,
        }
    }

    fn request(query: &str) -> SearchChatsRequest {
        SearchChatsRequest {
            query: query.into(),
            space_id: None,
            include_archived: false,
            limit: None,
            hits_per_chat: Some(1),
        }
    }

    #[test]
    fn offsets_count_folded_messages_from_the_newest() {
        let transcript = vec![
            entry("u1", MessageRole::User, "refund bug?", None),
            entry("a1", MessageRole::Assistant, "looking", None),
            entry(
                "a1c",
                MessageRole::Assistant,
                "the refund retries twice",
                Some("a1"),
            ),
            entry("u2", MessageRole::User, "thanks", None),
        ];
        let result = search_chat_rows(
            &request("refund"),
            vec![chat("c1", "Billing")],
            "dev-a",
            SEARCH_BUDGET,
            |_| Ok(Some(transcript.clone())),
        );
        let hit = &result.hits[0];
        assert_eq!(hit.total_messages, 3, "the continuation folds into a1");
        assert_eq!(hit.total_matches, 2);
        assert_eq!(hit.matches.len(), 1, "capped at hitsPerChat");
        let newest = &hit.matches[0];
        assert_eq!(newest.message_id, "a1");
        assert_eq!(newest.offset, 1, "one newer message (u2) to skip");
        assert_eq!(newest.role, "assistant");
        assert_eq!(newest.text, "the refund retries twice");
    }

    #[test]
    fn titles_match_without_a_transcript_and_the_budget_truncates() {
        let chats = vec![chat("c1", "Refund follow-up"), chat("c2", "Other")];
        let result = search_chat_rows(
            &request("refund"),
            chats.clone(),
            "dev-a",
            SEARCH_BUDGET,
            |_| Ok(None),
        );
        assert_eq!(result.chats_searched, 2);
        assert_eq!(result.hits.len(), 1);
        assert!(result.hits[0].title_match);
        assert!(result.hits[0].matches.is_empty());

        let truncated = search_chat_rows(
            &request("refund"),
            chats,
            "dev-a",
            Duration::from_millis(1),
            |_| {
                std::thread::sleep(Duration::from_millis(5));
                Ok(None)
            },
        );
        assert!(truncated.truncated);
        assert_eq!(truncated.chats_searched, 1);
    }
}
