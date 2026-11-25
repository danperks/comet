//! Shared `open_url` types: target (in-app vs system) and http(s) validation.

use serde::{Deserialize, Serialize};

/// Where a URL should open. Omit on the wire to use the user's setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OpenUrlTarget {
    /// Zeron's in-app browser panel (platforms without one fall back).
    Internal,
    /// The system default browser.
    External,
}

impl OpenUrlTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::External => "external",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "internal" | "in-app" | "inapp" | "app" => Some(Self::Internal),
            "external" | "system" | "browser" => Some(Self::External),
            _ => None,
        }
    }
}

/// Explicit target, or the user's default when the agent omitted it.
pub fn resolve_open_url_target(
    explicit: Option<OpenUrlTarget>,
    default: OpenUrlTarget,
) -> OpenUrlTarget {
    explicit.unwrap_or(default)
}

/// Watch frame for `WatchOpenUrl`. The generation bumps on every request, so
/// the UI can skip the initial snapshot and still re-open the same URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenUrlEvent {
    pub generation: u64,
    pub url: String,
    /// `None` → the UI applies the user's "Open links in Zeron" setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<OpenUrlTarget>,
    /// The chat whose agent asked, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
}

/// Accept only `http:` / `https:` URLs with a host. Rejects `javascript:`,
/// `file:`, `data:`, and anything without a parseable host.
pub fn validate_http_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("url is required".into());
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("url contains invalid characters".into());
    }
    let rest = if let Some(rest) = stripped_scheme(trimmed, "https://") {
        rest
    } else if let Some(rest) = stripped_scheme(trimmed, "http://") {
        rest
    } else {
        return Err("only http and https URLs are allowed".into());
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.split('@').next_back().unwrap_or(host);
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let host = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host);
    if host.is_empty() || host.contains(' ') {
        return Err("url must include a host".into());
    }
    Ok(trimmed.to_string())
}

fn stripped_scheme<'a>(input: &'a str, scheme: &str) -> Option<&'a str> {
    if input.len() >= scheme.len() && input[..scheme.len()].eq_ignore_ascii_case(scheme) {
        Some(&input[scheme.len()..])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_accepts_http_https_only() {
        assert!(validate_http_url("https://example.com").is_ok());
        assert!(validate_http_url("http://127.0.0.1:3000/path?q=1").is_ok());
        assert!(validate_http_url("HTTPS://Example.COM/A").is_ok());
        assert!(validate_http_url("javascript:alert(1)").is_err());
        assert!(validate_http_url("file:///etc/passwd").is_err());
        assert!(validate_http_url("data:text/html,hi").is_err());
        assert!(validate_http_url("ftp://example.com").is_err());
        assert!(validate_http_url("https://").is_err());
        assert!(validate_http_url("").is_err());
        assert!(validate_http_url("not a url").is_err());
        assert!(validate_http_url("https://example.com/\npath").is_err());
    }

    #[test]
    fn resolve_omitted_uses_default() {
        use OpenUrlTarget::{External, Internal};
        assert_eq!(resolve_open_url_target(None, Internal), Internal);
        assert_eq!(resolve_open_url_target(None, External), External);
        assert_eq!(resolve_open_url_target(Some(External), Internal), External);
        assert_eq!(resolve_open_url_target(Some(Internal), External), Internal);
    }

    #[test]
    fn parse_target_aliases() {
        assert_eq!(
            OpenUrlTarget::parse("internal"),
            Some(OpenUrlTarget::Internal)
        );
        assert_eq!(
            OpenUrlTarget::parse("in-app"),
            Some(OpenUrlTarget::Internal)
        );
        assert_eq!(
            OpenUrlTarget::parse("system"),
            Some(OpenUrlTarget::External)
        );
        assert_eq!(
            OpenUrlTarget::parse("external"),
            Some(OpenUrlTarget::External)
        );
        assert_eq!(OpenUrlTarget::parse("nope"), None);
    }

    #[test]
    fn event_omits_unset_fields() {
        let event = OpenUrlEvent {
            generation: 1,
            url: "https://a.dev".into(),
            target: None,
            chat_id: None,
        };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            serde_json::json!({ "generation": 1, "url": "https://a.dev" })
        );
    }
}
