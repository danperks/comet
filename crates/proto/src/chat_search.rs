//! Shared `search_chats` types: find the chats worth reading before reading
//! them.
//!
//! `read_chat` turns a chat into its messages, but an agent only has a chat
//! when the user named one. This is the other half: a query over titles and
//! transcripts, answering with chat ids and the messages that matched, each
//! addressed by the `offset` that makes `read_chat` land on it.
//!
//! One device answers for the chats it hosts (`SearchChats`, relay-forwardable
//! with `targetDeviceId`); the MCP tool fans the request out to every host
//! device and merges. Titles live in the synced registry, so a chat on an
//! unreachable device can still be found by name.

use serde::{Deserialize, Serialize};

/// Matching messages quoted per chat when the caller does not say.
pub const DEFAULT_HITS_PER_CHAT: usize = 5;
/// Ceiling on quoted messages per chat, whatever the caller asks.
pub const MAX_HITS_PER_CHAT: usize = 25;
/// Chats per reply when the caller does not say.
pub const DEFAULT_CHAT_LIMIT: usize = 20;
/// Ceiling on chats per reply.
pub const MAX_CHAT_LIMIT: usize = 100;
/// Longest a query may be; anything longer is a pasted transcript, not a search.
pub const MAX_QUERY_CHARS: usize = 256;
/// Longest a quoted line is; the rest is clipped around the first term.
pub const MATCH_SNIPPET_CHARS: usize = 240;

/// `SearchChats` request body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchChatsRequest {
    /// Whitespace-separated terms; a message matches when it contains every
    /// term, case-insensitively. A title matches the same way. A quoted run
    /// is one term.
    pub query: String,
    /// Only chats in this project (space id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
    /// Include archived chats. Off by default: archiving says "done with this".
    #[serde(default)]
    pub include_archived: bool,
    /// Chats to return, most recently active first. Clamped to
    /// [`MAX_CHAT_LIMIT`]; omitted or 0 means [`DEFAULT_CHAT_LIMIT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Matching messages to quote per chat. Clamped to [`MAX_HITS_PER_CHAT`];
    /// omitted or 0 means [`DEFAULT_HITS_PER_CHAT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hits_per_chat: Option<usize>,
}

impl SearchChatsRequest {
    pub fn chat_limit(&self) -> usize {
        match self.limit {
            Some(0) | None => DEFAULT_CHAT_LIMIT,
            Some(n) => n.min(MAX_CHAT_LIMIT),
        }
    }

    pub fn hits_limit(&self) -> usize {
        match self.hits_per_chat {
            Some(0) | None => DEFAULT_HITS_PER_CHAT,
            Some(n) => n.min(MAX_HITS_PER_CHAT),
        }
    }

    /// The query's terms, lowercased, empty terms dropped.
    pub fn terms(&self) -> Vec<String> {
        query_terms(&self.query)
    }

    /// Why the request cannot be run, if it cannot.
    pub fn validate(&self) -> Result<(), String> {
        if self.query.chars().count() > MAX_QUERY_CHARS {
            return Err(format!(
                "query must not exceed {MAX_QUERY_CHARS} characters"
            ));
        }
        if self.terms().is_empty() {
            return Err("query is empty".into());
        }
        Ok(())
    }
}

/// Split a query into lowercased terms. A quoted run is one term, so
/// `"double charge" refund` is two terms rather than three.
pub fn query_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in query.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                if !quoted && !current.is_empty() {
                    terms.push(std::mem::take(&mut current));
                }
            }
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    terms.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        terms.push(current);
    }
    terms
        .into_iter()
        .map(|t| t.to_lowercase())
        .filter(|t| !t.trim().is_empty())
        .collect()
}

/// Whether `haystack` contains every term, case-insensitively.
pub fn matches_all_terms(haystack: &str, terms: &[String]) -> bool {
    if terms.is_empty() {
        return false;
    }
    let lower = haystack.to_lowercase();
    terms.iter().all(|term| lower.contains(term.as_str()))
}

/// The line of `text` worth quoting for `terms`: the one containing the most
/// terms (the first such), clipped to [`MATCH_SNIPPET_CHARS`] around its first
/// term.
pub fn match_snippet(text: &str, terms: &[String]) -> String {
    let score = |line: &str| {
        let lower = line.to_lowercase();
        terms.iter().filter(|t| lower.contains(t.as_str())).count()
    };
    let line = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .fold((0, ""), |best, line| {
            let s = score(line);
            if s > best.0 { (s, line) } else { best }
        })
        .1;
    clip_around(line, terms)
}

fn clip_around(line: &str, terms: &[String]) -> String {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= MATCH_SNIPPET_CHARS {
        return line.to_owned();
    }
    let lower: Vec<char> = line.to_lowercase().chars().collect();
    let first = terms
        .iter()
        .filter_map(|term| find_chars(&lower, term))
        .min()
        .unwrap_or(0);
    // Some context before the term, then as much after as fits.
    let start = first
        .saturating_sub(MATCH_SNIPPET_CHARS / 4)
        .min(chars.len() - MATCH_SNIPPET_CHARS);
    let end = start + MATCH_SNIPPET_CHARS;
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}

/// Char index of `needle` in `haystack` (both already lowercased). Lowercasing
/// can change a line's char count, in which case the index is approximate.
fn find_chars(haystack: &[char], needle: &str) -> Option<usize> {
    let needle: Vec<char> = needle.chars().collect();
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// One message that matched, addressed so `read_chat` can land on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessageMatch {
    /// `read_chat` `offset` that makes this message the newest one returned
    /// (older context above it).
    pub offset: usize,
    /// Message id, as `read_chat` reports it.
    pub message_id: String,
    /// `user` or `assistant`.
    pub role: String,
    /// The best matching line, clipped around the match.
    pub text: String,
}

/// One chat that matched, by title or by transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSearchHit {
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Device hosting the chat.
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
    /// When the chat was last active, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// The title contains every term.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_match: bool,
    /// Matching messages, newest first, capped per request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<ChatMessageMatch>,
    /// Matching messages in the whole transcript, including those not quoted.
    #[serde(default)]
    pub total_matches: usize,
    /// Messages in the transcript (what `read_chat` calls `total`).
    #[serde(default)]
    pub total_messages: usize,
    /// Only the title was searched: the hosting device could not be reached,
    /// so a transcript miss here is not a miss.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transcript_unavailable: bool,
}

/// One device's answer, or the merged answer from the MCP tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SearchChatsResult {
    pub hits: Vec<ChatSearchHit>,
    /// Chats whose transcripts were scanned.
    #[serde(default)]
    pub chats_searched: usize,
    /// The scan stopped at its time budget before reaching every chat; older
    /// chats past that point were not searched.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// Devices whose transcripts could not be searched. Their chats appear
    /// only as title matches with `transcriptUnavailable`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unreachable_devices: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_lowercase_split_and_keep_quoted_phrases() {
        assert_eq!(
            query_terms(r#"Refund  "double charge" BUG"#),
            vec!["refund", "double charge", "bug"]
        );
        assert!(query_terms("   ").is_empty());
        assert_eq!(
            query_terms(r#""unterminated phrase"#),
            vec!["unterminated phrase"]
        );
    }

    #[test]
    fn all_terms_must_appear() {
        let terms = query_terms("refund bug");
        assert!(matches_all_terms("The REFUND path has a bug", &terms));
        assert!(!matches_all_terms("The refund path is fine", &terms));
        assert!(!matches_all_terms("anything", &[]));
    }

    #[test]
    fn limits_clamp_and_default() {
        let req = SearchChatsRequest {
            query: "x".into(),
            space_id: None,
            include_archived: false,
            limit: Some(0),
            hits_per_chat: Some(999),
        };
        assert_eq!(req.chat_limit(), DEFAULT_CHAT_LIMIT);
        assert_eq!(req.hits_limit(), MAX_HITS_PER_CHAT);
        assert!(req.validate().is_ok());
        let empty = SearchChatsRequest {
            query: " \"\" ".into(),
            ..req.clone()
        };
        assert!(empty.validate().is_err());
        let long = SearchChatsRequest {
            query: "x".repeat(MAX_QUERY_CHARS + 1),
            ..req
        };
        assert!(long.validate().is_err());
    }

    #[test]
    fn snippet_picks_the_best_line_and_clips_around_the_term() {
        let terms = query_terms("refund bug");
        let text = "intro\nthe refund flow\nrefund has a bug here\nbug only";
        assert_eq!(match_snippet(text, &terms), "refund has a bug here");

        let long = format!("{} refund {}", "a".repeat(400), "b".repeat(400));
        let snippet = match_snippet(&long, &query_terms("refund"));
        assert!(snippet.contains("refund"), "{snippet}");
        assert!(snippet.starts_with('…') && snippet.ends_with('…'));
        assert_eq!(snippet.chars().count(), MATCH_SNIPPET_CHARS + 2);
    }
}
