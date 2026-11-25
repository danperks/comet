//! Link previews: bare addresses in the composer's draft show as chips
//! saying the page's title (ui/ds/forge_link_chips.luau). The Forge patch
//! `link-previews`, ported from the GPUI app (crates/ui `link_unfurl.rs` at
//! `bc422ebff`). Off by default (Settings → General → Link previews),
//! because it fetches pages you pasted; with it off no page is fetched.
//!
//! What the agent receives: the draft is never rewritten. A chip is how the
//! composer shows an address, so the agent sees the address, not the title.
//!
//! When a title never comes (a private page, one behind a sign-in, no
//! network) the chip says [`compact_url_label`]: scheme, `www.`, userinfo
//! and fragment gone, host and path kept, query values dropped, one line.
//!
//! Slack: fetching a Slack permalink only reaches a sign-in page, so every
//! thread would say "Sign in to … | Slack". Those are the engine's to read
//! (`UnfurlSlackLink`, through the Slack MCP server you connected), by the
//! answers the composer's Slack pills keep (src/chat/forge_slack_threads.rs).
//! With no such server the chip keeps its compact address.
//!
//! Privacy and safety ([`fetch_link_meta`], [`Ureq`]): a page is fetched
//! here with a client of its own: no cookies or credentials, 4 s for the
//! whole fetch, 3 redirects at most, 256 KiB of body at most, HTML and JSON
//! only. A host that is localhost, private, link-local or unspecified is
//! refused: by its name in the address, again at every redirect, and again
//! by the addresses its name resolves to (`PublicOnly`), so a public name
//! pointing at a private address is refused too. An address carrying
//! userinfo is never fetched. The Slack path is the only one with
//! credentials, and the engine picks the server and the tool.
//!
//! What scripts see, in every window:
//!   `forge.link.titles`   { [address] = label } for each address asked
//!                         about whose title is known (the chip's words,
//!                         cut to [`TITLE_MAX_GRAPHEMES`])
//! Calls:
//!   forge.link.enable(on)    the setting, as Settings holds it (off until
//!                            said). Refused to a template in preview
//!   forge.link.want(url)     asks for `url`'s title, once an address; the
//!                            answer comes in `forge.link.titles`. Rejected
//!                            while the setting is off (nothing is fetched)
//!                            and to a template in preview
//!   forge.link.compact(url)  (a function) the label with no title
//!   forge.link.chip(look)    { label, size, ink, wash, glyph, font } drawn
//!                            as a chip: { code, w, h, descent }, an SVG
//!                            with its words as outlines and its box in EM
//!                            of `size` (a textarea atom's picture)

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io::Read,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use unicode_segmentation::UnicodeSegmentation;
use zeron_proto::slack_link::parse_slack_permalink;
use zgx_script::{ScriptHost, Shared, Value};

/// Most grapheme clusters of a title a chip shows before an ellipsis.
pub const TITLE_MAX_GRAPHEMES: usize = 24;
/// Most grapheme clusters of an address with no title. Sized to Slack's
/// compact link chip (`app.notion.com/p/cursorai/Ticket-Lifec…`).
pub const URL_MAX_GRAPHEMES: usize = 38;
/// At most this many query key names stay in a compact label.
const QUERY_KEY_LIMIT: usize = 2;
/// The most of a response's body read (HTML or oEmbed JSON).
const BODY_MAX_BYTES: usize = 256 * 1024;
/// How long a whole fetch may take, its redirects included.
const FETCH_TIMEOUT: Duration = Duration::from_secs(4);
/// How many redirects are followed.
const REDIRECT_LIMIT: usize = 3;
/// How many addresses' answers are kept.
const MOST_URLS: usize = 512;
/// How many chips' pictures are kept.
const MOST_CHIPS: usize = 256;

/// What kind of thing an address is, for its chip's words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Generic,
    Video,
    Repo,
    Doc,
    Image,
}

/// What's known of one address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkMeta {
    pub url: String,
    pub title: String,
    pub host: String,
    pub kind: LinkKind,
}

// ── labels ───────────────────────────────────────────────────────────────

/// Cut to `max` grapheme clusters, with `…`. By grapheme, so a combining
/// mark or an emoji sequence is never split.
fn truncate_graphemes(text: &str, max: usize) -> String {
    let mut count = 0usize;
    let mut end = 0usize;
    for (ix, grapheme) in text.grapheme_indices(true) {
        if count >= max {
            let mut out = text[..end].to_string();
            out.push('…');
            return out;
        }
        count += 1;
        end = ix + grapheme.len();
    }
    text.to_string()
}

/// A title on one line, cut to `max` graphemes with `…`.
pub fn truncate_title(title: &str, max: usize) -> String {
    let trimmed = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.is_empty() {
        return String::new();
    }
    truncate_graphemes(&trimmed, max)
}

/// Without the characters that can lie about what a label says: controls,
/// zero-width spaces and bidi marks and overrides (a right-to-left override
/// turns round what follows it). ZWJ and ZWNJ stay: scripts and emoji use
/// them, and they hold grapheme clusters together. Whitespace becomes a
/// no-break space, so a label never wraps.
fn sanitize_label(input: &str) -> String {
    input
        .chars()
        .filter(|ch| {
            !ch.is_control()
                && !matches!(ch,
                    '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
        })
        .map(|ch| if ch.is_whitespace() { '\u{00A0}' } else { ch })
        .collect()
}

/// Query keys that read as credentials, tokens or personal data, matched as
/// stems of the key without its punctuation (`access-token` and `X_Api_Key`
/// both). Matching too much is fine: the label is decoration, the address
/// is what's sent.
const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "pwd",
    "key",
    "auth",
    "session",
    "sid",
    "sig",
    "credential",
    "jwt",
    "bearer",
    "otp",
    "email",
    "phone",
    "code",
    "state",
    "nonce",
    "hash",
    "assertion",
    "ticket",
    "invite",
    "share",
    "login",
    "user",
    "account",
];

fn query_key_is_sensitive(key: &str) -> bool {
    let normalized: String = key.chars().filter(|ch| ch.is_ascii_alphanumeric()).map(|ch| ch.to_ascii_lowercase()).collect();
    SENSITIVE_QUERY_KEYS.iter().any(|stem| normalized.contains(stem))
}

/// What a chip says of an address whose title never came, as Slack's
/// compact links do. Only what shows: the draft keeps the address. In
/// order:
/// - `http://` / `https://` and a leading `www.` go
/// - userinfo (`user:pass@host`) goes, so credentials never show
/// - the fragment goes (implicit-flow tokens live there)
/// - host and path stay, with up to [`QUERY_KEY_LIMIT`] query key *names*
///   that aren't sensitive, never a value
/// - cut to [`URL_MAX_GRAPHEMES`] with `…`
pub fn compact_url_label(url: &str) -> String {
    compact_url_label_within(url, URL_MAX_GRAPHEMES)
}

fn compact_url_label_within(url: &str, max: usize) -> String {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = ["https://", "http://"].iter().find(|scheme| lower.starts_with(**scheme)).map_or(trimmed, |scheme| &trimmed[scheme.len()..]);
    let rest = rest.split('#').next().unwrap_or(rest);

    let (authority, tail) = match rest.find(['/', '?']) {
        Some(ix) => rest.split_at(ix),
        None => (rest, ""),
    };
    // Everything before the last `@` is userinfo, never a host.
    let authority = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let mut host = authority.trim().to_ascii_lowercase();
    if let Some(stripped) = host.strip_prefix("www.")
        && stripped.contains('.')
    {
        host = stripped.to_string();
    }

    let (path, query) = match tail.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (tail, None),
    };
    let path = path.trim_end_matches('/');

    let query_hint = query
        .map(|query| {
            let keys: Vec<&str> = query
                .split('&')
                .filter_map(|pair| {
                    let key = pair.split('=').next().unwrap_or("").trim();
                    (!key.is_empty() && !query_key_is_sensitive(key)).then_some(key)
                })
                .take(QUERY_KEY_LIMIT)
                .collect();
            if keys.is_empty() { String::new() } else { format!("?{}", keys.join("&")) }
        })
        .unwrap_or_default();

    // An address with no host left (`https://user:pass@`) says nothing, on
    // purpose, rather than its credentials.
    truncate_graphemes(&sanitize_label(&format!("{host}{path}{query_hint}")), max)
}

/// A chip's words: the title cut short, or the host when there's none.
pub fn chip_label(meta: &LinkMeta) -> String {
    let title = truncate_title(&meta.title, TITLE_MAX_GRAPHEMES);
    let mut label = if title.is_empty() { meta.host.clone() } else { title };
    if matches!(meta.kind, LinkKind::Video) {
        label = format!("▶\u{00A0}{label}");
    }
    // (No-break spaces: a chip never wraps inside its words. And nothing
    // a page's title could turn the line round with.)
    sanitize_label(&label)
}

// ── which addresses may be fetched ───────────────────────────────────────

/// Whether `ip` is one a page is never fetched from: this machine, a
/// private or link-local network, the unspecified address, the carrier
/// range (100.64/10); an IPv6 address that maps one of those.
fn ip_is_blocked(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => v4_is_blocked(ip),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(mapped) => v4_is_blocked(mapped),
            None => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local() || ip.is_unspecified(),
        },
    }
}

fn v4_is_blocked(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.octets()[0] == 100 && (ip.octets()[1] & 0b1100_0000) == 0b0100_0000 // 100.64/10
}

/// Whether `host`, as an address names it, is refused (at every redirect
/// too).
pub fn host_is_blocked(host: &str) -> bool {
    let host = host.trim().trim_matches(|c| c == '[' || c == ']').trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host == "0"
        || host == "metadata.google.internal"
    {
        return true;
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return v4_is_blocked(ip);
    }
    if let Ok(ip) = host.parse::<Ipv6Addr>() {
        return ip_is_blocked(IpAddr::V6(ip));
    }
    false
}

/// The host of an absolute `http(s)` address, in lower case. None for a
/// relative one, and for one carrying userinfo (credentials never leave).
pub fn url_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?.trim();
    if authority.is_empty() {
        return None;
    }
    if authority.contains('@') {
        return None;
    }
    let host = if let Some(inner) = authority.strip_prefix('[') { inner.split(']').next()?.to_string() } else { authority.split(':').next()?.to_string() };
    let host = host.trim().to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Whether this absolute address may be fetched: its scheme and its host.
pub fn url_is_fetch_allowed(url: &str) -> bool {
    let Some(host) = url_host(url) else {
        return false;
    };
    !host_is_blocked(&host)
}

// ── reading a page ───────────────────────────────────────────────────────

fn is_youtube_host(host: &str) -> bool {
    matches!(host, "youtube.com" | "www.youtube.com" | "m.youtube.com" | "youtu.be" | "www.youtu.be")
}

fn is_github_host(host: &str) -> bool {
    matches!(host, "github.com" | "www.github.com")
}

fn guess_kind(url: &str, host: &str, og_type: Option<&str>) -> LinkKind {
    if is_youtube_host(host) {
        return LinkKind::Video;
    }
    if let Some(t) = og_type {
        let t = t.to_ascii_lowercase();
        if t.contains("video") {
            return LinkKind::Video;
        }
        if t.contains("image") {
            return LinkKind::Image;
        }
        if t.contains("article") || t.contains("doc") {
            return LinkKind::Doc;
        }
    }
    if is_github_host(host) {
        let path = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).and_then(|rest| rest.split_once('/').map(|(_, path)| path)).unwrap_or("");
        let segments: Vec<_> = path.split(['/', '?', '#']).filter(|s| !s.is_empty()).take(3).collect();
        if segments.len() >= 2 && segments[0] != "settings" && segments[0] != "orgs" {
            return LinkKind::Repo;
        }
    }
    let lower = url.to_ascii_lowercase();
    if lower.ends_with(".png") || lower.ends_with(".jpg") || lower.ends_with(".jpeg") || lower.ends_with(".gif") || lower.ends_with(".webp") || lower.ends_with(".svg") {
        return LinkKind::Image;
    }
    if lower.contains("/docs/") || lower.contains("/documentation") {
        return LinkKind::Doc;
    }
    LinkKind::Generic
}

fn decode_basic_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(ch) = rest.chars().next() {
        if ch == '&'
            && let Some(end) = rest.find(';')
        {
            let entity = &rest[..=end];
            let decoded = match entity {
                "&amp;" => Some('&'),
                "&lt;" => Some('<'),
                "&gt;" => Some('>'),
                "&quot;" => Some('"'),
                "&apos;" | "&#39;" => Some('\''),
                "&nbsp;" => Some(' '),
                _ if entity.starts_with("&#x") || entity.starts_with("&#X") => u32::from_str_radix(&entity[3..entity.len() - 1], 16).ok().and_then(char::from_u32),
                _ if entity.starts_with("&#") => entity[2..entity.len() - 1].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(decoded) = decoded {
                out.push(decoded);
                rest = &rest[entity.len()..];
                continue;
            }
        }
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

fn attr_value<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let lower = tag.to_ascii_lowercase();
    let key = format!("{name}=");
    let rel = lower.find(&key)?;
    let after = &tag[rel + key.len()..];
    let bytes = after.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let quote = bytes[0];
    if quote == b'"' || quote == b'\'' {
        let close = after[1..].find(quote as char)?;
        Some(&after[1..1 + close])
    } else {
        let end = after.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(after.len());
        Some(after[..end].trim())
    }
}

fn meta_content_by_key(html: &str, key_value: &str) -> Option<String> {
    // (Lower-cased once: ASCII alone changes, so its offsets are `html`'s.)
    let lower = html.to_ascii_lowercase();
    let mut search = 0;
    while let Some(rel) = lower[search..].find("<meta") {
        let start = search + rel;
        let Some(end_rel) = html[start..].find('>') else {
            break;
        };
        let tag = &html[start..start + end_rel + 1];
        let matches = attr_value(tag, "name").is_some_and(|v| v.eq_ignore_ascii_case(key_value)) || attr_value(tag, "property").is_some_and(|v| v.eq_ignore_ascii_case(key_value));
        if matches && let Some(content) = attr_value(tag, "content") {
            let decoded = decode_basic_entities(content).trim().to_string();
            if !decoded.is_empty() {
                return Some(decoded);
            }
        }
        search = start + end_rel + 1;
    }
    None
}

fn html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let after = &html[start..];
    let open_end = after.find('>')?;
    let rest = &after[open_end + 1..];
    let close = rest.to_ascii_lowercase().find("</title>")?;
    let raw = rest[..close].trim();
    let decoded = decode_basic_entities(raw).trim().to_string();
    (!decoded.is_empty()).then_some(decoded)
}

/// A page's HTML as what's known of it (Open Graph, Twitter, `<title>`).
pub fn parse_html_meta(html: &str, url: &str, host: &str) -> Option<LinkMeta> {
    let title = meta_content_by_key(html, "og:title").or_else(|| meta_content_by_key(html, "twitter:title")).or_else(|| html_title(html))?;
    let og_type = meta_content_by_key(html, "og:type");
    let kind = guess_kind(url, host, og_type.as_deref());
    Some(LinkMeta { url: url.to_string(), title, host: host.to_string(), kind })
}

/// YouTube's, or any, oEmbed JSON (`title`, and `type` if it says).
pub fn parse_oembed_json(body: &str, url: &str, host: &str) -> Option<LinkMeta> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let title = value.get("title")?.as_str()?.trim();
    if title.is_empty() {
        return None;
    }
    let oembed_type = value.get("type").and_then(|v| v.as_str());
    let kind = if oembed_type == Some("video") || is_youtube_host(host) { LinkKind::Video } else { guess_kind(url, host, oembed_type) };
    Some(LinkMeta { url: url.to_string(), title: decode_basic_entities(title), host: host.to_string(), kind })
}

fn looks_like_html(content_type: Option<&str>, body: &[u8]) -> bool {
    if let Some(ct) = content_type {
        let ct = ct.to_ascii_lowercase();
        if ct.contains("text/html") || ct.contains("application/xhtml") {
            return true;
        }
        if ct.contains("json") || ct.contains("image/") || ct.contains("octet-stream") {
            return false;
        }
    }
    let prefix = String::from_utf8_lossy(&body[..body.len().min(256)]);
    let trimmed = prefix.trim_start();
    trimmed.starts_with("<!DOCTYPE") || trimmed.starts_with("<!doctype") || trimmed.starts_with("<html") || trimmed.starts_with("<HTML") || trimmed.contains("<title") || trimmed.contains("<meta")
}

fn urlencoding_minimal(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

// ── the fetch ────────────────────────────────────────────────────────────

/// One answer to one GET, no redirect followed.
#[derive(Debug, Clone, Default, PartialEq)]
struct Reply {
    status: u16,
    /// Where a redirect points, as the server wrote it.
    location: Option<String>,
    content_type: Option<String>,
    /// The body, or `None` when it's longer than [`BODY_MAX_BYTES`].
    body: Option<Vec<u8>>,
}

/// What fetches a page: one GET of one address, within `within`, following
/// nothing and sending nothing of the person's (no cookies, no
/// credentials). The app's is [`Ureq`]; a test's answers from a table, so
/// no test reaches the network.
trait Http {
    fn get(&self, url: &str, accept: &str, within: Duration) -> Option<Reply>;
}

const ACCEPT_PAGE: &str = "text/html,application/xhtml+xml;q=0.9,*/*;q=0.1";
const ACCEPT_JSON: &str = "application/json";

/// `url` fetched, its redirects followed while each is allowed: at most
/// [`REDIRECT_LIMIT`] of them, each one's address held to
/// [`url_is_fetch_allowed`] before it's asked for, all within `deadline`.
/// `None` for anything but a body that came whole with a 2xx.
fn get_following(http: &dyn Http, url: &str, accept: &str, deadline: Instant) -> Option<Reply> {
    let mut at = url.to_string();
    let mut followed = 0;
    loop {
        if !url_is_fetch_allowed(&at) {
            return None;
        }
        let within = deadline.checked_duration_since(Instant::now()).filter(|left| !left.is_zero())?;
        let reply = http.get(&at, accept, within)?;
        match reply.status {
            200..=299 => return reply.body.as_ref().is_some_and(|body| !body.is_empty()).then_some(reply),
            301 | 302 | 303 | 307 | 308 => {
                if followed >= REDIRECT_LIMIT {
                    return None;
                }
                followed += 1;
                // (Resolved against where it came from: a server may write
                // a path alone. Anything but http(s) fails the check above.)
                at = url::Url::parse(&at).ok()?.join(reply.location.as_deref()?).ok()?.to_string();
            }
            _ => return None,
        }
    }
}

/// What's known of the page at `url`, fetched through `http`. `None` for an
/// address that may not be fetched and for every failure.
fn fetch_link_meta(http: &dyn Http, url: &str) -> Option<LinkMeta> {
    if !url_is_fetch_allowed(url) {
        return None;
    }
    let host = url_host(url)?;
    let deadline = Instant::now() + FETCH_TIMEOUT;
    if is_youtube_host(&host) {
        let endpoint = format!("https://www.youtube.com/oembed?url={}&format=json", urlencoding_minimal(url));
        let said = get_following(http, &endpoint, ACCEPT_JSON, deadline).and_then(|reply| parse_oembed_json(&String::from_utf8_lossy(reply.body.as_deref()?), url, &host));
        if said.is_some() {
            return said;
        }
    }
    let reply = get_following(http, url, ACCEPT_PAGE, deadline)?;
    let body = reply.body.as_deref()?;
    if !looks_like_html(reply.content_type.as_deref(), body) {
        // Not a page: nothing to say, unless the address is a picture's
        // (its file's name).
        let kind = guess_kind(url, &host, None);
        if matches!(kind, LinkKind::Image) {
            let name = url.rsplit('/').next().and_then(|s| s.split('?').next()).unwrap_or(host.as_str()).to_string();
            return Some(LinkMeta { url: url.to_string(), title: name, host, kind });
        }
        return None;
    }
    parse_html_meta(&String::from_utf8_lossy(body), url, &host)
}

/// Names resolved as the system resolves them, and refused when any address
/// one resolves to is this machine's or a private network's: a public name
/// pointing inward (DNS rebinding, a split-horizon name) reaches nothing.
struct PublicOnly;

impl ureq::Resolver for PublicOnly {
    fn resolve(&self, netloc: &str) -> std::io::Result<Vec<SocketAddr>> {
        let found: Vec<SocketAddr> = netloc.to_socket_addrs()?.collect();
        if found.iter().any(|addr| ip_is_blocked(addr.ip())) {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "link preview: a private address"));
        }
        Ok(found)
    }
}

/// The app's fetcher: a client kept for link previews alone. It holds no
/// cookies (this crate's ureq is built without them) and is given no
/// credentials, follows no redirect itself ([`get_following`] does, checking
/// each), takes no proxy from the environment, and resolves names through
/// [`PublicOnly`].
struct Ureq(ureq::Agent);

impl Ureq {
    fn new() -> Ureq {
        Ureq(ureq::AgentBuilder::new().redirects(0).resolver(PublicOnly).try_proxy_from_env(false).user_agent("ZeronLinkPreview/1.0").timeout(FETCH_TIMEOUT).build())
    }
}

impl Http for Ureq {
    fn get(&self, url: &str, accept: &str, within: Duration) -> Option<Reply> {
        let response = match self.0.get(url).timeout(within).set("Accept", accept).call() {
            Ok(response) => response,
            Err(ureq::Error::Status(status, _)) => return Some(Reply { status, ..Reply::default() }),
            Err(_) => return None,
        };
        let status = response.status();
        let location = response.header("Location").map(str::to_owned);
        let content_type = response.header("Content-Type").map(str::to_owned);
        let declared = response.header("Content-Length").and_then(|len| len.parse::<u64>().ok());
        if !(200..=299).contains(&status) || declared.is_some_and(|len| len > BODY_MAX_BYTES as u64) {
            return Some(Reply { status, location, content_type, body: None });
        }
        // (One byte past the cap is read, to tell a body that fits from one
        // that doesn't; never more.)
        let mut body = Vec::new();
        response.into_reader().take(BODY_MAX_BYTES as u64 + 1).read_to_end(&mut body).ok()?;
        let body = (body.len() <= BODY_MAX_BYTES).then_some(body);
        Some(Reply { status, location, content_type, body })
    }
}

// ── what's kept ──────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
enum Entry {
    Loading,
    Ready(LinkMeta),
    /// Refused, failed or not a page: the chip keeps its compact address.
    Failed,
}

/// The answers kept, by address, in the order first asked.
#[derive(Default)]
struct Cache {
    entries: HashMap<String, Entry>,
    order: Vec<String>,
}

impl Cache {
    /// What's known of `url`: `None` while it loads and after it failed.
    fn snapshot(&self, url: &str) -> Option<&LinkMeta> {
        match self.entries.get(url) {
            Some(Entry::Ready(meta)) => Some(meta),
            _ => None,
        }
    }

    /// Claims `url`: true the first time it's seen.
    fn begin_load(&mut self, url: &str) -> bool {
        if self.entries.contains_key(url) {
            return false;
        }
        if self.entries.len() >= MOST_URLS {
            self.entries.clear();
            self.order.clear();
        }
        self.entries.insert(url.to_string(), Entry::Loading);
        self.order.push(url.to_string());
        true
    }

    fn store(&mut self, url: &str, meta: Option<LinkMeta>) {
        if !self.entries.contains_key(url) {
            self.order.push(url.to_string());
        }
        self.entries.insert(url.to_string(), meta.map_or(Entry::Failed, Entry::Ready));
    }

    /// `url` forgotten with no verdict, so it's asked again next time.
    fn forget(&mut self, url: &str) {
        self.entries.remove(url);
        self.order.retain(|known| known != url);
    }

    /// `forge.link.titles`: each address with a title, and its chip's words.
    fn titles(&self) -> Value {
        Value::record(self.order.iter().filter_map(|url| Some((url.as_str(), Value::from(chip_label(self.snapshot(url)?).as_str())))))
    }
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::default();
    /// The setting, as Settings last said it (off until it does).
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    /// Each window's `forge.link.titles`.
    static WINDOWS: RefCell<Vec<Shared>> = RefCell::default();
    /// The chips drawn, by what was asked.
    static CHIPS: RefCell<HashMap<String, Option<Chip>>> = RefCell::default();
}

fn publish() {
    let value = CACHE.with_borrow(Cache::titles);
    let all: Vec<Shared> = WINDOWS.with_borrow(|windows| windows.clone());
    for titles in all {
        titles.set(value.clone());
    }
}

/// `forge.link.titles` and the calls, for a window.
pub fn install(host: &ScriptHost) {
    let titles = host.shared("forge.link.titles", CACHE.with_borrow(Cache::titles));
    WINDOWS.with_borrow_mut(|windows| windows.push(titles));
    host.action("forge.link.enable", |on| {
        // (A template in preview can't turn on what fetches pages. Quietly:
        // the app's own script says the setting as it loads.)
        if crate::plugins::preview::refuse("forge.link.enable").is_err() {
            return;
        }
        ENABLED.set(on.truthy());
    });
    host.async_action("forge.link.want", |url| {
        let url = crate::auth::text(&url);
        async move {
            // (It reads whatever address it's given.)
            crate::plugins::preview::refuse("forge.link.want")?;
            want(url).await
        }
    });
    install_drawing(host);
}

/// What draws a chip and reads nothing: an address made short, and the
/// chip's picture. (The visual audit's host has these alone.)
pub fn install_drawing(host: &ScriptHost) {
    host.function("forge.link.compact", |url| Value::from(compact_url_label(&crate::auth::text(&url)).as_str()));
    host.async_action("forge.link.chip", |arg| {
        let look = ChipLook::of(&arg);
        async move { chip(look).await.map(|chip| chip.value()).ok_or_else(|| "failed".to_string()) }
    });
}

/// `url`'s title asked for, the first time it's seen: the engine for a
/// Slack permalink, else the page itself, off this thread. Nothing while
/// the setting is off.
async fn want(url: String) -> Result<Value, String> {
    if !ENABLED.get() {
        return Err("off".into());
    }
    if !url_is_fetch_allowed(&url) {
        CACHE.with_borrow_mut(|cache| {
            if cache.begin_load(&url) {
                cache.store(&url, None);
            }
        });
        return Ok(Value::Nil);
    }
    if !CACHE.with_borrow_mut(|cache| cache.begin_load(&url)) {
        return Ok(Value::Nil);
    }
    let meta = if parse_slack_permalink(&url).is_some() {
        match crate::chat::forge_slack_chip_label(url.clone()).await {
            Ok(label) => label.map(|title| LinkMeta { title, host: url_host(&url).unwrap_or_default(), url: url.clone(), kind: LinkKind::Generic }),
            // No engine to ask: no verdict, asked again next time.
            Err(_) => {
                CACHE.with_borrow_mut(|cache| cache.forget(&url));
                return Ok(Value::Nil);
            }
        }
    } else {
        let asked = url.clone();
        crate::favicons::off_thread(move || fetch_link_meta(&Ureq::new(), &asked)).await.flatten()
    };
    let known = meta.is_some();
    CACHE.with_borrow_mut(|cache| cache.store(&url, meta));
    if known {
        publish();
    }
    Ok(Value::Nil)
}

// ── a chip's picture ─────────────────────────────────────────────────────

/// A chip as the composer asks for it: its words, the draft's type size in
/// points, its colours (`#rrggbb` or `#rrggbbaa`) and the interface's font.
#[derive(Clone, Debug, Default, PartialEq)]
struct ChipLook {
    label: String,
    size: f32,
    ink: String,
    wash: String,
    glyph: String,
    font: String,
}

impl ChipLook {
    fn of(arg: &Value) -> ChipLook {
        let text = |name: &str| arg.field(name).map(crate::auth::text).unwrap_or_default();
        let size = match arg.field("size") {
            Some(Value::Num(n)) if n.is_finite() => (*n as f32).clamp(8., 40.),
            _ => 14.,
        };
        ChipLook { label: text("label"), size, ink: text("ink"), wash: text("wash"), glyph: text("glyph"), font: text("font") }
    }

    fn key(&self) -> String {
        format!("{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}", self.label, self.size, self.ink, self.wash, self.glyph, self.font)
    }
}

/// A chip drawn: an SVG with its words as outlines, and its box in EM of
/// the size it was asked at (its width, its height, how far it reaches
/// below the baseline).
#[derive(Clone, Debug, PartialEq)]
struct Chip {
    code: String,
    w: f32,
    h: f32,
    descent: f32,
}

impl Chip {
    fn value(&self) -> Value {
        Value::record([
            ("code", Value::from(self.code.as_str())),
            ("w", Value::from(f64::from(self.w))),
            ("h", Value::from(f64::from(self.h))),
            ("descent", Value::from(f64::from(self.descent))),
        ])
    }
}

async fn chip(look: ChipLook) -> Option<Chip> {
    let key = look.key();
    if let Some(kept) = CHIPS.with_borrow(|chips| chips.get(&key).cloned()) {
        return kept;
    }
    let drawn = crate::favicons::off_thread(move || draw_chip(&look)).await.flatten();
    CHIPS.with_borrow_mut(|chips| {
        if chips.len() >= MOST_CHIPS {
            chips.clear();
        }
        chips.insert(key, drawn.clone());
    });
    drawn
}

/// This machine's fonts and the app's own (Geist), which the chip's words
/// are set in unless the interface's font is another.
fn chip_fonts() -> Arc<usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = (*crate::mermaid::fonts()).clone();
            db.load_font_data(include_bytes!("../fonts/Geist.ttf").to_vec());
            Arc::new(db)
        })
        .clone()
}

/// `#rrggbb` and how opaque, of `#rgb`, `#rrggbb` or `#rrggbbaa`.
fn paint(color: &str, fallback: &str) -> (String, f32) {
    let hex = color.trim().trim_start_matches('#');
    let ok = hex.chars().all(|c| c.is_ascii_hexdigit());
    match (ok, hex.len()) {
        (true, 3) => (format!("#{}", hex.chars().flat_map(|c| [c, c]).collect::<String>()), 1.),
        (true, 6) => (format!("#{hex}"), 1.),
        (true, 8) => (format!("#{}", &hex[..6]), f32::from(u8::from_str_radix(&hex[6..], 16).unwrap_or(255)) / 255.),
        _ => (fallback.to_string(), 1.),
    }
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The globe (assets/icons/ui/global.svg), on a 24 by 24 grid.
const GLOBE: &str = "<path d=\"M22 12a10 10 0 1 1-20.001 0A10 10 0 0 1 22 12Z\"/><path d=\"M16 12c0 1.313-.104 2.614-.305 3.827c-.2 1.213-.495 2.315-.867 3.244c-.371.929-.812 1.665-1.297 2.168c-.486.502-1.006.761-1.531.761s-1.045-.259-1.53-.761c-.486-.503-.927-1.24-1.298-2.168c-.372-.929-.667-2.03-.868-3.244A23.6 23.6 0 0 1 8 12c0-1.313.103-2.614.304-3.827s.496-2.315.868-3.244c.371-.929.812-1.665 1.297-2.168C10.955 2.26 11.475 2 12 2s1.045.259 1.53.761c.486.503.927 1.24 1.298 2.168c.372.929.667 2.03.867 3.244C15.897 9.386 16 10.687 16 12Z\"/><path stroke-linecap=\"round\" d=\"M2 12h20\"/>";

/// A chip's picture: a rounded wash, the globe, then the label, set in the
/// interface's font and written as outlines (zgx draws no SVG text). Its
/// box is a line's: the label's baseline is the draft's.
fn draw_chip(look: &ChipLook) -> Option<Chip> {
    let label = look.label.trim();
    if label.is_empty() {
        return None;
    }
    let size = look.size;
    // (A family a person chose is its token quoted: ds/look's font_theme.)
    let family: String = look.font.trim().trim_matches('"').chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_')).collect();
    let family = if family.is_empty() { "Geist".to_string() } else { format!("{family}, Geist") };
    let options = usvg::Options {
        font_family: "Geist".into(),
        fontdb: chip_fonts(),
        image_href_resolver: usvg::ImageHrefResolver { resolve_data: Box::new(|_, _, _| None), resolve_string: Box::new(|_, _| None) },
        ..Default::default()
    };
    let (ink, ink_opacity) = paint(&look.ink, "#808080");
    let words = |x: f32, y: f32| format!("<text x=\"{x}\" y=\"{y}\" font-family=\"{family}\" font-size=\"{size}\" fill=\"{ink}\" fill-opacity=\"{ink_opacity}\">{}</text>", xml(label));
    // How wide the words set: by the fonts' advances.
    let alone = format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4000\" height=\"{0}\">{1}</svg>", size * 2., words(0., size));
    let tree = usvg::Tree::from_str(&alone, &options).ok()?;
    fn text_of(group: &usvg::Group) -> Option<&usvg::Text> {
        group.children().iter().find_map(|node| match node {
            usvg::Node::Text(text) => Some(&**text),
            usvg::Node::Group(group) => text_of(group),
            _ => None,
        })
    }
    let set = text_of(tree.root())?.bounding_box();
    let text_w = (set.x() + set.width()).ceil();
    if !(text_w >= 1.) {
        return None;
    }
    // The box: a line of the draft's, the baseline where the draft's is;
    // the wash a point in from its top and bottom, the globe before the
    // words.
    let h = (size * 1.43).round();
    let descent = (size * 0.36).round();
    let (pad, icon, gap) = (5., (size * 0.86).round(), 4.);
    let text_x = pad + icon + gap;
    let w = text_x + text_w + pad;
    let (wash, wash_opacity) = paint(&look.wash, "#808080");
    let (glyph, glyph_opacity) = paint(&look.glyph, "#808080");
    let whole = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\
<rect x=\"0\" y=\"1\" width=\"{w}\" height=\"{}\" rx=\"5\" fill=\"{wash}\" fill-opacity=\"{wash_opacity}\"/>\
<g transform=\"translate({pad} {}) scale({})\" fill=\"none\" stroke=\"{glyph}\" stroke-opacity=\"{glyph_opacity}\" stroke-width=\"1.5\">{GLOBE}</g>\
{}</svg>",
        h - 2.,
        (h - icon) / 2.,
        icon / 24.,
        words(text_x, h - descent),
    );
    let tree = usvg::Tree::from_str(&whole, &options).ok()?;
    // (Text written as the paths it was laid out to.)
    let code = tree.to_string(&usvg::WriteOptions::default());
    Some(Chip { code, w: w / size, h: h / size, descent: descent / size })
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, future::Future};

    use super::*;

    // ── the GPUI app's (crates/ui link_unfurl.rs) ────────────────────────

    #[test]
    fn truncate_title_adds_ellipsis_at_grapheme_boundary() {
        assert_eq!(truncate_title("hello world", 100), "hello world");
        assert_eq!(truncate_title("  spaced   out  ", 100), "spaced out");
        let long = "iOS 27 Beta 5 Released With These Changes Today";
        let clipped = truncate_title(long, 24);
        assert!(clipped.ends_with('…'), "{clipped}");
        assert_eq!(clipped.graphemes(true).count(), 25); // 24 + ellipsis
        assert!(clipped.starts_with("iOS 27 Beta 5 Released"));
    }

    #[test]
    fn compact_label_drops_scheme_and_trivial_www() {
        assert_eq!(compact_url_label("https://www.example.com/pricing"), "example.com/pricing");
        assert_eq!(compact_url_label("http://example.com"), "example.com");
        // Only a *trivial* www.: a host that is nothing but `www.` keeps it.
        assert_eq!(compact_url_label("https://www.com"), "www.com");
        // Ports stay (they say where it goes); a trailing slash goes.
        assert_eq!(compact_url_label("HTTPS://Example.COM:8080/api/"), "example.com:8080/api");
    }

    #[test]
    fn compact_label_keeps_useful_path_context() {
        assert_eq!(compact_url_label("https://github.com/zeronsh/comet/pull/31"), "github.com/zeronsh/comet/pull/31");
        assert_eq!(compact_url_label("https://example.com/a#section-two"), "example.com/a", "fragments can carry implicit-flow tokens");
    }

    #[test]
    fn compact_label_truncates_like_slack() {
        let label = compact_url_label("https://app.notion.com/p/cursorai/Ticket-Lifecycle-And-Escalation-Policy");
        assert!(label.starts_with("app.notion.com/p/cursorai/Ticket-Lifec"), "{label}");
        assert!(label.ends_with('…'), "{label}");
        assert_eq!(label.graphemes(true).count(), URL_MAX_GRAPHEMES + 1);
        assert!(!label.contains(' '), "a label must never wrap");
    }

    #[test]
    fn compact_label_is_unicode_safe() {
        // Cut by grapheme cluster, never inside one.
        let label = compact_url_label_within("https://e.com/👩‍👩‍👧‍👦café", 8);
        assert_eq!(label, "e.com/👩‍👩‍👧‍👦c…");
        assert!(compact_url_label("https://münchen.example/straße").starts_with("münchen.example"));
        // A bidi override could turn a host round: gone.
        let spoof = compact_url_label("https://example.com/\u{202E}gnp.exe");
        assert_eq!(spoof, "example.com/gnp.exe");
        assert!(compact_url_label("https://e.com/a\u{200B}b").ends_with("/ab"));
    }

    #[test]
    fn compact_label_redacts_credentials_and_query_values() {
        assert_eq!(compact_url_label("https://user:hunter2@files.example.com/d/report"), "files.example.com/d/report", "userinfo must never be displayed");
        assert_eq!(compact_url_label("https://example.com/reset?token=abc123"), "example.com/reset", "sensitive keys drop entirely");
        assert_eq!(compact_url_label("https://www.youtube.com/watch?v=UurPE4u4bUE"), "youtube.com/watch?v", "safe key names give context without leaking the value");
        assert_eq!(compact_url_label("https://example.com/s?a=1&b=2&c=3&d=4"), "example.com/s?a&b", "at most two key names");
        assert_eq!(compact_url_label("https://drive.example.com/f?ACCESS-Token=x&Password=y"), "drive.example.com/f");
        assert_eq!(compact_url_label("https://user:pass@"), "", "nothing safe is left to show");
    }

    #[test]
    fn chip_label_prefixes_video_and_uses_nbsp() {
        let meta = LinkMeta { url: "https://www.youtube.com/watch?v=UurPE4u4bUE".into(), title: "iOS 27 Beta 5 Released".into(), host: "www.youtube.com".into(), kind: LinkKind::Video };
        let label = chip_label(&meta);
        assert!(label.starts_with("▶\u{00A0}"));
        assert!(label.contains('\u{00A0}'));
        assert!(!label.contains(' '));
    }

    #[test]
    fn host_blocks_private_and_localhost() {
        assert!(host_is_blocked("localhost"));
        assert!(host_is_blocked("Foo.LOCAL"));
        assert!(host_is_blocked("127.0.0.1"));
        assert!(host_is_blocked("10.0.0.5"));
        assert!(host_is_blocked("192.168.1.1"));
        assert!(host_is_blocked("172.16.3.4"));
        assert!(host_is_blocked("169.254.1.1"));
        assert!(host_is_blocked("::1"));
        assert!(host_is_blocked("fc00::1"));
        assert!(!host_is_blocked("youtube.com"));
        assert!(!host_is_blocked("example.com"));
        assert!(!url_is_fetch_allowed("http://127.0.0.1/secret"));
        assert!(!url_is_fetch_allowed("https://user:pass@example.com/a"));
        assert!(url_is_fetch_allowed("https://www.youtube.com/watch?v=UurPE4u4bUE"));
    }

    #[test]
    fn parse_html_prefers_open_graph_title() {
        let html = r#"
            <html><head>
              <title>Fallback &amp; Title</title>
              <meta property="og:title" content="OG &quot;Title&quot;" />
              <meta property="og:type" content="video.other" />
            </head></html>
        "#;
        let meta = parse_html_meta(html, "https://example.com/v", "example.com").unwrap();
        assert_eq!(meta.title, "OG \"Title\"");
        assert_eq!(meta.kind, LinkKind::Video);
    }

    #[test]
    fn parse_html_falls_back_to_title_tag() {
        let html = "<html><head><title> Docs &lt;page&gt; </title></head></html>";
        let meta = parse_html_meta(html, "https://docs.example.com/a", "docs.example.com").unwrap();
        assert_eq!(meta.title, "Docs <page>");
    }

    #[test]
    fn parse_oembed_youtube() {
        let body = r#"{"title":"iOS 27 Beta 5 Released","type":"video","provider_name":"YouTube"}"#;
        let meta = parse_oembed_json(body, "https://www.youtube.com/watch?v=UurPE4u4bUE", "www.youtube.com").unwrap();
        assert_eq!(meta.title, "iOS 27 Beta 5 Released");
        assert_eq!(meta.kind, LinkKind::Video);
    }

    #[test]
    fn cache_hit_is_instant_and_failure_returns_none() {
        let mut cache = Cache::default();
        let url = "https://example.com/cached";
        assert!(cache.snapshot(url).is_none());
        cache.store(url, Some(LinkMeta { url: url.into(), title: "Cached Page".into(), host: "example.com".into(), kind: LinkKind::Generic }));
        assert_eq!(cache.snapshot(url).unwrap().title, "Cached Page");
        cache.store(url, None);
        assert!(cache.snapshot(url).is_none());
    }

    #[test]
    fn github_path_guesses_repo_kind() {
        assert_eq!(guess_kind("https://github.com/zeronsh/comet", "github.com", None), LinkKind::Repo);
        assert_eq!(guess_kind("https://cdn.example.com/shot.png", "cdn.example.com", None), LinkKind::Image);
    }

    // ── the fetch's policy, through a client that reaches nothing ────────

    /// A client that answers from a table and keeps what it was asked.
    #[derive(Default)]
    struct Fake {
        pages: HashMap<String, Reply>,
        asked: RefCell<Vec<(String, String)>>,
    }

    impl Fake {
        fn page(mut self, url: &str, reply: Reply) -> Fake {
            self.pages.insert(url.to_string(), reply);
            self
        }

        fn asked(&self) -> Vec<String> {
            self.asked.borrow().iter().map(|(url, _)| url.clone()).collect()
        }
    }

    impl Http for Fake {
        fn get(&self, url: &str, accept: &str, within: Duration) -> Option<Reply> {
            assert!(within <= FETCH_TIMEOUT, "a hop is given only what's left of the fetch's time");
            self.asked.borrow_mut().push((url.to_string(), accept.to_string()));
            self.pages.get(url).cloned()
        }
    }

    fn html(title: &str) -> Reply {
        Reply { status: 200, location: None, content_type: Some("text/html; charset=utf-8".into()), body: Some(format!("<html><head><title>{title}</title></head></html>").into_bytes()) }
    }

    fn to(location: &str) -> Reply {
        Reply { status: 302, location: Some(location.into()), ..Reply::default() }
    }

    fn title(http: &Fake, url: &str) -> Option<String> {
        fetch_link_meta(http, url).map(|meta| meta.title)
    }

    #[test]
    fn a_page_s_title_is_read_with_a_page_s_accept() {
        let http = Fake::default().page("https://example.com/a", html("A page"));
        assert_eq!(title(&http, "https://example.com/a").as_deref(), Some("A page"));
        assert_eq!(*http.asked.borrow(), [("https://example.com/a".to_string(), ACCEPT_PAGE.to_string())]);
    }

    #[test]
    fn an_address_that_may_not_be_fetched_is_never_asked_for() {
        let http = Fake::default();
        for url in [
            "http://localhost/admin",
            "http://127.0.0.1:8080/",
            "http://10.1.2.3/",
            "http://192.168.0.1/router",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://printer.local/",
            "http://metadata.google.internal/",
            "https://user:pass@example.com/a",
            "ftp://example.com/file",
            "file:///etc/passwd",
            "example.com/no-scheme",
        ] {
            assert_eq!(title(&http, url), None, "{url}");
        }
        assert!(http.asked().is_empty(), "{:?}", http.asked());
    }

    #[test]
    fn a_redirect_is_followed_only_to_where_a_fetch_may_go() {
        // To a public page: followed, a path alone resolved against where
        // it came from.
        let http = Fake::default().page("https://example.com/a", to("/b")).page("https://example.com/b", to("https://other.example/c")).page("https://other.example/c", html("Landed"));
        assert_eq!(title(&http, "https://example.com/a").as_deref(), Some("Landed"));
        assert_eq!(http.asked(), ["https://example.com/a", "https://example.com/b", "https://other.example/c"]);
        // Inward, however it's written: refused, and never asked for.
        for inward in ["http://169.254.169.254/latest/meta-data/", "http://localhost:3000/", "//127.0.0.1/", "http://[::1]/", "https://user:pass@example.com/", "file:///etc/passwd"] {
            let http = Fake::default().page("https://example.com/a", to(inward)).page(inward, html("Inside"));
            assert_eq!(title(&http, "https://example.com/a"), None, "{inward}");
            assert_eq!(http.asked(), ["https://example.com/a"], "{inward}");
        }
        // A redirect that says nowhere.
        let http = Fake::default().page("https://example.com/a", Reply { status: 302, ..Reply::default() });
        assert_eq!(title(&http, "https://example.com/a"), None);
    }

    #[test]
    fn three_redirects_are_followed_and_a_fourth_is_not() {
        let chain = |hops: usize| {
            let mut http = Fake::default();
            for i in 0..hops {
                http = http.page(&format!("https://example.com/{i}"), to(&format!("/{}", i + 1)));
            }
            http.page(&format!("https://example.com/{hops}"), html("The end"))
        };
        let http = chain(REDIRECT_LIMIT);
        assert_eq!(title(&http, "https://example.com/0").as_deref(), Some("The end"));
        assert_eq!(http.asked().len(), REDIRECT_LIMIT + 1);
        let http = chain(REDIRECT_LIMIT + 1);
        assert_eq!(title(&http, "https://example.com/0"), None);
        assert_eq!(http.asked().len(), REDIRECT_LIMIT + 1, "the fourth is never asked for");
        // One that turns on itself ends the same way.
        let http = Fake::default().page("https://example.com/loop", to("/loop"));
        assert_eq!(title(&http, "https://example.com/loop"), None);
        assert_eq!(http.asked().len(), REDIRECT_LIMIT + 1);
    }

    #[test]
    fn a_body_too_long_a_failure_and_what_isn_t_a_page_say_nothing() {
        // (A client says a body past the cap as none.)
        let http = Fake::default().page("https://example.com/big", Reply { body: None, ..html("") });
        assert_eq!(title(&http, "https://example.com/big"), None);
        let http = Fake::default().page("https://example.com/empty", Reply { body: Some(Vec::new()), ..html("") });
        assert_eq!(title(&http, "https://example.com/empty"), None);
        for status in [401, 403, 404, 500] {
            let http = Fake::default().page("https://example.com/no", Reply { status, ..html("Sign in") });
            assert_eq!(title(&http, "https://example.com/no"), None, "{status}");
        }
        // No answer at all (a timeout, no network).
        assert_eq!(title(&Fake::default(), "https://example.com/gone"), None);
        // JSON and bytes aren't pages.
        let json = Reply { content_type: Some("application/json".into()), body: Some(br#"{"title":"Not a page"}"#.to_vec()), ..html("") };
        let http = Fake::default().page("https://example.com/api", json);
        assert_eq!(title(&http, "https://example.com/api"), None);
        // A picture says its file's name.
        let png = Reply { content_type: Some("image/png".into()), body: Some(vec![0x89, b'P', b'N', b'G']), ..html("") };
        let http = Fake::default().page("https://cdn.example.com/shots/one.png", png);
        let meta = fetch_link_meta(&http, "https://cdn.example.com/shots/one.png").unwrap();
        assert_eq!((meta.title.as_str(), meta.kind), ("one.png", LinkKind::Image));
    }

    #[test]
    fn a_youtube_address_asks_its_oembed_first_then_the_page() {
        let url = "https://www.youtube.com/watch?v=UurPE4u4bUE";
        let oembed = "https://www.youtube.com/oembed?url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DUurPE4u4bUE&format=json";
        let said = Reply { status: 200, location: None, content_type: Some("application/json".into()), body: Some(br#"{"title":"iOS 27 Beta 5 Released","type":"video"}"#.to_vec()) };
        let http = Fake::default().page(oembed, said);
        let meta = fetch_link_meta(&http, url).unwrap();
        assert_eq!((meta.title.as_str(), meta.kind), ("iOS 27 Beta 5 Released", LinkKind::Video));
        assert_eq!(*http.asked.borrow(), [(oembed.to_string(), ACCEPT_JSON.to_string())]);
        // No oEmbed: the page itself.
        let http = Fake::default().page(url, html("A video - YouTube"));
        assert_eq!(title(&http, url).as_deref(), Some("A video - YouTube"));
        assert_eq!(http.asked(), [oembed, url]);
    }

    #[test]
    fn a_name_that_resolves_inward_is_refused() {
        use ureq::Resolver;
        // (Literal addresses: nothing is looked up.)
        for netloc in ["127.0.0.1:80", "10.0.0.7:443", "192.168.1.1:80", "169.254.169.254:80", "[::1]:80", "[fd00::1]:443", "[fe80::1]:80", "[::ffff:10.0.0.1]:80", "0.0.0.0:80", "100.64.0.1:80"] {
            assert!(PublicOnly.resolve(netloc).is_err(), "{netloc}");
        }
        for netloc in ["93.184.216.34:443", "[2606:2800:220:1:248:1893:25c8:1946]:443"] {
            assert_eq!(PublicOnly.resolve(netloc).unwrap().len(), 1, "{netloc}");
        }
    }

    // ── what's kept, and the calls ───────────────────────────────────────

    #[test]
    fn an_address_is_asked_about_once_and_titles_are_said_by_address() {
        let mut cache = Cache::default();
        let (a, b) = ("https://example.com/a", "https://example.com/b");
        assert!(cache.begin_load(a));
        assert!(!cache.begin_load(a), "loading: not asked again");
        assert_eq!(cache.titles().to_json(), "{}");
        cache.store(a, Some(LinkMeta { url: a.into(), title: "A long title that goes on past the chip".into(), host: "example.com".into(), kind: LinkKind::Generic }));
        assert!(cache.begin_load(b));
        cache.store(b, None);
        assert!(!cache.begin_load(a) && !cache.begin_load(b), "answered or failed: not asked again");
        let titles: serde_json::Value = serde_json::from_str(&cache.titles().to_json()).unwrap();
        assert_eq!(titles, serde_json::json!({ a: "A\u{a0}long\u{a0}title\u{a0}that\u{a0}goes\u{a0}o…" }));
        // Forgotten with no verdict (no engine for a Slack thread): asked again.
        cache.forget(b);
        assert!(cache.begin_load(b));
    }

    #[test]
    fn nothing_is_fetched_while_the_setting_is_off() {
        assert!(!ENABLED.get(), "off until Settings says otherwise");
        // (It answers before anything is waited for: one poll.)
        let mut asked = std::pin::pin!(want("https://example.com/a".into()));
        let said = asked.as_mut().poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
        assert!(matches!(&said, std::task::Poll::Ready(Err(why)) if why == "off"), "{said:?}");
        assert!(CACHE.with_borrow(|cache| cache.entries.is_empty()), "nothing claimed, so nothing asked for later either");
    }

    #[test]
    fn a_preview_may_not_fetch_or_turn_fetching_on() {
        assert!(crate::plugins::preview::blocked("forge.link.want"));
        assert!(crate::plugins::preview::blocked("forge.link.enable"));
    }

    // ── a chip's picture ─────────────────────────────────────────────────

    fn look(label: &str) -> ChipLook {
        ChipLook { label: label.into(), size: 14., ink: "#f0f0f0".into(), wash: "#ffffff1a".into(), glyph: "#9a9aa2".into(), font: String::new() }
    }

    #[test]
    fn a_chip_is_its_words_as_outlines_in_a_line_s_box() {
        let short = draw_chip(&look("example.com")).expect("drawn");
        let long = draw_chip(&look("example.com/docs/a/longer/path")).expect("drawn");
        // Outlines: zgx draws no SVG text.
        assert!(short.code.contains("<path") && !short.code.contains("<text"), "{}", short.code);
        // Wider with more words; a line's height, some of it under the baseline.
        assert!(long.w > short.w + 5., "{} {}", long.w, short.w);
        assert!((short.h - 20. / 14.).abs() < 0.01 && (short.descent - 5. / 14.).abs() < 0.01, "{short:?}");
        // The globe and the room around the words: 5 + 12 + 4 before, 5 after.
        assert!(short.w * 14. > 26. + 40. && short.w * 14. < 26. + 120., "{}", short.w * 14.);
        // Nothing to say: no chip. What a label could break out with is text.
        assert_eq!(draw_chip(&look("  ")), None);
        assert!(draw_chip(&look("<svg onload=\"x\">&amp;")).is_some());
    }

    #[test]
    fn a_chip_s_colours_are_the_theme_s() {
        assert_eq!(paint("#ffffff1a", "#000000"), ("#ffffff".to_string(), 26. / 255.));
        assert_eq!(paint("#abc", "#000000"), ("#aabbcc".to_string(), 1.));
        assert_eq!(paint("#112233", "#000000"), ("#112233".to_string(), 1.));
        assert_eq!(paint("red\" onload=\"x", "#000000"), ("#000000".to_string(), 1.));
        let chip = draw_chip(&look("example.com")).unwrap();
        assert!(chip.code.contains("#f0f0f0") || chip.code.contains("#F0F0F0"), "{}", chip.code);
    }
}
