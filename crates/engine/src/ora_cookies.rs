//! Host-side `"proxy-cookies:<host>"` stream service and pure-Rust Apple
//! `.binarycookies` parser for syncing matching Ora browser cookies to the
//! iOS proxied browser.
//!
//! Paired viewer devices open multiplexed streams named `"proxy-cookies:<host>"`
//! over [`zeron_preview::PreviewService`]. On macOS, the host resolves Ora's
//! shared `WKWebsiteDataStore` (`com.danperks.ora` with fallback to
//! `com.orabrowser.app`), parses `Cookies.binarycookies` without Keychain
//! access, filters by RFC 6265 domain match and non-expired status, and writes
//! a JSON array of [`BrowserCookie`] before closing the stream cleanly.

use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use zeron_preview::mux::{BoxIo, Connector};

/// Stream service id prefix registered on [`zeron_preview::PreviewService`].
pub const SERVICE_PREFIX: &str = "proxy-cookies:";

/// Maximum service id length accepted by [`zeron_preview::mux::Mux`].
const MAX_SERVICE_ID_BYTES: usize = 128;

/// Apple `.binarycookies` file magic.
const BINARYCOOKIES_MAGIC: &[u8; 4] = b"cook";

/// Big-endian page header marker.
const PAGE_HEADER: u32 = 0x0000_0100;

/// Minimum fixed header length of one cookie record (up through `creation`).
const COOKIE_RECORD_HEADER_LEN: usize = 56;

/// Cookie flag bits in Apple `.binarycookies`.
const FLAG_SECURE: u32 = 0x1;
const FLAG_HTTP_ONLY: u32 = 0x4;

/// Seconds between Unix epoch (1970-01-01) and Apple CoreData / CFAbsoluteTime
/// epoch (2001-01-01).
const APPLE_EPOCH_OFFSET: f64 = 978_307_200.0;

/// Ora macOS bundle IDs checked in priority order.
#[cfg(any(target_os = "macos", test))]
const ORA_BUNDLES: [&str; 2] = ["com.danperks.ora", "com.orabrowser.app"];

/// `UserDefaults` key storing Ora's shared `WKWebsiteDataStore` UUID.
#[cfg(target_os = "macos")]
const SHARED_STORE_PREF_KEY: &str = "settings.sharedWebsiteDataStore";

/// Wire representation of one browser cookie served over `"proxy-cookies:<host>"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub expires_unix: Option<f64>,
    pub secure: bool,
    pub http_only: bool,
}

/// Parse `"proxy-cookies:<host>"` into a validated request hostname.
///
/// Rejects empty hosts, wildcards (`*`), whitespace, control characters, `/`,
/// `:`, bare dots, and service ids exceeding the mux 128-byte limit.
pub fn parse_host(service: &str) -> anyhow::Result<String> {
    anyhow::ensure!(
        service.len() <= MAX_SERVICE_ID_BYTES,
        "proxy-cookies service id exceeds maximum length"
    );
    let host = service
        .strip_prefix(SERVICE_PREFIX)
        .ok_or_else(|| anyhow::anyhow!("invalid proxy-cookies service id"))?;
    anyhow::ensure!(
        !host.is_empty()
            && !host.trim_end_matches('.').is_empty()
            && !host
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '*' | '/' | ':')),
        "invalid host in proxy-cookies request"
    );
    Ok(host.to_owned())
}

/// RFC 6265 domain matching for Apple `.binarycookies` entries.
///
/// Both sides are normalized to ASCII lowercase with any trailing `.` stripped.
/// - Domain cookies (stored with a leading `.`, e.g. `.github.com`) match the
///   bare domain (`github.com`) and any subdomain (`api.github.com`), without
///   matching partial label suffixes (`notgithub.com`).
/// - Host-only cookies (no leading `.`, e.g. `github.com`) match only exact
///   equality.
pub fn cookie_matches_host(cookie_domain: &str, request_host: &str) -> bool {
    let cookie = cookie_domain.trim().trim_end_matches('.').to_ascii_lowercase();
    let host = request_host.trim().trim_end_matches('.').to_ascii_lowercase();
    if cookie.is_empty() || host.is_empty() {
        return false;
    }

    if let Some(suffix) = cookie.strip_prefix('.') {
        if suffix.is_empty() || suffix.starts_with('.') {
            return false;
        }
        host == suffix || host.ends_with(&cookie)
    } else {
        host == cookie
    }
}

/// Parse an Apple `.binarycookies` buffer, skipping cookies expired as of now.
pub fn parse_binarycookies(data: &[u8]) -> anyhow::Result<Vec<BrowserCookie>> {
    parse_binarycookies_at(data, now_unix_secs())
}

/// Parse an Apple `.binarycookies` buffer against an explicit Unix timestamp
/// (`now_unix` seconds).
///
/// Every slice and offset is bounds-checked so truncated or malformed inputs
/// never panic. Cookies with `expires_unix < now_unix` are skipped; session
/// cookies (`expiration == 0.0` or non-finite) keep `expires_unix: None`.
pub fn parse_binarycookies_at(data: &[u8], now_unix: f64) -> anyhow::Result<Vec<BrowserCookie>> {
    anyhow::ensure!(
        data.len() >= 8 && &data[0..4] == BINARYCOOKIES_MAGIC,
        "invalid binarycookies header"
    );

    let num_pages = read_be_u32(data, 4)? as usize;
    let page_table_len = num_pages
        .checked_mul(4)
        .ok_or_else(|| anyhow::anyhow!("binarycookies page count overflow"))?;
    let mut cursor = 8usize
        .checked_add(page_table_len)
        .ok_or_else(|| anyhow::anyhow!("binarycookies header overflow"))?;
    anyhow::ensure!(
        cursor <= data.len(),
        "truncated binarycookies page size table"
    );

    let mut page_sizes = Vec::with_capacity(num_pages.min(1024));
    for i in 0..num_pages {
        page_sizes.push(read_be_u32(data, 8 + i * 4)? as usize);
    }

    let mut cookies = Vec::new();
    for page_size in page_sizes {
        let page_end = cursor
            .checked_add(page_size)
            .ok_or_else(|| anyhow::anyhow!("binarycookies page size overflow"))?;
        anyhow::ensure!(page_end <= data.len(), "truncated binarycookies page");
        let page = &data[cursor..page_end];
        cursor = page_end;

        parse_page(page, now_unix, &mut cookies)?;
    }

    Ok(cookies)
}

fn parse_page(page: &[u8], now_unix: f64, out: &mut Vec<BrowserCookie>) -> anyhow::Result<()> {
    anyhow::ensure!(page.len() >= 12, "truncated binarycookies page header");
    let header = read_be_u32(page, 0)?;
    anyhow::ensure!(header == PAGE_HEADER, "invalid binarycookies page marker");

    let num_cookies = read_le_u32(page, 4)? as usize;
    let offsets_bytes = num_cookies
        .checked_mul(4)
        .ok_or_else(|| anyhow::anyhow!("binarycookies cookie count overflow"))?;
    let offsets_end = 8usize
        .checked_add(offsets_bytes)
        .ok_or_else(|| anyhow::anyhow!("binarycookies offsets overflow"))?;
    let footer_end = offsets_end
        .checked_add(4)
        .ok_or_else(|| anyhow::anyhow!("binarycookies page footer overflow"))?;
    anyhow::ensure!(
        footer_end <= page.len(),
        "truncated binarycookies cookie offset table"
    );

    for i in 0..num_cookies {
        let cookie_off = read_le_u32(page, 8 + i * 4)? as usize;
        if let Some(cookie) = parse_cookie_record(page, cookie_off, now_unix) {
            out.push(cookie);
        }
    }

    Ok(())
}

fn parse_cookie_record(page: &[u8], offset: usize, now_unix: f64) -> Option<BrowserCookie> {
    let header_end = offset.checked_add(COOKIE_RECORD_HEADER_LEN)?;
    if header_end > page.len() {
        return None;
    }

    let size = read_le_u32(page, offset).ok()? as usize;
    if size < COOKIE_RECORD_HEADER_LEN {
        return None;
    }
    let record_end = offset.checked_add(size)?;
    let record = page.get(offset..record_end)?;

    let flags = read_le_u32(record, 8).ok()?;
    let url_offset = read_le_u32(record, 16).ok()? as usize;
    let name_offset = read_le_u32(record, 20).ok()? as usize;
    let path_offset = read_le_u32(record, 24).ok()? as usize;
    let value_offset = read_le_u32(record, 28).ok()? as usize;

    let exp_raw = read_le_f64(record, 40).ok()?;
    let expires_unix = if exp_raw == 0.0 || !exp_raw.is_finite() {
        None
    } else {
        let unix = exp_raw + APPLE_EPOCH_OFFSET;
        if unix < now_unix {
            return None;
        }
        Some(unix)
    };

    let domain = read_cstr(record, url_offset)?;
    let name = read_cstr(record, name_offset)?;
    let path = read_cstr(record, path_offset)?;
    let value = read_cstr(record, value_offset)?;
    if domain.is_empty() || name.is_empty() {
        return None;
    }

    Some(BrowserCookie {
        name,
        value,
        domain,
        path,
        expires_unix,
        secure: (flags & FLAG_SECURE) != 0,
        http_only: (flags & FLAG_HTTP_ONLY) != 0,
    })
}

fn read_be_u32(buf: &[u8], offset: usize) -> anyhow::Result<u32> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or_else(|| anyhow::anyhow!("unexpected EOF reading u32"))?;
    Ok(u32::from_be_bytes(slice.try_into().unwrap()))
}

fn read_le_u32(buf: &[u8], offset: usize) -> anyhow::Result<u32> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or_else(|| anyhow::anyhow!("unexpected EOF reading u32"))?;
    Ok(u32::from_le_bytes(slice.try_into().unwrap()))
}

fn read_le_f64(buf: &[u8], offset: usize) -> anyhow::Result<f64> {
    let slice = buf
        .get(offset..offset + 8)
        .ok_or_else(|| anyhow::anyhow!("unexpected EOF reading f64"))?;
    Ok(f64::from_le_bytes(slice.try_into().unwrap()))
}

fn read_cstr(record: &[u8], offset: usize) -> Option<String> {
    let tail = record.get(offset..)?;
    let nul = tail.iter().position(|&b| b == 0)?;
    std::str::from_utf8(&tail[..nul]).ok().map(str::to_owned)
}

fn now_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Normalize a candidate `WKWebsiteDataStore` UUID string to canonical lowercase
/// hyphenated form, rejecting anything that is not a valid UUID (no path
/// traversal possible).
#[cfg(any(target_os = "macos", test))]
fn sanitize_store_uuid(raw: &str) -> Option<String> {
    uuid::Uuid::parse_str(raw.trim())
        .ok()
        .map(|id| id.hyphenated().to_string())
}

/// Discover Ora's `Cookies.binarycookies` file under `home`, checking
/// `com.danperks.ora` then `com.orabrowser.app`.
#[cfg(any(target_os = "macos", test))]
fn find_ora_cookie_file_in(
    home: &Path,
    read_shared_store_uuid: impl Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    let webkit_root = home.join("Library").join("WebKit");
    for bundle in ORA_BUNDLES {
        let stores_dir = webkit_root.join(bundle).join("WebsiteDataStore");
        if !stores_dir.is_dir() {
            continue;
        }

        // 1. Prefer the active sharedWebsiteDataStore UUID from preferences.
        if let Some(raw_uuid) = read_shared_store_uuid(bundle)
            && let Some(uuid) = sanitize_store_uuid(&raw_uuid)
        {
            let preferred = stores_dir
                .join(uuid)
                .join("Cookies")
                .join("Cookies.binarycookies");
            if preferred.is_file() {
                return Some(preferred);
            }
        }

        // 2. Fallback: most recently modified Cookies.binarycookies under WebsiteDataStore/*/.
        let Ok(entries) = std::fs::read_dir(&stores_dir) else {
            continue;
        };
        let mut newest: Option<(SystemTime, PathBuf)> = None;
        for entry in entries.flatten() {
            let candidate = entry
                .path()
                .join("Cookies")
                .join("Cookies.binarycookies");
            let Ok(meta) = std::fs::metadata(&candidate) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            if newest.as_ref().is_none_or(|(best, _)| modified > *best) {
                newest = Some((modified, candidate));
            }
        }
        if let Some((_, path)) = newest {
            return Some(path);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn read_shared_store_uuid_defaults(bundle: &str) -> Option<String> {
    let output = std::process::Command::new("/usr/bin/defaults")
        .args(["read", bundle, SHARED_STORE_PREF_KEY])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// Read matching, non-expired cookies for `host` from Ora's macOS WebKit
/// cookie store. Returns an empty list on non-macOS platforms or when Ora is
/// not installed.
pub fn load_ora_cookies_for_host(host: &str) -> anyhow::Result<Vec<BrowserCookie>> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = host;
        Ok(Vec::new())
    }

    #[cfg(target_os = "macos")]
    {
        let home = crate::repos::home_dir();
        let Some(cookie_file) = find_ora_cookie_file_in(&home, read_shared_store_uuid_defaults)
        else {
            return Ok(Vec::new());
        };
        let bytes = match std::fs::read(&cookie_file) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let cookies = parse_binarycookies(&bytes)?
            .into_iter()
            .filter(|c| cookie_matches_host(&c.domain, host))
            .collect::<Vec<_>>();
        tracing::debug!(host, count = cookies.len(), "loaded Ora cookies for host");
        Ok(cookies)
    }
}

/// Read-only in-memory byte stream that yields `data` once and reaches clean EOF.
struct BytesStream {
    data: Vec<u8>,
    pos: usize,
}

impl BytesStream {
    fn new(data: Vec<u8>) -> Self {
        Self { data, pos: 0 }
    }
}

impl AsyncRead for BytesStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.pos < self.data.len() {
            let n = (self.data.len() - self.pos).min(buf.remaining());
            buf.put_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for BytesStream {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

type CookieLoader = Arc<dyn Fn(&str) -> anyhow::Result<Vec<BrowserCookie>> + Send + Sync>;

/// Host-side `"proxy-cookies:<host>"` stream service.
pub struct Service {
    loader: CookieLoader,
}

impl Default for Service {
    fn default() -> Self {
        Self::new()
    }
}

impl Service {
    pub fn new() -> Self {
        Self {
            loader: Arc::new(load_ora_cookies_for_host),
        }
    }

    /// Construct a service backed by a custom cookie loader (for tests).
    pub fn with_loader<F>(loader: F) -> Self
    where
        F: Fn(&str) -> anyhow::Result<Vec<BrowserCookie>> + Send + Sync + 'static,
    {
        Self {
            loader: Arc::new(loader),
        }
    }
}

#[async_trait::async_trait]
impl Connector for Service {
    async fn connect(&self, service: &str) -> anyhow::Result<BoxIo> {
        self.connect_from(None, service).await
    }

    async fn connect_from(&self, peer: Option<&str>, service: &str) -> anyhow::Result<BoxIo> {
        let _peer = peer
            .filter(|p| !p.is_empty())
            .ok_or_else(|| anyhow::anyhow!("proxy-cookies streams require an authenticated peer"))?;
        let host = parse_host(service)?;

        let loader = self.loader.clone();
        let cookies = tokio::task::spawn_blocking(move || loader(&host))
            .await
            .map_err(|err| anyhow::anyhow!("cookie reader task failed: {err}"))??;
        let payload = serde_json::to_vec(&cookies)?;
        Ok(Box::new(BytesStream::new(payload)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_util::sync::CancellationToken;
    use zeron_preview::mux::{Mux, PeerScoped, SocketTransport};

    struct SyntheticCookie<'a> {
        domain: &'a str,
        name: &'a str,
        path: &'a str,
        value: &'a str,
        flags: u32,
        /// Raw CoreData / CFAbsoluteTime expiration (seconds since 2001-01-01).
        exp_apple: f64,
        creation_apple: f64,
    }

    fn encode_cookie_record(c: &SyntheticCookie<'_>) -> Vec<u8> {
        let url_off = COOKIE_RECORD_HEADER_LEN as u32;
        let name_off = url_off + c.domain.len() as u32 + 1;
        let path_off = name_off + c.name.len() as u32 + 1;
        let value_off = path_off + c.path.len() as u32 + 1;
        let total_size = value_off + c.value.len() as u32 + 1;

        let mut buf = Vec::with_capacity(total_size as usize);
        buf.extend_from_slice(&total_size.to_le_bytes()); // size
        buf.extend_from_slice(&0u32.to_le_bytes()); // unknown1
        buf.extend_from_slice(&c.flags.to_le_bytes()); // flags
        buf.extend_from_slice(&0u32.to_le_bytes()); // unknown2
        buf.extend_from_slice(&url_off.to_le_bytes());
        buf.extend_from_slice(&name_off.to_le_bytes());
        buf.extend_from_slice(&path_off.to_le_bytes());
        buf.extend_from_slice(&value_off.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes()); // comment / end marker
        buf.extend_from_slice(&c.exp_apple.to_le_bytes());
        buf.extend_from_slice(&c.creation_apple.to_le_bytes());
        buf.extend_from_slice(c.domain.as_bytes());
        buf.push(0);
        buf.extend_from_slice(c.name.as_bytes());
        buf.push(0);
        buf.extend_from_slice(c.path.as_bytes());
        buf.push(0);
        buf.extend_from_slice(c.value.as_bytes());
        buf.push(0);
        assert_eq!(buf.len(), total_size as usize);
        buf
    }

    fn encode_page(cookies: &[SyntheticCookie<'_>]) -> Vec<u8> {
        let records: Vec<Vec<u8>> = cookies.iter().map(encode_cookie_record).collect();
        let header_and_table_len = 4 + 4 + records.len() * 4 + 4;
        let mut offsets = Vec::with_capacity(records.len());
        let mut cur = header_and_table_len as u32;
        for rec in &records {
            offsets.push(cur);
            cur += rec.len() as u32;
        }

        let mut page = Vec::with_capacity(cur as usize);
        page.extend_from_slice(&PAGE_HEADER.to_be_bytes());
        page.extend_from_slice(&(records.len() as u32).to_le_bytes());
        for off in offsets {
            page.extend_from_slice(&off.to_le_bytes());
        }
        page.extend_from_slice(&0u32.to_le_bytes()); // footer
        for rec in records {
            page.extend_from_slice(&rec);
        }
        page
    }

    fn encode_binarycookies(pages: &[&[SyntheticCookie<'_>]]) -> Vec<u8> {
        let encoded_pages: Vec<Vec<u8>> = pages.iter().map(|p| encode_page(p)).collect();
        let mut out = Vec::new();
        out.extend_from_slice(BINARYCOOKIES_MAGIC);
        out.extend_from_slice(&(encoded_pages.len() as u32).to_be_bytes());
        for page in &encoded_pages {
            out.extend_from_slice(&(page.len() as u32).to_be_bytes());
        }
        for page in encoded_pages {
            out.extend_from_slice(&page);
        }
        // Standard trailing checksum/footer bytes (ignored by parser, as in Safari/WebKit).
        out.extend_from_slice(&0u64.to_be_bytes());
        out
    }

    #[test]
    fn parses_multipage_binarycookies_flags_and_expiry() {
        let now_unix = 1_800_000_000.0;
        let future_unix = 1_900_000_000.0;
        let past_unix = 1_700_000_000.0;

        let page1 = [
            SyntheticCookie {
                domain: ".github.com",
                name: "user_session",
                path: "/",
                value: "tok_abc123",
                // Include extra high bits (e.g. SameSite) alongside Secure + HttpOnly.
                flags: 0x4230 | FLAG_SECURE | FLAG_HTTP_ONLY,
                exp_apple: future_unix - APPLE_EPOCH_OFFSET,
                creation_apple: 700_000_000.0,
            },
            SyntheticCookie {
                domain: "expired.example.com",
                name: "old",
                path: "/",
                value: "stale",
                flags: FLAG_SECURE,
                exp_apple: past_unix - APPLE_EPOCH_OFFSET,
                creation_apple: 600_000_000.0,
            },
        ];
        let page2 = [
            SyntheticCookie {
                domain: "localhost",
                name: "dev_sid",
                path: "/app",
                value: "local-dev",
                flags: 0,
                exp_apple: 0.0, // session cookie
                creation_apple: 750_000_000.0,
            },
            SyntheticCookie {
                domain: "nan.example.com",
                name: "nan_session",
                path: "/",
                value: "ephemeral",
                flags: FLAG_HTTP_ONLY,
                exp_apple: f64::NAN, // session cookie
                creation_apple: 750_000_000.0,
            },
        ];

        let raw = encode_binarycookies(&[&page1, &page2]);
        let parsed = parse_binarycookies_at(&raw, now_unix).unwrap();
        assert_eq!(
            parsed,
            vec![
                BrowserCookie {
                    name: "user_session".into(),
                    value: "tok_abc123".into(),
                    domain: ".github.com".into(),
                    path: "/".into(),
                    expires_unix: Some(future_unix),
                    secure: true,
                    http_only: true,
                },
                BrowserCookie {
                    name: "dev_sid".into(),
                    value: "local-dev".into(),
                    domain: "localhost".into(),
                    path: "/app".into(),
                    expires_unix: None,
                    secure: false,
                    http_only: false,
                },
                BrowserCookie {
                    name: "nan_session".into(),
                    value: "ephemeral".into(),
                    domain: "nan.example.com".into(),
                    path: "/".into(),
                    expires_unix: None,
                    secure: false,
                    http_only: true,
                },
            ]
        );
    }

    #[test]
    fn handles_malformed_and_truncated_buffers_without_panicking() {
        // Bad magic and short buffers.
        for bad in [
            &b""[..],
            &b"coo"[..],
            &b"nope\x00\x00\x00\x00"[..],
            &b"cook\x00\x00\x00\x01"[..], // missing page size
            &b"cook\xff\xff\xff\xff"[..], // huge page count
            &b"cook\x00\x00\x00\x01\x00\x00\x01\x00short"[..], // truncated page
            &b"cook\x00\x00\x00\x01\x00\x00\x00\x0c\xde\xad\xbe\xef\x00\x00\x00\x00\x00\x00\x00\x00"[..], // bad page marker
        ] {
            assert!(parse_binarycookies_at(bad, 0.0).is_err());
        }

        // Valid envelope with an out-of-bounds cookie offset skips cleanly.
        let mut page = Vec::new();
        page.extend_from_slice(&PAGE_HEADER.to_be_bytes());
        page.extend_from_slice(&1u32.to_le_bytes()); // 1 cookie
        page.extend_from_slice(&9999u32.to_le_bytes()); // out of bounds offset
        page.extend_from_slice(&0u32.to_le_bytes());
        let mut buf = Vec::new();
        buf.extend_from_slice(BINARYCOOKIES_MAGIC);
        buf.extend_from_slice(&1u32.to_be_bytes());
        buf.extend_from_slice(&(page.len() as u32).to_be_bytes());
        buf.extend_from_slice(&page);
        assert_eq!(parse_binarycookies_at(&buf, 0.0).unwrap(), Vec::new());

        // Truncated slice at every prefix of a valid buffer must never panic.
        let valid = encode_binarycookies(&[&[SyntheticCookie {
            domain: ".example.com",
            name: "a",
            path: "/",
            value: "b",
            flags: FLAG_SECURE,
            exp_apple: 0.0,
            creation_apple: 0.0,
        }]]);
        for cut in 0..valid.len() {
            let _ = parse_binarycookies_at(&valid[..cut], 0.0);
        }
    }

    #[test]
    fn rfc6265_domain_matching() {
        // Leading-dot domain cookies match exact apex + subdomains, not suffix lookalikes.
        assert!(cookie_matches_host(".github.com", "github.com"));
        assert!(cookie_matches_host(".github.com", "GITHUB.COM."));
        assert!(cookie_matches_host(".github.com", "api.github.com"));
        assert!(cookie_matches_host(".github.com", "a.b.github.com"));
        assert!(!cookie_matches_host(".github.com", "notgithub.com"));
        assert!(!cookie_matches_host(".github.com", "github.com.evil.com"));
        assert!(!cookie_matches_host(".github.com", "com"));

        // Host-only cookies (no leading dot) match only exact host.
        assert!(cookie_matches_host("github.com", "github.com"));
        assert!(cookie_matches_host("GitHub.com.", "github.com"));
        assert!(!cookie_matches_host("github.com", "api.github.com"));
        assert!(!cookie_matches_host("github.com", "notgithub.com"));

        // Localhost and IPv4 literals.
        assert!(cookie_matches_host("localhost", "localhost"));
        assert!(cookie_matches_host("127.0.0.1", "127.0.0.1"));
        assert!(!cookie_matches_host("127.0.0.1", "127.0.0.2"));

        // Malformed / empty values never match.
        assert!(!cookie_matches_host("", "github.com"));
        assert!(!cookie_matches_host(".", "github.com"));
        assert!(!cookie_matches_host("..github.com", "github.com"));
        assert!(!cookie_matches_host(".github.com", ""));
        assert!(!cookie_matches_host(".github.com", "."));
    }

    #[test]
    fn parses_and_validates_host_service_ids() {
        assert_eq!(parse_host("proxy-cookies:github.com").unwrap(), "github.com");
        assert_eq!(parse_host("proxy-cookies:localhost").unwrap(), "localhost");
        assert_eq!(parse_host("proxy-cookies:127.0.0.1").unwrap(), "127.0.0.1");

        for bad in [
            "",
            "proxy:github.com:443",
            "proxy-cookies:",
            "proxy-cookies:*",
            "proxy-cookies:*.github.com",
            "proxy-cookies:.",
            "proxy-cookies:github.com:443",
            "proxy-cookies:github.com/path",
            "proxy-cookies:git hub.com",
            "proxy-cookies:github.com\n",
            "proxy-cookies:github.com\0",
        ] {
            assert!(parse_host(bad).is_err(), "expected error for {bad:?}");
        }

        let too_long = format!("proxy-cookies:{}", "a".repeat(120));
        assert!(parse_host(&too_long).is_err());
    }

    #[test]
    fn discovers_ora_cookie_store_with_uuid_and_fallbacks() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();

        let uuid_pref = "2AE63FEE-A748-4796-8321-0225DFDC6380";
        let uuid_lower = "2ae63fee-a748-4796-8321-0225dfdc6380";
        let uuid_other = "11111111-1111-1111-1111-111111111111";

        let pref_cookies = home
            .join("Library/WebKit/com.danperks.ora/WebsiteDataStore")
            .join(uuid_lower)
            .join("Cookies/Cookies.binarycookies");
        let other_cookies = home
            .join("Library/WebKit/com.danperks.ora/WebsiteDataStore")
            .join(uuid_other)
            .join("Cookies/Cookies.binarycookies");
        std::fs::create_dir_all(pref_cookies.parent().unwrap()).unwrap();
        std::fs::create_dir_all(other_cookies.parent().unwrap()).unwrap();
        std::fs::write(&pref_cookies, b"cook").unwrap();
        std::fs::write(&other_cookies, b"cook").unwrap();

        // 1. Active sharedWebsiteDataStore UUID wins (uppercased UUID is lowercased).
        let found = find_ora_cookie_file_in(home, |b| {
            (b == "com.danperks.ora").then(|| format!("{uuid_pref}\n"))
        });
        assert_eq!(found, Some(pref_cookies.clone()));

        // 2. Missing/invalid UUID falls back to mtime scan under the same bundle.
        std::fs::remove_file(&pref_cookies).unwrap();
        let found = find_ora_cookie_file_in(home, |_| Some("../escape".into()));
        assert_eq!(found, Some(other_cookies.clone()));

        // 3. Secondary bundle com.orabrowser.app is used when com.danperks.ora has no file.
        std::fs::remove_file(&other_cookies).unwrap();
        let fallback_cookies = home
            .join("Library/WebKit/com.orabrowser.app/WebsiteDataStore")
            .join(uuid_other)
            .join("Cookies/Cookies.binarycookies");
        std::fs::create_dir_all(fallback_cookies.parent().unwrap()).unwrap();
        std::fs::write(&fallback_cookies, b"cook").unwrap();

        let found = find_ora_cookie_file_in(home, |_| None);
        assert_eq!(found, Some(fallback_cookies));
    }

    #[tokio::test]
    async fn rejects_unauthenticated_peers() {
        let service = Service::with_loader(|_| Ok(Vec::new()));

        for err in [
            service
                .connect_from(None, "proxy-cookies:github.com")
                .await
                .err()
                .expect("peer=None must be rejected"),
            service
                .connect_from(Some(""), "proxy-cookies:github.com")
                .await
                .err()
                .expect("empty peer must be rejected"),
            service
                .connect("proxy-cookies:github.com")
                .await
                .err()
                .expect("connect without peer must be rejected"),
        ] {
            assert!(err.to_string().contains("authenticated peer"), "{err}");
        }
    }

    #[tokio::test]
    async fn serves_filtered_cookies_over_mux_and_closes_cleanly() {
        let now_unix = 1_800_000_000.0;
        let raw = encode_binarycookies(&[&[
            SyntheticCookie {
                domain: ".github.com",
                name: "session",
                path: "/",
                value: "s1",
                flags: FLAG_SECURE | FLAG_HTTP_ONLY,
                exp_apple: (now_unix + 3600.0) - APPLE_EPOCH_OFFSET,
                creation_apple: 700_000_000.0,
            },
            SyntheticCookie {
                domain: "other.com",
                name: "unrelated",
                path: "/",
                value: "x",
                flags: 0,
                exp_apple: 0.0,
                creation_apple: 700_000_000.0,
            },
        ]]);

        let service = Arc::new(Service::with_loader(move |host| {
            let parsed = parse_binarycookies_at(&raw, now_unix)?;
            Ok(parsed
                .into_iter()
                .filter(|c| cookie_matches_host(&c.domain, host))
                .collect())
        }));

        let (a, b) = tokio::io::duplex(64 * 1024);
        let (ar, aw) = tokio::io::split(a);
        let (br, bw) = tokio::io::split(b);
        let stop = CancellationToken::new();

        struct Refuse;
        #[async_trait::async_trait]
        impl Connector for Refuse {
            async fn connect(&self, _service: &str) -> anyhow::Result<BoxIo> {
                anyhow::bail!("viewer does not serve")
            }
        }

        let _host_mux = Mux::start(
            Arc::new(SocketTransport::new(br, bw)),
            Arc::new(PeerScoped::new("iphone-1", service)),
            false,
            stop.child_token(),
        );
        let client_mux = Mux::start(
            Arc::new(SocketTransport::new(ar, aw)),
            Arc::new(Refuse),
            true,
            stop.child_token(),
        );

        let mut stream = client_mux
            .open("proxy-cookies:api.github.com", false)
            .await
            .unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        let _ = stream.shutdown().await;

        let cookies: Vec<BrowserCookie> = serde_json::from_slice(&buf).unwrap();
        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].name, "session");
        assert_eq!(cookies[0].domain, ".github.com");
        assert!(cookies[0].secure);
        assert!(cookies[0].http_only);

        stop.cancel();
    }
}
