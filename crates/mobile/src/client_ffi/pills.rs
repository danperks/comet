//! The composer's pill row for the phone (`crates/ui/src/composer_pills.rs`).
//!
//! The row names what is going on around the turn: the agent's checklist,
//! how many messages are queued, the chat's pull request, and Slack threads
//! linked from the transcript. The queue and the pull request already live
//! on the composer and the session row; this reads them beside the two
//! things only the transcript knows.
//!
//! A Slack pill names its thread's channel once the chat's host has read it
//! through its Slack MCP server ([`PillsTracker::resolve_slack`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use zeron_client as zc;
use zeron_proto::slack_link::{
    SlackLinkPreview, UnfurlSlackLinkParams, methods as slack_methods, parse_slack_permalink,
};
use zeron_proto::{TodoItem, TodoStatus, ToolCall};

use super::{CoreClient, PullRequest, on_runtime};

const MAX_SLACK_PILLS: usize = 3;
const SLACK_LABEL: &str = "Slack thread";
const SLACK_ACCESSIBILITY_LABEL: &str = "Open Slack thread";

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TodoPillStatus {
    Pending,
    InProgress,
    Completed,
}

impl From<TodoStatus> for TodoPillStatus {
    fn from(status: TodoStatus) -> Self {
        match status {
            TodoStatus::Pending => Self::Pending,
            TodoStatus::InProgress => Self::InProgress,
            TodoStatus::Completed => Self::Completed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TodoPillItem {
    pub text: String,
    pub status: TodoPillStatus,
}

/// The checklist pill. `label` is the desktop's "3/8 todos".
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TodoPill {
    pub label: String,
    pub done: u32,
    pub total: u32,
    pub finished: bool,
    pub items: Vec<TodoPillItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SlackPill {
    pub url: String,
    /// The channel as Slack writes it (`#name`), else "Slack thread".
    pub label: String,
    pub accessibility_label: String,
    /// No answer from the host yet: call `resolve_slack` for it.
    pub pending: bool,
    /// Epoch millis of the latest transcript message that contains this thread.
    pub posted_at_ms: u64,
}

/// One frame of the row. Queue and pull request are included so the phone
/// paints from a single read.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PillSnapshot {
    pub todos: Option<TodoPill>,
    pub queue_count: u32,
    pub pull_request: Option<PullRequest>,
    pub slack: Vec<SlackPill>,
    /// A turn is running, so a finished checklist stays compact.
    pub turn_running: bool,
}

/// The latest checklist the agent wrote, or `None` when there is none or the
/// latest write cleared it. Assistant messages only: subagent docs never
/// arrive in this transcript.
pub(crate) fn latest_todos(entries: &[Arc<zc::Entry>]) -> Option<Vec<TodoItem>> {
    let items = entries
        .iter()
        .rev()
        .filter(|entry| entry.role() == zc::MessageRole::Assistant)
        .flat_map(|entry| entry.parts().iter().rev())
        .find_map(|part| match part {
            zc::MessagePart::Tool {
                call: ToolCall::Todo { items },
                ..
            } => Some(items),
            _ => None,
        })?;
    (!items.is_empty()).then(|| items.clone())
}

fn todo_pill(items: &[TodoItem]) -> TodoPill {
    let done = items
        .iter()
        .filter(|item| item.status() == TodoStatus::Completed)
        .count();
    let total = items.len();
    TodoPill {
        label: format!("{done}/{total} todos"),
        done: done as u32,
        total: total as u32,
        finished: done == total,
        items: items
            .iter()
            .map(|item| TodoPillItem {
                text: item.text.clone(),
                status: item.status().into(),
            })
            .collect(),
    }
}

/// Distinct Slack threads linked from the transcript, first mention first,
/// at most [`MAX_SLACK_PILLS`]. A reply and its parent are one thread.
/// `posted_at_ms` is the latest message (user, assistant, or tool) that
/// contains the thread.
pub(crate) fn slack_pills(entries: &[Arc<zc::Entry>]) -> Vec<SlackPill> {
    let mut seen: Vec<(String, String, String)> = Vec::new();
    let mut pills: Vec<SlackPill> = Vec::new();
    for entry in entries {
        let at = entry.message.created_at.max(0) as u64;
        for text in texts(entry) {
            for url in urls_in(text) {
                let Some(link) = parse_slack_permalink(url) else {
                    continue;
                };
                let thread = (
                    link.host.clone(),
                    link.channel_id.clone(),
                    link.lookup_ts().to_owned(),
                );
                if let Some(index) = seen.iter().position(|seen| seen == &thread) {
                    pills[index].posted_at_ms = pills[index].posted_at_ms.max(at);
                    continue;
                }
                if pills.len() == MAX_SLACK_PILLS {
                    continue;
                }
                seen.push(thread);
                pills.push(SlackPill {
                    url: url.to_owned(),
                    label: SLACK_LABEL.to_owned(),
                    accessibility_label: SLACK_ACCESSIBILITY_LABEL.to_owned(),
                    pending: true,
                    posted_at_ms: at,
                });
            }
        }
    }
    pills
}

fn texts(entry: &zc::Entry) -> Vec<&str> {
    entry
        .parts()
        .iter()
        .filter_map(|part| match part {
            zc::MessagePart::Text { text, .. } | zc::MessagePart::Reasoning { text, .. } => {
                Some(text.as_str())
            }
            zc::MessagePart::Tool { output, .. } => output.as_deref(),
            _ => None,
        })
        .collect()
}

/// Latest transcript `created_at` whose text contains `url`, or `0`.
pub(crate) fn last_mention_ms(entries: &[Arc<zc::Entry>], url: &str) -> u64 {
    if url.is_empty() {
        return 0;
    }
    entries
        .iter()
        .rev()
        .find(|entry| texts(entry).iter().any(|text| text.contains(url)))
        .map(|entry| entry.message.created_at.max(0) as u64)
        .unwrap_or(0)
}

fn urls_in(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices("http")
        .map(move |(start, _)| &text[start..])
        .filter(|rest| rest.starts_with("https://") || rest.starts_with("http://"))
        .map(|rest| {
            let end = rest
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, ')' | ']' | '>' | '<' | '|' | '"' | '\'' | '`')
                })
                .unwrap_or(rest.len());
            rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?'])
        })
}

/// One chat's pills; lives as long as its screen.
#[derive(uniffi::Object)]
pub struct PillsTracker {
    client: zc::Client,
    session: zc::SessionHandle,
    /// Checklist and Slack threads, keyed by transcript revision.
    cache: Mutex<Option<(u64, Option<TodoPill>, Vec<SlackPill>)>>,
    /// The host's answer per Slack URL; `None` while asking or when it had
    /// nothing to say. A missing URL has not been asked yet.
    slack_previews: Mutex<HashMap<String, Option<SlackLinkPreview>>>,
}

#[uniffi::export]
impl CoreClient {
    /// Pills for an open chat (`None` for an unknown chat).
    pub fn pills_tracker(&self, chat_id: String) -> Option<Arc<PillsTracker>> {
        let session = self.client.open_session(&chat_id).ok()?;
        Some(Arc::new(PillsTracker {
            client: self.client.clone(),
            session,
            cache: Mutex::new(None),
            slack_previews: Mutex::new(HashMap::new()),
        }))
    }
}

/// `pill` as the host's answer names it.
fn named_slack_pill(mut pill: SlackPill, answer: Option<&Option<SlackLinkPreview>>) -> SlackPill {
    pill.pending = answer.is_none();
    if let Some(channel) = answer
        .and_then(Option::as_ref)
        .and_then(SlackLinkPreview::channel_label)
    {
        pill.accessibility_label = format!("{SLACK_ACCESSIBILITY_LABEL} in {channel}");
        pill.label = channel;
    }
    pill
}

#[uniffi::export]
impl PillsTracker {
    pub fn view(&self) -> PillSnapshot {
        let snapshot = self.session.snapshot();
        let composer = self.session.composer();
        let mut cache = self.cache.lock().unwrap_or_else(|err| err.into_inner());
        let (todos, slack) = if let Some((revision, todos, slack)) = cache.as_ref()
            && *revision == snapshot.revision
        {
            (todos.clone(), slack.clone())
        } else {
            let host = &snapshot.entries[..snapshot.transcript_len];
            let todos = latest_todos(host).as_deref().map(todo_pill);
            let slack = slack_pills(host);
            *cache = Some((snapshot.revision, todos.clone(), slack.clone()));
            (todos, slack)
        };
        drop(cache);
        let slack = {
            let previews = self
                .slack_previews
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            slack
                .into_iter()
                .map(|pill| {
                    let answer = previews.get(&pill.url);
                    named_slack_pill(pill, answer)
                })
                .collect()
        };
        let pull_request = self
            .client
            .workspace()
            .session(&snapshot.chat_id)
            .and_then(|row| row.pull_request.as_ref().map(PullRequest::from))
            .map(|mut pr| {
                // ChangeRequestSummary has no updated_at. Stamp from the
                // latest transcript message that contains the PR url.
                let host = &snapshot.entries[..snapshot.transcript_len];
                pr.posted_at_ms = last_mention_ms(host, &pr.url);
                pr
            });
        PillSnapshot {
            todos,
            queue_count: composer.queue.len() as u32,
            pull_request,
            slack,
            turn_running: composer.live.turn_running,
        }
    }

    /// Ask the chat's host to name a Slack thread's channel (`UnfurlSlackLink`,
    /// read through the host's Slack MCP server). `true` when it named one,
    /// so the row should redraw. Each URL is asked once; while the host is
    /// offline nothing is asked and the pill stays pending.
    pub async fn resolve_slack(&self, url: String) -> bool {
        if parse_slack_permalink(&url).is_none() {
            return false;
        }
        let chat_id = self.session.snapshot().chat_id.clone();
        let Some(device_id) = self
            .client
            .workspace()
            .session(&chat_id)
            .filter(|row| row.device_online)
            .map(|row| row.device_id.clone())
        else {
            return false;
        };
        {
            let mut previews = self
                .slack_previews
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            if previews.contains_key(&url) {
                return false;
            }
            previews.insert(url.clone(), None);
        }
        let client = self.client.clone();
        let params =
            serde_json::to_value(UnfurlSlackLinkParams { url: url.clone() }).unwrap_or_default();
        let reply = on_runtime(async move {
            client
                .host_call(&device_id, slack_methods::UNFURL_SLACK_LINK, params)
                .await
        })
        .await;
        let preview = reply
            .ok()
            .and_then(|value| serde_json::from_value::<SlackLinkPreview>(value).ok());
        let named = preview
            .as_ref()
            .and_then(SlackLinkPreview::channel_label)
            .is_some();
        self.slack_previews
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(url, preview);
        named
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zeron_client::{Entry, MessagePart, MessageRole, SessionMessageEntry};
    use zeron_proto::{TodoItem, TodoStatus, ToolCall};

    use super::*;

    fn entry(role: MessageRole, parts: Vec<MessagePart>) -> Arc<Entry> {
        entry_at(role, parts, 0)
    }

    fn entry_at(role: MessageRole, parts: Vec<MessagePart>, created_at: i64) -> Arc<Entry> {
        Arc::new(Entry {
            id: "m".into(),
            rev: 1,
            message: Arc::new(SessionMessageEntry {
                id: "m".into(),
                role,
                parts,
                created_at,
                device_id: "d".into(),
                status: None,
                continuation_of: None,
                duration_ms: None,
            }),
            echo: None,
            append: None,
        })
    }

    fn todo(items: Vec<TodoItem>) -> MessagePart {
        MessagePart::Tool {
            id: "todo".into(),
            call: ToolCall::Todo { items },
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
            output_lines: None,
            output_truncated: false,
            preview_paths: Vec::new(),
            review: None,
            chats: Vec::new(),
        }
    }

    #[test]
    fn the_newest_checklist_wins_and_an_empty_one_clears_it() {
        let first = entry(
            MessageRole::Assistant,
            vec![todo(vec![TodoItem::new("read", TodoStatus::Completed)])],
        );
        let second = entry(
            MessageRole::Assistant,
            vec![todo(vec![
                TodoItem::new("read", TodoStatus::Completed),
                TodoItem::new("fix", TodoStatus::InProgress),
            ])],
        );
        let pill = todo_pill(latest_todos(&[first, second.clone()]).as_deref().unwrap());
        assert_eq!(pill.label, "1/2 todos");
        assert!(!pill.finished);
        assert!(
            latest_todos(&[second, entry(MessageRole::Assistant, vec![todo(vec![])])]).is_none()
        );
    }

    #[test]
    fn slack_threads_dedupe_a_reply_with_its_parent_and_stop_at_three() {
        let parent = "https://cursor.slack.com/archives/C08ABCDEF/p1754924820123456";
        let reply = "https://cursor.slack.com/archives/C08ABCDEF/p1754924900000200?thread_ts=1754924820.123456&cid=C08ABCDEF";
        let entries = [entry(
            MessageRole::User,
            vec![MessagePart::Text {
                id: "t".into(),
                text: format!(
                    "See {parent} and {reply}, plus \
                     https://a.slack.com/archives/C1/p1700000000000001 \
                     https://a.slack.com/archives/C2/p1700000000000002 \
                     https://a.slack.com/archives/C3/p1700000000000003"
                ),
            }],
        )];
        let pills = slack_pills(&entries);
        assert_eq!(pills.len(), 3);
        assert_eq!(pills[0].url, parent);
        assert_eq!(pills[0].label, "Slack thread");
        assert!(pills[0].pending);
        assert!(pills[1].url.contains("/C1/"));
    }

    #[test]
    fn slack_posted_at_is_the_latest_message_containing_the_url() {
        let url = "https://a.slack.com/archives/C1/p1700000000000001";
        let first = entry_at(
            MessageRole::User,
            vec![MessagePart::Text {
                id: "t".into(),
                text: url.into(),
            }],
            1_000,
        );
        let tool = entry_at(
            MessageRole::Assistant,
            vec![MessagePart::Tool {
                id: "tool".into(),
                call: ToolCall::Todo { items: vec![] },
                is_error: false,
                resolved: true,
                output: Some(format!("linked {url}")),
                diff: None,
                output_ref: None,
                output_bytes: None,
                diff_ref: None,
                diff_stats: None,
                subagent_ref: None,
                subagent_status: None,
                subagent_tail: None,
                exit_code: None,
                output_lines: None,
                output_truncated: false,
                preview_paths: Vec::new(),
                review: None,
                chats: Vec::new(),
            }],
            5_000,
        );
        let other = entry_at(
            MessageRole::Assistant,
            vec![MessagePart::Text {
                id: "o".into(),
                text: "no link".into(),
            }],
            9_000,
        );
        let pills = slack_pills(&[first, tool, other]);
        assert_eq!(pills.len(), 1);
        assert_eq!(pills[0].posted_at_ms, 5_000);
        assert_eq!(
            last_mention_ms(
                &[entry_at(
                    MessageRole::User,
                    vec![MessagePart::Text {
                        id: "p".into(),
                        text: "https://github.com/acme/app/pull/4".into(),
                    }],
                    8_000,
                )],
                "https://github.com/acme/app/pull/4"
            ),
            8_000
        );
    }

    #[test]
    fn a_slack_pill_takes_the_channel_the_host_named() {
        let pill = || SlackPill {
            url: "https://a.slack.com/archives/C1/p1700000000000001".into(),
            label: SLACK_LABEL.into(),
            accessibility_label: SLACK_ACCESSIBILITY_LABEL.into(),
            pending: true,
            posted_at_ms: 0,
        };
        // Not asked yet.
        assert_eq!(named_slack_pill(pill(), None), pill());
        // Asking, or the host had nothing.
        let asked = named_slack_pill(pill(), Some(&None));
        assert!(!asked.pending);
        assert_eq!(asked.label, SLACK_LABEL);
        let preview = SlackLinkPreview {
            author: Some("Dan".into()),
            text: "can we use the slack mcp".into(),
            channel: Some("qa-reports-chat".into()),
        };
        let named = named_slack_pill(pill(), Some(&Some(preview)));
        assert!(!named.pending);
        assert_eq!(named.label, "#qa-reports-chat");
        assert_eq!(
            named.accessibility_label,
            "Open Slack thread in #qa-reports-chat"
        );
        // A message without a channel keeps the generic name.
        let unnamed = SlackLinkPreview {
            text: "hi".into(),
            ..Default::default()
        };
        assert_eq!(
            named_slack_pill(pill(), Some(&Some(unnamed))).label,
            SLACK_LABEL
        );
    }
}
