//! Shared `notify_user` types: an agent's sparse attention ping, shown as a
//! desktop banner on the chat's host and relayed to the user's other devices.

use serde::{Deserialize, Serialize};

/// How loudly to surface the ping. The OS may still coalesce or mute it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum NotifyUrgency {
    #[default]
    Normal,
    High,
}

impl NotifyUrgency {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::High => "high",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "normal" | "default" | "low" => Some(Self::Normal),
            "high" | "urgent" | "critical" => Some(Self::High),
            _ => None,
        }
    }
}

/// Watch / registry frame published on every accepted ping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotifyUserEvent {
    /// Bumps per accepted ping on the accepting engine; 0 before any.
    pub generation: u64,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub urgency: NotifyUrgency,
    /// Chat a click opens. Alias `chatId` accepted at parse time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Engine device that accepted the tool call, so that device's UI skips
    /// the registry echo of a ping it already showed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_device_id: Option<String>,
    /// Epoch ms when accepted.
    #[serde(default)]
    pub at_ms: i64,
}

/// Per-target outcome returned to the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotifyTargetResult {
    pub delivered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Tool result: the host device's desktop app, and the relay to the user's
/// other devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotifyUserResult {
    pub generation: u64,
    pub host: NotifyTargetResult,
    pub relay: NotifyTargetResult,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub debounced: bool,
}

/// OS banners truncate aggressively; keep agent copy short.
pub const MAX_TITLE_CHARS: usize = 80;
pub const MAX_BODY_CHARS: usize = 240;
/// Identical title+body within this window is ignored (stuck-agent flood guard).
pub const DEBOUNCE_MS: i64 = 30_000;
/// A relayed ping older than this is not shown: a device that comes online
/// later should not ring for something long past.
pub const RELAY_MAX_AGE_MS: i64 = 120_000;

/// Validate and normalize title/body/urgency/session. Rejects empty text and
/// control characters; truncates long text with an ellipsis.
pub fn validate_notify_user(
    title: &str,
    body: &str,
    urgency: Option<&str>,
    session_id: Option<&str>,
) -> Result<(String, String, NotifyUrgency, Option<String>), String> {
    let title = sanitize_text(title, "title", MAX_TITLE_CHARS)?;
    let body = sanitize_text(body, "body", MAX_BODY_CHARS)?;
    let urgency = match urgency.map(str::trim).filter(|u| !u.is_empty()) {
        None => NotifyUrgency::Normal,
        Some(raw) => NotifyUrgency::parse(raw)
            .ok_or_else(|| format!("urgency must be \"normal\" or \"high\", got {raw:?}"))?,
    };
    let session_id = match session_id.map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(id) => {
            if id.len() > 256 || id.chars().any(|c| c.is_control()) {
                return Err("session_id is invalid".into());
            }
            Some(id.to_string())
        }
    };
    Ok((title, body, urgency, session_id))
}

fn sanitize_text(raw: &str, field: &str, max: usize) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} is required"));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(format!("{field} contains invalid characters"));
    }
    let mut out: String = trimmed.chars().take(max).collect();
    if trimmed.chars().count() > max {
        out.push('…');
    }
    Ok(out)
}

/// Whether a relayed ping should still ring a device that sees it at `now_ms`.
pub fn relay_is_fresh(event: &NotifyUserEvent, now_ms: i64) -> bool {
    event.generation > 0 && now_ms.saturating_sub(event.at_ms) <= RELAY_MAX_AGE_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_rejects_empty_and_controls() {
        assert!(validate_notify_user("", "hi", None, None).is_err());
        assert!(validate_notify_user("hi", "", None, None).is_err());
        assert!(validate_notify_user("a\nb", "ok", None, None).is_err());
        assert!(validate_notify_user("ok", "a\0b", None, None).is_err());
        assert!(validate_notify_user("ok", "ok", Some("loud"), None).is_err());
    }

    #[test]
    fn validate_truncates_and_parses_urgency() {
        let long = "x".repeat(MAX_TITLE_CHARS + 20);
        let (title, body, urgency, sid) =
            validate_notify_user(&long, "body", Some("high"), Some(" chat-1 ")).unwrap();
        assert_eq!(title.chars().count(), MAX_TITLE_CHARS + 1);
        assert!(title.ends_with('…'));
        assert_eq!(body, "body");
        assert_eq!(urgency, NotifyUrgency::High);
        assert_eq!(sid.as_deref(), Some("chat-1"));
        let exact = "y".repeat(MAX_TITLE_CHARS);
        let (title, ..) = validate_notify_user(&exact, "b", None, None).unwrap();
        assert_eq!(title, exact, "text at the cap is not marked truncated");
        assert_eq!(NotifyUrgency::parse("urgent"), Some(NotifyUrgency::High));
        assert!(NotifyUrgency::parse("nope").is_none());
    }

    #[test]
    fn relay_freshness() {
        let event = NotifyUserEvent {
            generation: 1,
            title: "t".into(),
            body: "b".into(),
            urgency: NotifyUrgency::Normal,
            session_id: None,
            source_device_id: None,
            at_ms: 1_000,
        };
        assert!(relay_is_fresh(&event, 1_000 + RELAY_MAX_AGE_MS));
        assert!(!relay_is_fresh(&event, 1_001 + RELAY_MAX_AGE_MS));
        let unset = NotifyUserEvent {
            generation: 0,
            ..event
        };
        assert!(!relay_is_fresh(&unset, 1_000));
    }
}
