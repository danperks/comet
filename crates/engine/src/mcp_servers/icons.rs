//! MCP server / tool icons: pick the best mark a server advertised, fetch it
//! once, and cache the bytes on this device.
//!
//! Sources, in the order the spec offers them:
//! 1. `initialize` → `serverInfo.icons[]` (the server's brand mark),
//! 2. `tools/list` → `tool.icons[]` (per-tool marks),
//! 3. the server/website origins and the server's registrable domain as a
//!    favicon fallback. The domain homepage's declared `<link rel="icon">`
//!    wins over guessed filenames.
//!
//! `src` may be a `data:` URI (decoded inline), an absolute URL, or a URL
//! relative to the server. Only mimes gpui can decode are kept, so a viewer
//! never has to render a broken image. Bytes land in
//! `{data_dir}/mcp-icons/{sha256}.{ext}`; `mcp-servers.json` keeps the
//! reference, never the blob.

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures::StreamExt;
use sha2::{Digest, Sha256};
use url::Url;

use zeron_harness::mcp_client::McpIconSource;
use zeron_proto::mcp::{McpIcon, McpIconData, mcp_icon_extension, mcp_icon_mime_supported};

/// Anything larger is a page, not an icon.
pub const MAX_ICON_BYTES: usize = 256 * 1024;

/// How long a probe's icon verdict (found or not) stands before Zeron looks
/// again. Opening Settings → MCP must never mean re-handshaking every
/// configured server.
pub const ICON_REFRESH_AFTER_MS: i64 = 7 * 24 * 60 * 60 * 1000;

const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_FAVICON_PAGE_BYTES: usize = 512 * 1024;

/// Whether a server is due another look for icons.
pub fn icons_stale(checked_at_ms: Option<i64>, now_ms: i64) -> bool {
    match checked_at_ms {
        Some(at) => now_ms.saturating_sub(at) >= ICON_REFRESH_AFTER_MS,
        None => true,
    }
}

/// The best of the advertised icons: a renderable mime first, then the
/// largest declared square (vector marks win — they scale to every tile).
pub fn pick_icon(sources: &[McpIconSource]) -> Option<&McpIconSource> {
    sources
        .iter()
        .filter(|icon| match icon.mime_type.as_deref() {
            Some(mime) => mcp_icon_mime_supported(mime),
            // No declared mime: judge by the src (the fetch re-checks).
            None => guess_mime(&icon.src).is_some(),
        })
        .max_by_key(|icon| icon_score(icon))
}

fn icon_score(icon: &McpIconSource) -> (u8, u32) {
    let mime = icon
        .mime_type
        .clone()
        .or_else(|| guess_mime(&icon.src).map(str::to_string))
        .unwrap_or_default();
    let vector = u8::from(mime.starts_with("image/svg"));
    let largest = icon
        .sizes
        .iter()
        .filter_map(|size| {
            let (w, _) = size.split_once(['x', 'X'])?;
            w.trim().parse::<u32>().ok()
        })
        .max()
        .unwrap_or(0);
    // Oversized rasters are worse than a mid-size one for an 18px tile, but
    // still better than an unlabelled icon.
    let sized = if largest == 0 {
        1
    } else {
        u32::MAX - largest.abs_diff(64)
    };
    (vector, sized)
}

/// The mime a `src` implies (data URI header, else the path extension).
pub fn guess_mime(src: &str) -> Option<&'static str> {
    if let Some(rest) = src.strip_prefix("data:") {
        let header = rest.split(',').next()?;
        let mime = header.split(';').next()?.trim();
        return MIME_BY_EXT
            .iter()
            .find(|(_, known)| known.eq_ignore_ascii_case(mime))
            .map(|(_, known)| *known);
    }
    let path = src.split(['?', '#']).next()?;
    let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
    MIME_BY_EXT
        .iter()
        .find(|(known_ext, _)| *known_ext == ext)
        .map(|(_, mime)| *mime)
}

const MIME_BY_EXT: [(&str, &str); 6] = [
    ("svg", "image/svg+xml"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("webp", "image/webp"),
    ("gif", "image/gif"),
];

/// Resolve an icon `src` against the server's URL. Data URIs pass through;
/// relative paths only resolve for remote servers (a stdio server has no
/// origin to hang them off).
pub fn resolve_src(src: &str, server_url: Option<&str>) -> Option<String> {
    let src = src.trim();
    if src.is_empty() {
        return None;
    }
    if src.starts_with("data:") || src.starts_with("https://") {
        return Some(src.to_string());
    }
    // Plain http is only tolerated on loopback (same rule as MCP URLs).
    if src.starts_with("http://") {
        return is_loopback(src).then(|| src.to_string());
    }
    let base = server_url?;
    let origin = origin_of(base)?;
    if let Some(path) = src.strip_prefix('/') {
        return Some(format!("{origin}/{path}"));
    }
    let parent = base.rsplit_once('/').map(|(head, _)| head).unwrap_or(base);
    Some(format!("{parent}/{src}"))
}

fn is_loopback(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("://127.0.0.1") || lower.contains("://localhost") || lower.contains("://[::1]")
}

/// `scheme://host[:port]` of a URL.
pub fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    if host.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{host}"))
}

/// The HTTPS origin of a URL's registrable domain (`mcp.foo.co.uk` →
/// `https://foo.co.uk`). The public suffix list avoids ever asking `co.uk`.
pub fn base_domain_origin(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let url::Host::Domain(host) = parsed.host()? else {
        return None;
    };
    let host = host.trim_end_matches('.');
    let domain = psl::domain_str(host)?;
    Some(format!("https://{domain}"))
}

/// Filename-based fallbacks on the website and MCP origins.
pub fn favicon_candidates(server_url: Option<&str>, website_url: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    for origin in [website_url, server_url]
        .into_iter()
        .flatten()
        .filter_map(origin_of)
    {
        for name in ["favicon.svg", "apple-touch-icon.png", "favicon.png"] {
            let candidate = format!("{origin}/{name}");
            if !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    out
}

/// Guessed filenames on the registrable domain. These run only after parsing
/// that domain's homepage, so a site's declared mark beats a scaffold file.
pub fn base_domain_favicon_candidates(server_url: Option<&str>) -> Vec<String> {
    let Some(origin) = server_url.and_then(base_domain_origin) else {
        return Vec::new();
    };
    if server_url.and_then(origin_of).as_deref() == Some(origin.as_str()) {
        return Vec::new();
    }
    ["favicon.svg", "apple-touch-icon.png", "favicon.png"]
        .into_iter()
        .map(|name| format!("{origin}/{name}"))
        .collect()
}

/// Read the registrable domain's homepage and return the icons it explicitly
/// declares. This is deliberately direct rather than a third-party favicon
/// service: configured MCP hostnames should not leak to another provider.
pub async fn discover_base_domain_favicons(
    client: &reqwest::Client,
    server_url: Option<&str>,
) -> Vec<String> {
    let Some(home) = server_url.and_then(base_domain_origin) else {
        return Vec::new();
    };
    let Ok(response) = client
        .get(format!("{home}/"))
        .header(reqwest::header::ACCEPT, "text/html")
        .header(reqwest::header::USER_AGENT, "Zeron MCP icon discovery")
        .timeout(FETCH_TIMEOUT)
        .send()
        .await
    else {
        return Vec::new();
    };
    let is_html = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_none_or(|mime| {
            let mime = mime.split(';').next().unwrap_or(mime).trim();
            mime.eq_ignore_ascii_case("text/html")
                || mime.eq_ignore_ascii_case("application/xhtml+xml")
        });
    if !response.status().is_success()
        || !is_html
        || response
            .content_length()
            .is_some_and(|len| len as usize > MAX_FAVICON_PAGE_BYTES)
    {
        return Vec::new();
    }
    let page_url = response.url().clone();
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(next) = stream.next().await {
        let Ok(chunk) = next else {
            return Vec::new();
        };
        if body.len().saturating_add(chunk.len()) > MAX_FAVICON_PAGE_BYTES {
            return Vec::new();
        }
        body.extend_from_slice(&chunk);
    }
    let html = String::from_utf8_lossy(&body);
    favicon_links(&html, &page_url)
}

fn favicon_links(html: &str, page_url: &Url) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let mut cursor = 0;
    let mut preferred = Vec::new();
    let mut dark = Vec::new();
    while let Some(offset) = lower[cursor..].find("<link") {
        let start = cursor + offset;
        let after_name = start + "<link".len();
        if lower
            .as_bytes()
            .get(after_name)
            .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'>')
        {
            cursor = after_name;
            continue;
        }
        let Some(end) = html_tag_end(html, after_name) else {
            break;
        };
        let attrs = html_attributes(&html[after_name..end]);
        let rel = attrs
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("rel"))
            .map(|(_, value)| value.as_str())
            .unwrap_or_default();
        let is_icon = rel.split_ascii_whitespace().any(|part| {
            part.eq_ignore_ascii_case("icon") || part.eq_ignore_ascii_case("apple-touch-icon")
        });
        if is_icon
            && let Some(href) = attrs
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("href"))
                .map(|(_, value)| value.replace("&amp;", "&"))
            && let Ok(resolved) = page_url.join(href.trim())
            && resolved.scheme() == "https"
        {
            let target = attrs
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("media"))
                .is_some_and(|(_, value)| value.to_ascii_lowercase().contains("dark"))
                .then_some(&mut dark)
                .unwrap_or(&mut preferred);
            let src = resolved.to_string();
            if !target.contains(&src) {
                target.push(src);
            }
        }
        cursor = end + 1;
    }
    preferred.extend(dark);
    preferred
}

fn html_tag_end(html: &str, start: usize) -> Option<usize> {
    let mut quote = None;
    for (offset, byte) in html.as_bytes()[start..].iter().copied().enumerate() {
        match (quote, byte) {
            (Some(open), close) if open == close => quote = None,
            (None, b'\'' | b'"') => quote = Some(byte),
            (None, b'>') => return Some(start + offset),
            _ => {}
        }
    }
    None
}

fn html_attributes(tag: &str) -> Vec<(String, String)> {
    let bytes = tag.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'/' | b'>')
        {
            i += 1;
        }
        if name_start == i {
            i += 1;
            continue;
        }
        let name = String::from_utf8_lossy(&bytes[name_start..i]).into_owned();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            out.push((name, String::new()));
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let quote = bytes.get(i).copied().filter(|b| matches!(b, b'\'' | b'"'));
        if quote.is_some() {
            i += 1;
        }
        let value_start = i;
        while i < bytes.len()
            && match quote {
                Some(q) => bytes[i] != q,
                None => !bytes[i].is_ascii_whitespace() && bytes[i] != b'>',
            }
        {
            i += 1;
        }
        let value = String::from_utf8_lossy(&bytes[value_start..i]).into_owned();
        if quote.is_some() && i < bytes.len() {
            i += 1;
        }
        out.push((name, value));
    }
    out
}

/// Decode a `data:` URI into `(mime, bytes)`.
pub fn decode_data_uri(src: &str) -> Option<(String, Vec<u8>)> {
    let rest = src.strip_prefix("data:")?;
    let (header, payload) = rest.split_once(',')?;
    let mime = header.split(';').next().unwrap_or("").trim();
    if !mcp_icon_mime_supported(mime) {
        return None;
    }
    let bytes = if header.to_ascii_lowercase().contains("base64") {
        BASE64
            .decode(payload.trim().as_bytes())
            .or_else(|_| BASE64.decode(payload.replace(char::is_whitespace, "").as_bytes()))
            .ok()?
    } else {
        percent_decode(payload).into_bytes()
    };
    (!bytes.is_empty() && bytes.len() <= MAX_ICON_BYTES).then_some((mime.to_string(), bytes))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(byte) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Fetch one icon: data URIs decode locally, everything else is a GET with a
/// size cap and a mime allowlist. `None` whenever the answer isn't a mark
/// Zeron can draw — callers then fall back to the connection-kind glyph.
pub async fn fetch_icon(
    client: &reqwest::Client,
    src: &str,
    headers: &[(String, String)],
) -> Option<(String, Vec<u8>)> {
    if src.starts_with("data:") {
        return decode_data_uri(src);
    }
    let mut request = client.get(src).timeout(FETCH_TIMEOUT);
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let response = request.send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(';').next().unwrap_or(v).trim().to_ascii_lowercase())
        .filter(|mime| mcp_icon_mime_supported(mime))
        .or_else(|| guess_mime(src).map(str::to_string))?;
    if response
        .content_length()
        .is_some_and(|len| len as usize > MAX_ICON_BYTES)
    {
        return None;
    }
    let bytes = response.bytes().await.ok()?;
    if bytes.is_empty() || bytes.len() > MAX_ICON_BYTES {
        return None;
    }
    Some((mime, bytes.to_vec()))
}

/// The on-disk blob store (`{data_dir}/mcp-icons`).
#[derive(Debug, Clone)]
pub struct IconCache {
    dir: PathBuf,
}

impl IconCache {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("mcp-icons"),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Write bytes under their content hash and return the [`McpIcon`] the
    /// server record keeps. Identical bytes reuse the same file.
    pub fn store(&self, src: &str, mime: &str, bytes: &[u8]) -> Option<McpIcon> {
        if bytes.is_empty() || bytes.len() > MAX_ICON_BYTES || !mcp_icon_mime_supported(mime) {
            return None;
        }
        let digest = Sha256::digest(bytes);
        let file = format!("{:x}.{}", ByteHex(&digest[..8]), mcp_icon_extension(mime));
        let path = self.dir.join(&file);
        if !path.exists() {
            std::fs::create_dir_all(&self.dir).ok()?;
            std::fs::write(&path, bytes).ok()?;
        }
        Some(McpIcon {
            src: src.to_string(),
            mime: mime.to_string(),
            file,
        })
    }

    /// Icon bytes as a viewer-ready payload (the viewer may be another
    /// device, so bytes ride the RPC rather than a path).
    pub fn data(&self, icon: &McpIcon) -> Option<McpIconData> {
        // Defend the join: `file` comes from our own hash, but the file is
        // read back out of a user-writable JSON.
        if icon.file.contains('/') || icon.file.contains("..") {
            return None;
        }
        let bytes = std::fs::read(self.dir.join(&icon.file)).ok()?;
        (!bytes.is_empty() && bytes.len() <= MAX_ICON_BYTES).then(|| McpIconData {
            mime: icon.mime.clone(),
            base64: BASE64.encode(bytes),
        })
    }

    /// Drop blobs no live server references (delete/replace leaves orphans).
    pub fn prune(&self, keep: &[String]) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !keep.iter().any(|k| *k == name) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Lowercase hex of a byte slice (`{:x}` for a digest prefix).
struct ByteHex<'a>(&'a [u8]);

impl std::fmt::LowerHex for ByteHex<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(src: &str, mime: Option<&str>, sizes: &[&str]) -> McpIconSource {
        McpIconSource {
            src: src.into(),
            mime_type: mime.map(str::to_string),
            sizes: sizes.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn vector_marks_win_then_the_closest_to_a_tile() {
        let icons = [
            source("a.png", Some("image/png"), &["16x16"]),
            source("b.png", Some("image/png"), &["64x64"]),
            source("c.svg", Some("image/svg+xml"), &[]),
        ];
        assert_eq!(pick_icon(&icons).unwrap().src, "c.svg");

        let rasters = [
            source("a.png", Some("image/png"), &["16x16"]),
            source("b.png", Some("image/png"), &["48x48"]),
        ];
        assert_eq!(pick_icon(&rasters).unwrap().src, "b.png");
    }

    #[test]
    fn undecodable_mimes_are_never_picked() {
        let icons = [
            source("mark.ico", Some("image/x-icon"), &[]),
            source("mark.bmp", None, &[]),
        ];
        assert!(pick_icon(&icons).is_none());
    }

    #[test]
    fn relative_srcs_resolve_against_the_server_origin() {
        assert_eq!(
            resolve_src("/mark.png", Some("https://mcp.example.com/mcp")).as_deref(),
            Some("https://mcp.example.com/mark.png")
        );
        assert_eq!(
            resolve_src("mark.png", Some("https://mcp.example.com/v1/mcp")).as_deref(),
            Some("https://mcp.example.com/v1/mark.png")
        );
        // A stdio server has no origin for a relative path.
        assert_eq!(resolve_src("/mark.png", None), None);
        // Plain http only on loopback.
        assert_eq!(resolve_src("http://evil.example/x.png", None), None);
        assert!(resolve_src("http://127.0.0.1:9/x.png", None).is_some());
        assert_eq!(
            resolve_src("data:image/png;base64,AAA", None).as_deref(),
            Some("data:image/png;base64,AAA")
        );
    }

    #[test]
    fn data_uris_decode_and_reject_foreign_mimes() {
        let (mime, bytes) = decode_data_uri("data:image/png;base64,aGVsbG8=").unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, b"hello");
        assert!(decode_data_uri("data:text/html;base64,aGVsbG8=").is_none());
        let (svg_mime, svg) = decode_data_uri("data:image/svg+xml,%3Csvg%2F%3E").unwrap();
        assert_eq!(svg_mime, "image/svg+xml");
        assert_eq!(svg, b"<svg/>");
    }

    #[test]
    fn cache_round_trips_bytes_and_prunes_orphans() {
        let dir = tempfile::tempdir().unwrap();
        let cache = IconCache::new(dir.path());
        let icon = cache
            .store("https://x/mark.png", "image/png", b"pixels")
            .expect("stored");
        assert!(icon.file.ends_with(".png"));
        let data = cache.data(&icon).expect("readable");
        assert_eq!(data.mime, "image/png");
        assert_eq!(BASE64.decode(data.base64).unwrap(), b"pixels");

        let other = cache
            .store("https://x/two.png", "image/png", b"other")
            .unwrap();
        cache.prune(&[icon.file.clone()]);
        assert!(cache.data(&icon).is_some());
        assert!(cache.data(&other).is_none());
    }

    #[test]
    fn refresh_backs_off_for_a_week() {
        let now = 1_000_000_000;
        assert!(icons_stale(None, now));
        assert!(!icons_stale(Some(now - 1000), now));
        assert!(icons_stale(Some(now - ICON_REFRESH_AFTER_MS), now));
    }

    #[test]
    fn favicons_are_only_a_remote_fallback() {
        let candidates = favicon_candidates(Some("https://mcp.example.com/mcp"), None);
        assert_eq!(candidates[0], "https://mcp.example.com/favicon.svg");
        assert!(!candidates.contains(&"https://example.com/favicon.svg".to_string()));
        assert_eq!(
            base_domain_favicon_candidates(Some("https://mcp.example.com/mcp"))[0],
            "https://example.com/favicon.svg"
        );
        assert!(
            base_domain_favicon_candidates(Some("https://example.com/mcp")).is_empty(),
            "the MCP-origin guesses already covered the base domain"
        );
        assert!(favicon_candidates(None, None).is_empty());
        assert!(base_domain_favicon_candidates(None).is_empty());
    }

    #[test]
    fn base_domain_uses_the_public_suffix_list() {
        assert_eq!(
            base_domain_origin("https://mcp.eu.example.co.uk/v1"),
            Some("https://example.co.uk".to_string())
        );
        assert_eq!(
            base_domain_origin("https://mcp.plain.com/mcp"),
            Some("https://plain.com".to_string())
        );
        assert_eq!(base_domain_origin("http://127.0.0.1:3000/mcp"), None);
        assert_eq!(base_domain_origin("http://localhost:3000/mcp"), None);
    }

    #[test]
    fn declared_favicons_resolve_and_prefer_non_dark_variants() {
        let page = Url::parse("https://plain.com/product").unwrap();
        let html = r#"
            <LINK media="(prefers-color-scheme: dark)" HREF="/dark.png" REL="icon">
            <link rel='shortcut icon' href='assets/mark.svg'>
            <link href=https://cdn.example/apple.png rel=apple-touch-icon>
            <link rel="stylesheet" href="/not-an-icon.css">
        "#;
        assert_eq!(
            favicon_links(html, &page),
            vec![
                "https://plain.com/assets/mark.svg",
                "https://cdn.example/apple.png",
                "https://plain.com/dark.png",
            ]
        );
    }
}
