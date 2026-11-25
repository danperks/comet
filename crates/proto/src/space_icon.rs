//! Space icons: the mark a space's own contents already carry, so the sidebar
//! can show a project's real icon instead of its monogram.
//!
//! A space is just a folder, so the only honest source is what's inside it.
//! This module holds the *pure* half of the resolver — which filenames count as
//! an icon, and which of several finds wins — while `zeron_engine::space_icons`
//! does the bounded directory walk and reads the bytes (the folder lives on the
//! owning device, so the scan happens there and the picked blob rides the RPC).
//!
//! Sources, by what the folder turns out to be:
//! - **Web** — `favicon.svg` / `favicon.ico` / `apple-touch-icon.png` at the
//!   root or in the usual served directory (`public`, `static`, `www`, `app`).
//! - **iOS / macOS** — the app icon inside an Xcode `*.appiconset`.
//! - **Android** — `ic_launcher*` inside a `mipmap-*` / `drawable-*` bucket.
//! - **Desktop** — the packaging icon Tauri / Electron keep (`icons/icon.png`,
//!   `build/icon.png`, `*.iconset/icon_512x512.png`).
//!
//! Nothing found is a normal answer: the caller keeps the monogram.

use serde::{Deserialize, Serialize};

/// Space-icon RPC methods.
pub mod methods {
    /// `{ spaceId, raster?, known? }` → [`super::SpaceIconReply`].
    /// Relay-forwardable (`targetDeviceId` picks the device): the device that
    /// owns the space scans the space row's own folder, never a caller-supplied
    /// path. `known` is the [`super::SpaceIconReply::fingerprint`] the caller
    /// already holds; when it still matches, the reply is `unchanged` and
    /// carries no bytes.
    pub const GET_SPACE_ICON: &str = "GetSpaceIcon";
}

/// Ceiling on what an icon may weigh on the wire (it rides an RPC frame
/// base64'd). Matches the MCP icon budget. Big raster masters are downscaled to
/// fit rather than refused — see [`SPACE_ICON_MAX_EDGE`].
pub const MAX_SPACE_ICON_BYTES: usize = 256 * 1024;

/// Ceiling on the source file the host is willing to read and decode. A 1024px
/// app-icon master is routinely over a megabyte; anything past this is artwork.
pub const MAX_SPACE_ICON_SOURCE_BYTES: usize = 8 * 1024 * 1024;

/// Longest edge an icon is shipped at. Rows draw it at 16px and tiles at 36px,
/// so this is generous even on a 3× display — and it turns a 1MB master into a
/// few KB.
pub const SPACE_ICON_MAX_EDGE: u32 = 256;

/// How deep below the space root the walk may go. Deep enough for
/// `apps/ios/App/Assets.xcassets/AppIcon.appiconset/icon.png`, shallow enough
/// that a big monorepo stays a few hundred `read_dir` calls.
pub const MAX_SCAN_DEPTH: usize = 5;

/// Hard ceiling on directories visited per scan, so a pathological tree cannot
/// turn one sidebar row into a filesystem crawl.
pub const MAX_SCAN_DIRS: usize = 600;

/// Where a discovered icon came from. Informational (it explains the pick in
/// logs and tests) and a tie-breaker in [`IconCandidate::score`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpaceIconKind {
    /// Site icon of a web project.
    Web,
    /// Xcode app icon (iOS, and macOS apps built the same way).
    Ios,
    /// Android launcher icon.
    Android,
    /// Desktop packaging icon (Tauri, Electron, `.iconset`).
    Desktop,
}

impl SpaceIconKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Web => "Website icon",
            Self::Ios => "App icon",
            Self::Android => "Launcher icon",
            Self::Desktop => "Desktop app icon",
        }
    }

    /// Tie-break weight when two finds sit at the same depth. An app icon is a
    /// deliberate brand mark; a `favicon.ico` is often a framework default.
    fn rank(self) -> u8 {
        match self {
            Self::Ios => 4,
            Self::Android => 3,
            Self::Desktop => 2,
            Self::Web => 1,
        }
    }
}

/// A resolved space icon: the bytes, base64'd, plus where they came from.
/// Carried inline on the RPC because the viewer may be a different device than
/// the one the folder lives on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceIcon {
    pub kind: SpaceIconKind,
    /// Mime gpui can decode (see [`space_icon_mime_for_ext`]).
    pub mime: String,
    pub base64: String,
    /// Path relative to the space root, `/`-joined — shown in diagnostics and
    /// used as the change fingerprint alongside the bytes.
    pub rel_path: String,
}

/// `GetSpaceIcon` reply. `icon: None` means "scanned, found nothing" — the
/// caller keeps the monogram and should not re-ask immediately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceIconReply {
    pub space_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<SpaceIcon>,
    /// Opaque identity of the host's current verdict, "nothing found"
    /// included. A caller hands it back as `known` to skip the bytes when
    /// nothing changed. Absent from hosts that predate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// The caller's `known` fingerprint is still current: `icon` is left out
    /// and the caller keeps what it has.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unchanged: bool,
}

/// Extensions worth reading, mapped to the mime gpui decodes them under.
/// `ico` is included deliberately — `ImageFormat::Ico` decodes, and a lot of
/// web projects still ship only `favicon.ico`.
pub fn space_icon_mime_for_ext(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        "svg" => Some("image/svg+xml"),
        "png" => Some("image/png"),
        "ico" => Some("image/ico"),
        "webp" => Some("image/webp"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        _ => None,
    }
}

/// Mime of a `name` by its extension, or `None` when it is not an image we
/// can draw.
fn mime_of(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1;
    space_icon_mime_for_ext(ext)
}

/// Format preference for an 18px tile: vectors scale, then png, then the
/// lossy/legacy formats.
fn format_rank(mime: &str) -> u8 {
    match mime {
        "image/svg+xml" => 4,
        "image/png" => 3,
        "image/webp" => 2,
        _ => 1,
    }
}

/// How confident we are that a find is *this* space's own mark.
///
/// The tier is the first thing compared, ahead of size, format and freshness,
/// because those only matter once we believe the file represents the project at
/// all. A 1024px master belonging to a bundled example loses to a 32px
/// `favicon.ico` the project actually declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum IconTier {
    /// Everything else that is merely icon-shaped. Only consulted when the
    /// stricter tiers turn up empty.
    Loose,
    /// A conventional place to keep an icon — `public/`, `static/`, an
    /// `icons/` packaging directory — near the root.
    Conventional,
    /// An unambiguous project mark: an app-icon set, a root-level favicon, or
    /// the icon the space's own HTML declares.
    Strict,
}

/// One icon a scan found, before the bytes are read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconCandidate {
    /// Path relative to the space root, `/`-joined.
    pub rel: String,
    pub kind: SpaceIconKind,
    pub mime: &'static str,
    /// Directory depth below the root (a root-level file is 0).
    pub depth: usize,
    /// Preference within its own family — pixel size for app icons, density
    /// bucket for Android, filename convention for web.
    pub name_rank: u8,
    /// Confidence that this is the space's own mark.
    pub tier: IconTier,
    /// The space's own markup points at this file (`<link rel="icon">`, or a web
    /// manifest it references). The strongest signal there is for "the favicon
    /// of the site in this folder", so it both forces [`IconTier::Strict`] and
    /// sorts first within it.
    pub declared: bool,
    /// Last-modified time, seconds since the epoch (0 when unknown). Read from
    /// the directory entry the walk already has, so it costs no extra `stat`.
    pub mtime: u64,
    /// Newest [`Self::mtime`] among the candidates sharing this one's directory,
    /// filled in by [`rank_candidates`]. Freshness is judged per icon *set*, not
    /// per file: touching one size in an `.appiconset` should not promote that
    /// size over the set's 1024px master.
    pub family_mtime: u64,
}

impl IconCandidate {
    /// Higher wins.
    ///
    /// Tier first (is this the project's mark at all?), then whether the project
    /// declared it, then how recently the icon *set* was touched — the user-
    /// visible effect being that refreshed branding wins over art that has sat
    /// untouched. Only then the old within-family preferences: kind, pixel size,
    /// format, and finally shallowness.
    pub fn score(&self) -> (IconTier, bool, u64, u8, u8, u8, i32) {
        (
            self.tier,
            self.declared,
            // Days, not seconds: a fresh `git clone` stamps every file with the
            // checkout time, and two files written in the same afternoon are not
            // meaningfully ranked by which came second. Coarse buckets let the
            // quality terms below decide those cases.
            self.family_mtime / 86_400,
            self.kind.rank(),
            self.name_rank,
            format_rank(self.mime),
            -(self.depth as i32),
        )
    }

    /// The directory this candidate lives in — its icon "family".
    fn family(&self) -> &str {
        self.rel.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("")
    }
}

/// Fill in [`IconCandidate::family_mtime`] and sort best-first, so the caller can
/// walk the list in preference order and skip anything it fails to read.
pub fn rank_candidates(candidates: &mut [IconCandidate]) {
    let mut newest: std::collections::HashMap<&str, u64> = std::collections::HashMap::new();
    for candidate in candidates.iter() {
        let entry = newest.entry(candidate.family()).or_default();
        *entry = (*entry).max(candidate.mtime);
    }
    let newest: std::collections::HashMap<String, u64> = newest
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    for candidate in candidates.iter_mut() {
        candidate.family_mtime = newest
            .get(candidate.family())
            .copied()
            .unwrap_or(candidate.mtime);
    }
    // Path order breaks the last tie, so a folder holding `assets/` beside
    // `localmodeassets/` resolves the same way on every device rather than
    // however the directory happened to enumerate.
    candidates.sort_by(|a, b| b.score().cmp(&a.score()).then_with(|| a.rel.cmp(&b.rel)));
}

/// The best of everything a scan turned up. Assumes [`rank_candidates`] has run
/// (it is what fills the freshness term); on a raw list it still picks the best
/// tier, just without the per-set mtime.
pub fn best_candidate(candidates: &[IconCandidate]) -> Option<&IconCandidate> {
    candidates.iter().max_by_key(|c| c.score())
}

/// Directories a scan never enters: dependency, build-output and cache trees
/// hold thousands of icons that belong to someone else's project.
///
/// Deliberately *not* here: `build` and `resources`, which are where Electron
/// and Tauri keep the packaging icon. Those are admitted only for an icon-shaped
/// filename, which is a strong enough signal to be worth the visit.
pub fn skip_dir(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    matches!(
        name,
        "node_modules"
            | "bower_components"
            | "jspm_packages"
            | "target"
            | "vendor"
            | "third_party"
            | "Pods"
            | "Carthage"
            | "venv"
            | "env"
            | "__pycache__"
            | "site-packages"
            | "DerivedData"
            | "coverage"
            | "tmp"
            | "temp"
            | "cache"
            | "Debug"
            | "Release"
            | "bazel-out"
            | "bazel-bin"
            | "bazel-testlogs"
    )
}

/// Directories whose contents are incidental to the project: generated output,
/// and other people's projects carried along as examples or fixtures. Walked
/// (something in there may be all we find) but never trusted above
/// [`IconTier::Loose`].
fn is_incidental_dir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "dist"
            | "out"
            | "output"
            | "_site"
            | "storybook-static"
            | "demo"
            | "demos"
            | "snapshots"
            | "template"
            | "templates"
            | "node_modules"
    )
        // Prefixes, so `testassets` and `example-app` are caught alongside
        // `tests` and `examples`.
        || ["test", "example", "sample", "fixture", "mock", "stub"]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
}

/// Files whose `<link rel="icon">` is worth reading: the entry point of the site
/// living in this folder.
pub fn is_site_entry(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "index.html" | "index.htm" | "app.html" | "default.html"
    )
}

/// Cap on how much of an HTML file (or web manifest) is read looking for a
/// declared icon. The `<head>` is at the top; nothing past this is a `<link>`
/// worth having.
pub const MAX_HTML_PROBE_BYTES: usize = 64 * 1024;

/// `href`s of every icon `<link>` in `html`, best-declared first.
///
/// A deliberately small scanner rather than a real HTML parser: the shapes that
/// matter (`rel="icon"`, `rel="shortcut icon"`, `rel="apple-touch-icon"`,
/// `rel="mask-icon"`) are all one flat tag, and a malformed page should cost us
/// nothing.
pub fn html_declared_icons(html: &str) -> Vec<String> {
    let mut found: Vec<(u8, String)> = Vec::new();
    for tag in link_tags(html) {
        let Some(rel) = tag_attr(&tag, "rel") else {
            continue;
        };
        let rel = rel.to_ascii_lowercase();
        if !rel.split_whitespace().any(|word| word.contains("icon")) {
            continue;
        }
        let Some(href) = tag_attr(&tag, "href") else {
            continue;
        };
        // An `apple-touch-icon` is a full-bleed 180px+ artwork; a plain `icon`
        // may be a 16px `.ico`. Prefer the former when a page offers both.
        let rank = if rel.contains("apple-touch") { 2 } else { 1 };
        found.push((rank, href));
    }
    // Stable, so equally-ranked links keep the order the page declared them in.
    found.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
    found.into_iter().map(|(_, href)| href).collect()
}

/// `href` of the web manifest the page references, if any.
pub fn html_manifest_href(html: &str) -> Option<String> {
    link_tags(html).into_iter().find_map(|tag| {
        let rel = tag_attr(&tag, "rel")?;
        (rel.trim().eq_ignore_ascii_case("manifest")).then(|| tag_attr(&tag, "href"))?
    })
}

/// `src`s of the icons a web manifest declares, largest declared size first.
pub fn manifest_icon_srcs(json: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(icons) = value.get("icons").and_then(|i| i.as_array()) else {
        return Vec::new();
    };
    let mut found: Vec<(u32, String)> = icons
        .iter()
        .filter_map(|icon| {
            let src = icon.get("src")?.as_str()?.to_string();
            // `"sizes": "192x192 512x512"` — take the largest listed.
            let size = icon
                .get("sizes")
                .and_then(|s| s.as_str())
                .map(|sizes| {
                    sizes
                        .split_whitespace()
                        .filter_map(|s| s.split_once(['x', 'X']))
                        .filter_map(|(w, _)| w.parse::<u32>().ok())
                        .max()
                        .unwrap_or(0)
                })
                .unwrap_or(0);
            Some((size, src))
        })
        .collect();
    found.sort_by_key(|(size, _)| std::cmp::Reverse(*size));
    found.into_iter().map(|(_, src)| src).collect()
}

/// Every `<link ...>` tag body in `html`.
fn link_tags(html: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let mut tags = Vec::new();
    let mut from = 0usize;
    while let Some(open) = lower[from..].find("<link") {
        let start = from + open;
        let end = lower[start..]
            .find('>')
            .map(|e| start + e)
            .unwrap_or(lower.len());
        tags.push(html[start..end].to_string());
        from = end;
        if tags.len() >= 64 {
            break;
        }
    }
    tags
}

/// Value of `name="..."` inside one tag body, quoted or bare.
fn tag_attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(at) = lower[from..].find(name) {
        let start = from + at;
        from = start + name.len();
        // Must be a whole attribute name: preceded by space, followed by `=`.
        if start > 0 && !lower.as_bytes()[start - 1].is_ascii_whitespace() {
            continue;
        }
        let rest = tag[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let value = match rest.chars().next()? {
            quote @ ('"' | '\'') => rest[1..].split(quote).next()?,
            _ => rest.split_whitespace().next()?,
        };
        let value = value.trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// Resolve an `href` declared by a page living in `page_dir` (a `/`-joined path
/// from the space root, empty at the root) into a path from the space root.
///
/// Site-absolute hrefs (`/favicon.ico`) resolve against the page's own directory,
/// because that directory *is* the web root being served. Remote and inline
/// sources are refused — the point is to find a file inside the space.
pub fn resolve_site_href(page_dir: &str, href: &str) -> Option<String> {
    let href = href.split(['?', '#']).next()?.trim();
    if href.is_empty() || href.contains("://") || href.starts_with("data:") {
        return None;
    }
    let mut parts: Vec<&str> = if page_dir.is_empty() {
        Vec::new()
    } else {
        page_dir.split('/').collect()
    };
    for segment in href.trim_start_matches('/').split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    (!joined.is_empty()).then_some(joined)
}

/// Directories a web project serves static files from (where a favicon lives
/// when it is not at the root).
fn is_web_root(dir: &str) -> bool {
    matches!(
        dir,
        "" | "public" | "static" | "www" | "app" | "src" | "assets" | "web" | "site" | "docs"
    )
}

/// Directories desktop packagers keep their icon in.
fn is_desktop_dir(dir: &str) -> bool {
    matches!(dir, "icons" | "icon" | "build" | "resources" | "installer")
}

/// The largest pixel size a filename advertises (`icon_512x512@2x.png` → 1024,
/// `AppIcon-180.png` → 180), scaled into a rank. Bigger is better: gpui
/// downsamples cleanly, and a 1024px master is the crispest thing available.
fn pixel_rank(name: &str) -> u8 {
    let mut best = 0u32;
    let mut digits = String::new();
    let mut scale = 1u32;
    for ch in name.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            continue;
        }
        if !digits.is_empty() {
            if let Ok(value) = digits.parse::<u32>() {
                // `@2x` / `@3x` multiplies the size that precedes it.
                if ch == 'x' && name.contains(&format!("@{value}x")) && value <= 4 {
                    scale = scale.max(value);
                } else {
                    best = best.max(value);
                }
            }
            digits.clear();
        }
    }
    if let Ok(value) = digits.parse::<u32>() {
        best = best.max(value);
    }
    let pixels = best.saturating_mul(scale);
    // 0 (an unsized name like `icon.png`) still beats nothing; a 1024 master
    // tops out the scale.
    ((pixels / 128).min(8) as u8) + 1
}

/// Android density bucket preference, highest density first.
fn density_rank(dir: &str) -> u8 {
    if dir.contains("xxxhdpi") {
        6
    } else if dir.contains("xxhdpi") {
        5
    } else if dir.contains("xhdpi") {
        4
    } else if dir.contains("hdpi") {
        3
    } else if dir.contains("mdpi") {
        2
    } else if dir.contains("anydpi") {
        // Vector-only bucket: the drawable it points at is not an image file.
        1
    } else {
        1
    }
}

/// What the walk knows about the space as a whole, for judging whether a find
/// belongs to *this* space.
#[derive(Debug, Clone, Copy)]
pub struct SpaceScan<'a> {
    /// The space folder's own name, lowercased — a `everysphere.svg` sitting in
    /// the `everysphere` folder is unmistakably its mark.
    pub name: &'a str,
    /// Whether the space root is itself a project (a manifest or a repository
    /// at the top level).
    ///
    /// This is what separates a project from a *container* of projects — a home
    /// directory, a `~/Coding`. In a container, anything below the first level
    /// belongs to one of the children, so borrowing a child's favicon would be
    /// straightforwardly wrong; in a project (including a monorepo), a mark
    /// several levels down is usually still the thing the repo builds.
    pub root_is_project: bool,
}

/// How deep a web icon may sit and still be believable as the space's own.
/// Favicons are boilerplate — every scaffold emits one — so an unanchored one
/// deep in the tree is far more likely to be some sub-package's than the site's.
/// A [`IconCandidate::declared`] favicon ignores this: the markup named it.
const MAX_WEB_ICON_DEPTH: usize = 3;

/// Classify one file the scan walked past.
///
/// `dir` is the name of the file's immediate parent (empty at the space root),
/// `rel` its `/`-joined path from the root, `depth` how many directories deep it
/// sits, and `mtime` its modification time in seconds since the epoch (0 when the
/// walk could not read it). `None` means "not this space's icon" — the
/// overwhelmingly common answer.
pub fn classify_icon_file(
    scan: &SpaceScan<'_>,
    dir: &str,
    name: &str,
    rel: &str,
    depth: usize,
    mtime: u64,
) -> Option<IconCandidate> {
    let mime = mime_of(name)?;
    let lower = name.to_ascii_lowercase();
    let stem = lower.rsplit_once('.').map(|(s, _)| s).unwrap_or(&lower);
    let dir_lower = dir.to_ascii_lowercase();

    // Path-level verdicts. `skip_dir` already keeps the walk out of dependency
    // trees; re-checking here means a candidate can never arrive from one by
    // another route (a symlinked or explicitly-probed path), however new it is.
    let ancestors: Vec<&str> = rel.split('/').rev().skip(1).collect();
    if ancestors.iter().any(|dir| skip_dir(dir)) {
        return None;
    }
    let incidental = ancestors.iter().any(|dir| is_incidental_dir(dir));

    let (kind, name_rank, tier) = if dir.ends_with(".appiconset") {
        // An asset catalog's app-icon set is unambiguous: someone shipped an app
        // with this as its face. Xcode writes every size into it; take the
        // biggest.
        (SpaceIconKind::Ios, pixel_rank(&lower), IconTier::Strict)
    } else if dir.ends_with(".iconset") {
        (SpaceIconKind::Desktop, pixel_rank(&lower), IconTier::Strict)
    } else if (dir_lower.starts_with("mipmap") || dir_lower.starts_with("drawable"))
        && stem.starts_with("ic_launcher")
    {
        // `ic_launcher` is the launcher itself; `_foreground`/`_background` are
        // adaptive layers that read wrong on their own.
        let layer_penalty = u8::from(stem == "ic_launcher");
        (
            SpaceIconKind::Android,
            density_rank(&dir_lower) * 2 + layer_penalty,
            IconTier::Strict,
        )
    } else if is_desktop_dir(&dir_lower)
        // Tauri/Electron icon dirs name files either plainly or by size
        // (`128x128@2x.png`); both are the app's own mark.
        && (matches!(stem, "icon" | "app-icon" | "appicon" | "logo") || stem.contains("128x128"))
    {
        // Packaging directories are conventional rather than unmistakable —
        // `resources/icon.png` is also what a random asset folder looks like — so
        // only a shallow one is Strict.
        let tier = if depth <= 3 {
            IconTier::Strict
        } else {
            IconTier::Conventional
        };
        (SpaceIconKind::Desktop, pixel_rank(&lower), tier)
    } else {
        // Web, and anything else icon-shaped. The name carries the confidence.
        let rank = match stem {
            _ if stem == scan.name && !scan.name.is_empty() => 6,
            "favicon" => 5,
            "apple-touch-icon" => 4,
            "icon" => 3,
            "logo" | "logomark" | "brand" => 2,
            _ => return None,
        };
        let tier = if depth == 0 {
            // At the space root there is nothing else it could belong to.
            IconTier::Strict
        } else if is_web_root(&dir_lower) && depth <= 2 {
            IconTier::Conventional
        } else {
            IconTier::Loose
        };
        (SpaceIconKind::Web, rank, tier)
    };

    if kind == SpaceIconKind::Web && depth > MAX_WEB_ICON_DEPTH {
        return None;
    }
    let tier = if incidental { IconTier::Loose } else { tier };
    // A container folder — a home directory, a `~/Coding` — has no mark of its
    // own, and everything inside it belongs to one of its children. Take only
    // what sits unmistakably at its top level; a stray `Downloads/Icon.png` is
    // not what that folder is.
    if !scan.root_is_project && tier != IconTier::Strict {
        return None;
    }

    Some(IconCandidate {
        rel: rel.to_string(),
        kind,
        mime,
        depth,
        name_rank,
        tier,
        declared: false,
        mtime,
        family_mtime: mtime,
    })
}

/// Mark the candidate the space's own markup points at (see
/// [`IconCandidate::declared`]). `rel` paths are compared case-insensitively
/// because a declared `/Favicon.ico` and an on-disk `favicon.ico` are the same
/// file on macOS. Returns whether anything matched.
pub fn mark_declared(candidates: &mut [IconCandidate], declared: &[String]) -> bool {
    let mut matched = false;
    for candidate in candidates.iter_mut() {
        if declared
            .iter()
            .any(|rel| rel.eq_ignore_ascii_case(&candidate.rel))
        {
            candidate.declared = true;
            candidate.tier = IconTier::Strict;
            matched = true;
        }
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Classify as if found in a project-rooted space named `proj`.
    fn classify(rel: &str) -> Option<IconCandidate> {
        classify_at(rel, 0)
    }

    /// Classify with an explicit mtime, for the freshness tie-break.
    fn classify_at(rel: &str, mtime: u64) -> Option<IconCandidate> {
        classify_in(
            &SpaceScan {
                name: "proj",
                root_is_project: true,
            },
            rel,
            mtime,
        )
    }

    fn classify_in(scan: &SpaceScan<'_>, rel: &str, mtime: u64) -> Option<IconCandidate> {
        let (dir, name) = match rel.rsplit_once('/') {
            Some((head, name)) => (head.rsplit('/').next().unwrap_or(""), name),
            None => ("", rel),
        };
        classify_icon_file(scan, dir, name, rel, rel.matches('/').count(), mtime)
    }

    /// Rank a set the way a scan does, and name the winner.
    fn winner(rels: &[&str]) -> String {
        let mut candidates: Vec<IconCandidate> =
            rels.iter().filter_map(|rel| classify(rel)).collect();
        rank_candidates(&mut candidates);
        candidates
            .first()
            .map(|c| c.rel.clone())
            .unwrap_or_default()
    }

    const DAY: u64 = 86_400;

    #[test]
    fn web_projects_resolve_their_favicon() {
        let root = classify("favicon.ico").expect("root favicon");
        assert_eq!(root.kind, SpaceIconKind::Web);
        assert_eq!(root.mime, "image/ico");
        assert_eq!(root.depth, 0);

        let public = classify("public/favicon.svg").expect("public favicon");
        assert_eq!(public.kind, SpaceIconKind::Web);
        assert_eq!(public.mime, "image/svg+xml");
        assert!(classify("public/apple-touch-icon.png").is_some());
        // Not every image in `public/` is the site's mark.
        assert!(classify("public/hero-banner.png").is_none());
    }

    #[test]
    fn xcode_and_android_app_icons_resolve() {
        let ios = classify("App/Assets.xcassets/AppIcon.appiconset/Icon-1024.png")
            .expect("appiconset png");
        assert_eq!(ios.kind, SpaceIconKind::Ios);

        let android =
            classify("app/src/main/res/mipmap-xxxhdpi/ic_launcher.png").expect("mipmap launcher");
        assert_eq!(android.kind, SpaceIconKind::Android);
        // Adaptive layers are recognised but rank below the composed icon.
        let layer = classify("app/src/main/res/mipmap-xxxhdpi/ic_launcher_foreground.png")
            .expect("foreground layer");
        assert!(android.name_rank > layer.name_rank);
        assert!(classify("app/src/main/res/mipmap-xxxhdpi/splash.png").is_none());
    }

    #[test]
    fn desktop_packaging_icons_resolve() {
        assert_eq!(
            classify("src-tauri/icons/icon.png")
                .expect("tauri icon")
                .kind,
            SpaceIconKind::Desktop
        );
        assert_eq!(
            classify("build/icon.png").expect("electron icon").kind,
            SpaceIconKind::Desktop
        );
        assert_eq!(
            classify("Icon.iconset/icon_512x512@2x.png")
                .expect("iconset")
                .kind,
            SpaceIconKind::Desktop
        );
    }

    #[test]
    fn undecodable_formats_are_never_candidates() {
        // `.icns` is the macOS bundle format — nothing in the UI can draw it.
        assert!(classify("build/icon.icns").is_none());
        assert!(classify("public/favicon.bmp").is_none());
        assert!(classify("public/favicon").is_none());
    }

    /// A vendored example app's icon must never beat the project's own favicon,
    /// however big or deliberate the example's artwork is.
    #[test]
    fn shallower_marks_win_then_the_deliberate_ones() {
        let root = classify("favicon.ico").unwrap();
        let nested = classify("examples/demo/App/A.xcassets/AppIcon.appiconset/i.png").unwrap();
        assert_eq!(nested.tier, IconTier::Loose, "an example's icon is loose");
        assert_eq!(best_candidate(&[nested.clone(), root.clone()]), Some(&root));

        // Same depth: the app icon beats the framework-default favicon.
        let web = classify("public/favicon.ico").unwrap();
        let app = classify("AppIcon.appiconset/Icon.png").unwrap();
        assert_eq!(web.depth, app.depth);
        assert_eq!(best_candidate(&[web, app.clone()]), Some(&app));

        assert_eq!(best_candidate(&[]), None);
    }

    /// The tier is compared before size, so a strict-but-small mark beats a
    /// loose-but-huge one. This is the everysphere shape: a real `.iconset`
    /// several levels down against a stray `icon.png` in a design folder.
    #[test]
    fn a_strict_mark_beats_a_loose_one_however_large() {
        let iconset = classify("design/assets/icons.iconset/icon_512x512@2x.png").unwrap();
        let loose = classify("design/assets/icon.png").unwrap();
        assert_eq!(iconset.tier, IconTier::Strict);
        assert!(loose.tier < IconTier::Strict);
        assert!(iconset.depth > loose.depth, "and it is deeper");
        assert_eq!(
            winner(&[
                "design/assets/icon.png",
                "design/assets/icons.iconset/icon_512x512@2x.png",
            ]),
            "design/assets/icons.iconset/icon_512x512@2x.png"
        );
    }

    /// Within a tier the freshest icon *set* wins — the user-facing ask, so that
    /// refreshed branding replaces art nobody has touched in a year.
    #[test]
    fn the_freshest_icon_set_wins_its_tier() {
        let mut candidates = vec![
            classify_at("public/favicon.png", 100 * DAY).unwrap(),
            classify_at("static/favicon.png", 900 * DAY).unwrap(),
        ];
        rank_candidates(&mut candidates);
        assert_eq!(candidates[0].rel, "static/favicon.png");

        // But freshness never reaches across tiers: a newer loose find still
        // loses to a stale strict one.
        let mut mixed = vec![
            classify_at("favicon.ico", 1).unwrap(),
            classify_at("packages/ui/assets/favicon.png", 999 * DAY).unwrap(),
        ];
        rank_candidates(&mut mixed);
        assert_eq!(candidates[0].tier, IconTier::Conventional);
        assert_eq!(mixed[0].rel, "favicon.ico");
    }

    /// Freshness is judged per set, so touching one size in an `.appiconset`
    /// must not promote a 40px thumbnail over the 1024px master.
    #[test]
    fn a_touched_small_size_does_not_beat_its_own_master() {
        let mut candidates = vec![
            classify_at("A.appiconset/Icon-1024.png", 10 * DAY).unwrap(),
            classify_at("A.appiconset/Icon-40.png", 900 * DAY).unwrap(),
        ];
        rank_candidates(&mut candidates);
        assert_eq!(candidates[0].rel, "A.appiconset/Icon-1024.png");
        assert_eq!(
            candidates[0].family_mtime, candidates[1].family_mtime,
            "one set, one freshness"
        );
    }

    /// A folder that is not itself a project — a home directory, a `~/Coding` —
    /// is a drawer of other projects. Their marks are not its mark.
    #[test]
    fn a_container_folder_only_speaks_for_its_own_top_level() {
        let container = SpaceScan {
            name: "danperks",
            root_is_project: false,
        };
        assert!(
            classify_in(&container, "Projects/some-site/public/favicon.svg", 0).is_none(),
            "a nested project's favicon is not the container's icon"
        );
        assert!(
            classify_in(&container, "favicon.ico", 0).is_some(),
            "its own root-level mark still counts"
        );
        // The same path inside a real project is admitted — a monorepo's mark can
        // be deep — but only ever as a loose find.
        let in_project = classify("packages/site/public/favicon.svg").expect("admitted");
        assert_eq!(in_project.tier, IconTier::Loose);
    }

    /// A file named after the space is unmistakably its mark.
    #[test]
    fn a_mark_named_after_the_space_outranks_a_generic_one() {
        let named = classify("assets/proj.svg").expect("named after the space");
        let generic = classify("assets/logo.svg").unwrap();
        assert!(named.name_rank > generic.name_rank);
    }

    /// Within one appiconset, the largest master wins (crispest downsample).
    #[test]
    fn largest_app_icon_master_wins() {
        let small = classify("A.appiconset/Icon-60.png").unwrap();
        let large = classify("A.appiconset/Icon-1024.png").unwrap();
        assert!(large.name_rank > small.name_rank);
        assert_eq!(best_candidate(&[small, large.clone()]), Some(&large));
        // `@2x` multiplies the declared size.
        assert!(pixel_rank("icon_512x512@2x.png") >= pixel_rank("icon_512x512.png"));
    }

    /// Vector beats raster only as the last tie-break — never across depth.
    #[test]
    fn svg_wins_a_pure_format_tie() {
        let png = classify("public/favicon.png").unwrap();
        let svg = classify("public/favicon.svg").unwrap();
        assert_eq!(best_candidate(&[png, svg.clone()]), Some(&svg));
    }

    #[test]
    fn dependency_trees_are_skipped() {
        for dir in [
            "node_modules",
            "bower_components",
            "target",
            "Pods",
            ".git",
            ".next",
            ".cache",
            ".build",
            "DerivedData",
            "third_party",
            "bazel-out",
        ] {
            assert!(skip_dir(dir), "{dir} should be skipped");
        }
        // `build` and `resources` stay walkable: that is where Electron and
        // Tauri keep the packaging icon.
        for dir in ["public", "app", "src-tauri", "apps", "build"] {
            assert!(!skip_dir(dir), "{dir} should be scanned");
        }
    }

    /// The exclusion is a verdict about ownership, so freshness must not buy a
    /// way around it — a just-installed dependency is the newest thing on disk.
    #[test]
    fn a_dependencys_icon_is_refused_however_new_it_is() {
        assert!(classify_at("node_modules/pkg/public/favicon.ico", 9_999 * DAY).is_none());
        assert!(classify_at("vendor/thing/icon.png", 9_999 * DAY).is_none());
        let mut only_ours = vec![classify_at("public/favicon.ico", 1).unwrap()];
        rank_candidates(&mut only_ours);
        assert_eq!(only_ours[0].rel, "public/favicon.ico");
    }

    /// Generated output holds copies of the real thing; prefer the source.
    #[test]
    fn build_output_copies_lose_to_the_source() {
        assert_eq!(
            winner(&["dist/favicon.ico", "public/favicon.ico"]),
            "public/favicon.ico"
        );
        assert_eq!(
            classify("dist/favicon.ico").unwrap().tier,
            IconTier::Loose,
            "output is never trusted above loose"
        );
    }

    #[test]
    fn a_pages_declared_icon_is_read_out_of_its_markup() {
        let html = r#"
            <!doctype html><html><head>
              <link rel="stylesheet" href="/app.css">
              <link rel="icon" type="image/png" href="/brand/mark-2024.png">
              <link rel='apple-touch-icon' sizes='180x180' href='/apple-touch.png'>
              <link rel="manifest" href="/site.webmanifest">
            </head></html>
        "#;
        let icons = html_declared_icons(html);
        // The apple-touch artwork is the bigger, deliberate one.
        assert_eq!(icons.first().map(String::as_str), Some("/apple-touch.png"));
        assert!(icons.iter().any(|h| h == "/brand/mark-2024.png"));
        assert_eq!(icons.len(), 2, "stylesheets are not icons: {icons:?}");
        assert_eq!(
            html_manifest_href(html).as_deref(),
            Some("/site.webmanifest")
        );
    }

    #[test]
    fn manifest_icons_are_read_largest_first() {
        let json = r#"{"icons":[
            {"src":"/i-192.png","sizes":"192x192"},
            {"src":"/i-512.png","sizes":"512x512"},
            {"src":"/i.svg"}
        ]}"#;
        assert_eq!(
            manifest_icon_srcs(json),
            vec!["/i-512.png", "/i-192.png", "/i.svg"]
        );
        assert!(manifest_icon_srcs("not json").is_empty());
    }

    /// Site-absolute hrefs resolve against the directory being served, which is
    /// where the page itself lives — not the filesystem root.
    #[test]
    fn declared_hrefs_resolve_against_the_served_directory() {
        assert_eq!(
            resolve_site_href("public", "/favicon.ico").as_deref(),
            Some("public/favicon.ico")
        );
        assert_eq!(
            resolve_site_href("", "./icons/mark.svg").as_deref(),
            Some("icons/mark.svg")
        );
        assert_eq!(
            resolve_site_href("web/public", "../shared/mark.png").as_deref(),
            Some("web/shared/mark.png")
        );
        assert_eq!(
            resolve_site_href("public", "/favicon.ico?v=3").as_deref(),
            Some("public/favicon.ico")
        );
        // Nothing that points outside the space.
        assert!(resolve_site_href("", "https://cdn.example.com/i.png").is_none());
        assert!(resolve_site_href("", "data:image/png;base64,AAA").is_none());
        assert!(resolve_site_href("", "../../escape.png").is_none());
    }

    /// The declared icon is the site's own answer about itself, so it wins even
    /// against a fresher favicon sitting in a more conventional place.
    #[test]
    fn a_declared_icon_beats_an_incidental_favicon() {
        let declared_rel = "public/brand/logo.png";
        let mut candidates = vec![
            classify_at("public/favicon.ico", 900 * DAY).unwrap(),
            classify_at(declared_rel, 1).unwrap(),
        ];
        assert_eq!(
            candidates[1].tier,
            IconTier::Loose,
            "unremarkable until the markup names it"
        );
        assert!(mark_declared(&mut candidates, &[declared_rel.to_string()]));
        rank_candidates(&mut candidates);
        assert_eq!(candidates[0].rel, declared_rel);
        assert!(candidates[0].declared);
        assert_eq!(candidates[0].tier, IconTier::Strict);
    }

    #[test]
    fn site_entry_points_are_recognised() {
        assert!(is_site_entry("index.html"));
        assert!(is_site_entry("Index.HTML"));
        assert!(!is_site_entry("about.html"));
        assert!(!is_site_entry("index.js"));
    }

    #[test]
    fn reply_shape_omits_a_missing_icon() {
        let empty = SpaceIconReply {
            space_id: "s1".into(),
            icon: None,
            fingerprint: None,
            unchanged: false,
        };
        let json = serde_json::to_string(&empty).unwrap();
        assert_eq!(json, r#"{"spaceId":"s1"}"#);

        let found = SpaceIconReply {
            space_id: "s1".into(),
            icon: Some(SpaceIcon {
                kind: SpaceIconKind::Web,
                mime: "image/png".into(),
                base64: "AAA".into(),
                rel_path: "public/favicon.png".into(),
            }),
            fingerprint: Some("abc".into()),
            unchanged: false,
        };
        let round: SpaceIconReply =
            serde_json::from_str(&serde_json::to_string(&found).unwrap()).unwrap();
        assert_eq!(round, found);
    }
}
