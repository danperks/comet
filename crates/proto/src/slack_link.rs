//! Slack permalinks, and the compact preview a composer chip shows for one.
//!
//! Slack answers an unauthenticated GET for `/archives/…` with HTTP 200 and a
//! sign-in page that carries a real `<title>` ("Sign in to Acme | Slack"), so
//! the generic HTML unfurl path resolves every thread in a workspace to the
//! same wrong label. Reading the message needs a credential, which the unfurl
//! fetcher deliberately does not have.
//!
//! A user who has connected a Slack MCP server already granted one, so the
//! engine borrows it: parse the permalink here, call the server's read-thread
//! tool, and hand back a [`SlackLinkPreview`].

use serde::{Deserialize, Serialize};

pub mod methods {
    /// `{ url }` → `SlackLinkPreview`, read through an enabled Slack MCP
    /// server on this device. Errors when no server can preview the link.
    pub const UNFURL_SLACK_LINK: &str = "UnfurlSlackLink";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnfurlSlackLinkParams {
    pub url: String,
}

/// Tool names that read a Slack thread, most specific first. Slack MCP servers
/// are third-party and do not agree on names, so a server is treated as capable
/// when it advertises any of these; the arguments below are the shape they
/// share (`channel_id` + `message_ts`).
pub const SLACK_THREAD_TOOLS: [&str; 4] = [
    "slack_read_thread",
    "slack_read_channel",
    "conversations_replies",
    "slack_get_thread_replies",
];

/// A parsed `…/archives/<channel>/p<ts>` permalink.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlackLinkRef {
    /// Workspace host, kept so a preview can be attributed.
    pub host: String,
    pub channel_id: String,
    /// Slack `ts` ("1754924820.123456") — the `p…` path segment with a decimal
    /// point restored.
    pub message_ts: String,
    /// Present when the link points at a reply; this is the thread's parent.
    pub thread_ts: Option<String>,
}

impl SlackLinkRef {
    /// The message to read: a reply link resolves against its parent, so one
    /// lookup covers both link shapes.
    pub fn lookup_ts(&self) -> &str {
        self.thread_ts.as_deref().unwrap_or(&self.message_ts)
    }
}

/// What a chip or pill needs to say something true about a thread.
///
/// A composer chip gets ~24 grapheme clusters, so its [`label`](Self::label)
/// is the author and the first line, the part that tells two links in the
/// same channel apart. The composer's Slack pills name the thread by its
/// [`channel`](Self::channel) instead.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlackLinkPreview {
    /// Display name of the parent message's author, when the server reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// First line of the parent message, already collapsed to one line.
    pub text: String,
    /// Name of the conversation the thread lives in, without a leading `#`,
    /// when the server reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

impl SlackLinkPreview {
    /// Chip label: `Author: text`, dropping whichever part the server did not
    /// report, else the channel. Truncation is the caller's business — the UI
    /// clips on grapheme clusters to its own width.
    pub fn label(&self) -> String {
        let author = self
            .author
            .as_deref()
            .map(str::trim)
            .filter(|author| !author.is_empty());
        match (author, self.text.trim()) {
            (Some(author), "") => author.to_string(),
            (Some(author), text) => format!("{author}: {text}"),
            (None, "") => self.channel_label().unwrap_or_default(),
            (None, text) => text.to_string(),
        }
    }

    /// The channel as Slack writes it: `#name`, or a DM's name as reported.
    pub fn channel_label(&self) -> Option<String> {
        let name = self.channel.as_deref().map(str::trim)?;
        let name = name.trim_start_matches('#').trim();
        if name.is_empty() {
            return None;
        }
        Some(
            if name.starts_with('@') || name.contains(char::is_whitespace) {
                name.to_string()
            } else {
                format!("#{name}")
            },
        )
    }

    /// Whether this preview says anything worth showing over the URL itself.
    pub fn is_useful(&self) -> bool {
        !self.label().is_empty()
    }
}

/// Recognize a Slack message permalink and pull out what a read-thread tool
/// needs. `None` for any other Slack URL (channel roots, files, admin pages) —
/// those have no single message to preview.
pub fn parse_slack_permalink(url: &str) -> Option<SlackLinkRef> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (authority, path) = rest.split_once('/')?;
    let host = authority.split(':').next()?.trim().to_ascii_lowercase();
    if !is_slack_host(&host) {
        return None;
    }
    let (path, query) = match path.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path, None),
    };
    let path = path.split('#').next().unwrap_or(path);
    let mut segments = path.split('/').filter(|s| !s.is_empty());
    if segments.next()? != "archives" {
        return None;
    }
    let channel_id = segments.next()?.trim().to_string();
    // Slack channel/DM/group ids are `C…`/`D…`/`G…`; anything else here is a
    // different kind of archives URL.
    if !channel_id
        .chars()
        .next()
        .is_some_and(|c| matches!(c, 'C' | 'D' | 'G'))
    {
        return None;
    }
    let message_ts = parse_p_timestamp(segments.next()?)?;
    let thread_ts = query
        .and_then(|query| query_value(query, "thread_ts"))
        .filter(|ts| ts != &message_ts);
    Some(SlackLinkRef {
        host,
        channel_id,
        message_ts,
        thread_ts,
    })
}

fn is_slack_host(host: &str) -> bool {
    host == "slack.com" || host.ends_with(".slack.com")
}

/// `p1754924820123456` → `1754924820.123456`. Slack drops the decimal point in
/// permalinks; the fractional part is always the last six digits.
fn parse_p_timestamp(segment: &str) -> Option<String> {
    let digits = segment.strip_prefix('p')?;
    if digits.len() < 7 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let split = digits.len() - 6;
    Some(format!("{}.{}", &digits[..split], &digits[split..]))
}

/// A `thread_ts` query value, already in `ts` form (Slack sends it with the
/// decimal point, sometimes percent-encoded).
fn query_value(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then(|| v.replace("%2E", ".").replace("%2e", "."))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_message_permalink() {
        let parsed =
            parse_slack_permalink("https://cursor.slack.com/archives/C08ABCDEF/p1754924820123456")
                .expect("permalink");
        assert_eq!(parsed.host, "cursor.slack.com");
        assert_eq!(parsed.channel_id, "C08ABCDEF");
        assert_eq!(parsed.message_ts, "1754924820.123456");
        assert_eq!(parsed.thread_ts, None);
        assert_eq!(parsed.lookup_ts(), "1754924820.123456");
    }

    #[test]
    fn reply_link_looks_up_its_parent() {
        let parsed = parse_slack_permalink(
            "https://cursor.slack.com/archives/C08ABCDEF/p1754924900000200?thread_ts=1754924820.123456&cid=C08ABCDEF",
        )
        .expect("reply permalink");
        assert_eq!(parsed.message_ts, "1754924900.000200");
        assert_eq!(parsed.thread_ts.as_deref(), Some("1754924820.123456"));
        assert_eq!(parsed.lookup_ts(), "1754924820.123456");
    }

    #[test]
    fn thread_ts_percent_encoded_and_self_referential() {
        let encoded = parse_slack_permalink(
            "https://a.slack.com/archives/C1/p1700000000000100?thread_ts=1699999999%2E000100",
        )
        .expect("encoded");
        assert_eq!(encoded.thread_ts.as_deref(), Some("1699999999.000100"));
        // A parent link repeats its own ts in the query; that is not a parent
        // pointer, and keeping it would be harmless but misleading.
        let parent = parse_slack_permalink(
            "https://a.slack.com/archives/C1/p1700000000000100?thread_ts=1700000000.000100",
        )
        .expect("parent");
        assert_eq!(parent.thread_ts, None);
    }

    #[test]
    fn rejects_non_message_slack_urls() {
        assert!(parse_slack_permalink("https://cursor.slack.com/archives/C08ABCDEF").is_none());
        assert!(parse_slack_permalink("https://app.slack.com/client/T1/C1").is_none());
        assert!(parse_slack_permalink("https://cursor.slack.com/files/U1/F1/report.pdf").is_none());
        assert!(
            parse_slack_permalink("https://example.com/archives/C1/p1700000000000100").is_none()
        );
        // Not a channel-like id.
        assert!(
            parse_slack_permalink("https://a.slack.com/archives/team/p1700000000000100").is_none()
        );
        // Too short to carry six fractional digits.
        assert!(parse_slack_permalink("https://a.slack.com/archives/C1/p12345").is_none());
        assert!(
            parse_slack_permalink("https://a.slack.com/archives/C1/1700000000000100").is_none()
        );
    }

    #[test]
    fn label_degrades_with_missing_parts() {
        let full = SlackLinkPreview {
            author: Some("Dan Perks".into()),
            text: "can we piggyback the slack mcp".into(),
            channel: None,
        };
        assert_eq!(full.label(), "Dan Perks: can we piggyback the slack mcp");
        let text_only = SlackLinkPreview {
            text: "deploy is green".into(),
            ..Default::default()
        };
        assert_eq!(text_only.label(), "deploy is green");
        // No dangling colon when the message body never arrived.
        let author_only = SlackLinkPreview {
            author: Some("Dan".into()),
            ..Default::default()
        };
        assert_eq!(author_only.label(), "Dan");
        assert!(author_only.is_useful());
        assert!(!SlackLinkPreview::default().is_useful());
        assert!(
            !SlackLinkPreview {
                author: Some("   ".into()),
                text: "  ".into(),
                channel: None,
            }
            .is_useful()
        );
    }

    #[test]
    fn channel_label_and_channel_only_previews() {
        let channel = |name: &str| SlackLinkPreview {
            channel: Some(name.into()),
            ..Default::default()
        };
        assert_eq!(
            channel("qa-reports").channel_label().as_deref(),
            Some("#qa-reports")
        );
        assert_eq!(
            channel("#qa-reports").channel_label().as_deref(),
            Some("#qa-reports")
        );
        assert_eq!(channel("@dan").channel_label().as_deref(), Some("@dan"));
        assert_eq!(
            channel("Dan Perks").channel_label().as_deref(),
            Some("Dan Perks")
        );
        assert_eq!(channel(" # ").channel_label(), None);
        // A channel alone still beats the bare URL, and the message wins when
        // both arrived.
        assert_eq!(channel("qa-reports").label(), "#qa-reports");
        assert!(channel("qa-reports").is_useful());
        let both = SlackLinkPreview {
            text: "deploy is green".into(),
            channel: Some("qa-reports".into()),
            ..Default::default()
        };
        assert_eq!(both.label(), "deploy is green");
        // Older engines omit the field.
        let old: SlackLinkPreview =
            serde_json::from_str(r#"{"author":"Ada","text":"hi"}"#).unwrap();
        assert_eq!(old.channel, None);
    }
}
