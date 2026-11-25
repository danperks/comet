//! Space icon discovery: find the mark a space's folder already carries and
//! hand it to whoever is drawing the row.
//!
//! The folder lives on this device, so this is where the scan happens — a
//! viewer on a phone asks over the relay (`GetSpaceIcon` is forwardable) and
//! gets the bytes inline. Which files count and which find wins is
//! [`zeron_proto::space_icon`]; this module is the bounded walk, the size cap,
//! and the verdict store that keeps a sidebar repaint off the filesystem.
//!
//! A project is walked once. The verdict — including "no icon here" — is kept
//! in memory and under `{data_dir}/space-icons/`, so it survives restarts and
//! every later ask is a lookup. It is looked at again lazily: when a new
//! session starts in the project and the verdict is older than
//! [`RECHECK_INTERVAL`], the folder is walked again in the background and a
//! better (or newly added) candidate replaces the old one.
//!
//! Cheapness is the whole design constraint:
//! - the walk is depth-first, depth-capped ([`space_icon::MAX_SCAN_DEPTH`])
//!   and dir-capped ([`space_icon::MAX_SCAN_DIRS`]), and never enters
//!   dependency or build trees;
//! - it runs on a blocking worker, never the reactor;
//! - an oversized raster is downscaled to [`space_icon::SPACE_ICON_MAX_EDGE`]
//!   rather than refused, so a megabyte app-icon master still shows up;
//! - one scan per folder at a time: concurrent asks for the same space share
//!   the result instead of each walking the tree.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use zeron_proto::space_icon::{
    self, IconCandidate, MAX_SCAN_DEPTH, MAX_SCAN_DIRS, MAX_SPACE_ICON_BYTES,
    MAX_SPACE_ICON_SOURCE_BYTES, SPACE_ICON_MAX_EDGE, SpaceIcon, SpaceIconKind, SpaceIconReply,
    SpaceScan, classify_icon_file, methods, skip_dir, space_icon_mime_for_ext,
};
use zeron_rpc::{RpcError, RpcReply, parse_params};

use crate::workspace_host::WorkspaceHost;

mod raster;

/// How old a verdict must be before a new session in the project walks the
/// folder again. Icons change rarely; this only bounds how long a newly added
/// or replaced icon waits to be noticed.
pub const RECHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// Overrides [`RECHECK_INTERVAL`] (seconds), for testing the revisit path.
const RECHECK_ENV: &str = "ZERON_SPACE_ICON_RECHECK_SECS";

/// Entries read per directory. A directory with more children than this is not
/// somewhere an app icon is kept.
const MAX_DIR_ENTRIES: usize = 2_000;

/// How many candidates to try reading before giving up — the top pick can be
/// unreadable (oversized, permission-denied) and the runner-up is usually fine.
const MAX_READ_ATTEMPTS: usize = 4;

/// One folder's verdict, as kept in memory and on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Verdict {
    /// The folder, so a stored file can be told apart from a hash collision.
    path: String,
    /// When the walk ran, seconds since the epoch.
    checked_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icon: Option<SpaceIcon>,
}

impl Verdict {
    fn new(root: &Path, icon: Option<SpaceIcon>) -> Self {
        Self {
            path: root.to_string_lossy().into_owned(),
            checked_at: now_secs(),
            icon,
        }
    }
}

/// Per-device space icon resolver and verdict store.
#[derive(Default)]
pub struct SpaceIcons {
    /// Where verdicts persist. Unset (tests, a UI process without an engine)
    /// keeps them in memory only.
    store: OnceLock<PathBuf>,
    cache: Mutex<HashMap<PathBuf, Verdict>>,
    /// Folders with a scan in flight, so N sidebar rows for one folder do not
    /// start N walks.
    in_flight: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0)
}

fn recheck_interval() -> Duration {
    std::env::var(RECHECK_ENV)
        .ok()
        .and_then(|secs| secs.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(RECHECK_INTERVAL)
}

/// Identity of a verdict for `known`/`unchanged`: changes whenever the picked
/// file or its bytes do, and is stable for "nothing found".
pub fn fingerprint(icon: Option<&SpaceIcon>) -> String {
    let Some(icon) = icon else {
        return "none".into();
    };
    let mut hash = Sha256::new();
    hash.update(icon.rel_path.as_bytes());
    hash.update([0]);
    hash.update(icon.mime.as_bytes());
    hash.update([0]);
    hash.update(icon.base64.as_bytes());
    hash.finalize()[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl SpaceIcons {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// A resolver whose verdicts persist under `dir`.
    pub fn with_store(dir: PathBuf) -> Arc<Self> {
        let icons = Self::default();
        let _ = icons.store.set(dir);
        Arc::new(icons)
    }

    /// The icon for a space folder: the stored verdict when there is one,
    /// otherwise one bounded scan on a blocking worker. `None` means "nothing
    /// to show" — the caller keeps the monogram.
    pub async fn resolve(&self, path: &str) -> Option<SpaceIcon> {
        let root = PathBuf::from(path);
        if let Some(known) = self.verdict(&root) {
            return known.icon;
        }
        self.walk(root, None).await
    }

    /// Walk the folder again when its verdict is older than the recheck
    /// interval (or it has none yet). Returns whether a walk ran.
    pub async fn revisit(&self, path: &str) -> bool {
        let root = PathBuf::from(path);
        let cutoff = now_secs().saturating_sub(recheck_interval().as_secs());
        if self
            .verdict(&root)
            .is_some_and(|known| known.checked_at > cutoff)
        {
            return false;
        }
        let before = self.verdict(&root).map(|known| known.icon);
        let after = self.walk(root.clone(), Some(cutoff)).await;
        if let Some(before) = before
            && before.as_ref().map(|icon| &icon.rel_path)
                != after.as_ref().map(|icon| &icon.rel_path)
        {
            tracing::info!(
                root = %root.display(),
                from = before.as_ref().map(|icon| icon.rel_path.as_str()).unwrap_or("-"),
                to = after.as_ref().map(|icon| icon.rel_path.as_str()).unwrap_or("-"),
                "space icon changed"
            );
        }
        true
    }

    /// One scan of `root`, serialized per folder. A verdict that is already
    /// there and newer than `stale_before` (any verdict, when `None`) is
    /// returned instead — whoever lost the race reads what the winner stored.
    async fn walk(&self, root: PathBuf, stale_before: Option<u64>) -> Option<SpaceIcon> {
        let gate = {
            let mut in_flight = lock(&self.in_flight);
            in_flight
                .entry(root.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _held = gate.lock().await;
        if let Some(known) = self.verdict(&root)
            && stale_before.is_none_or(|cutoff| known.checked_at > cutoff)
        {
            return known.icon;
        }
        let verdict = {
            let walked = root.clone();
            let store = self.store.get().cloned();
            tokio::task::spawn_blocking(move || {
                let verdict = Verdict::new(&walked, scan(&walked));
                if let Some(store) = store {
                    persist(&store, &verdict);
                }
                verdict
            })
            .await
            .unwrap_or_else(|err| {
                tracing::debug!(error = %err, "space icon scan panicked");
                Verdict::new(&root, None)
            })
        };
        let icon = verdict.icon.clone();
        lock(&self.cache).insert(root.clone(), verdict);
        lock(&self.in_flight).remove(&root);
        icon
    }

    /// [`Self::resolve`] for a caller already off the reactor: the same store,
    /// but a folder with no verdict is walked on the calling thread.
    pub fn resolve_blocking(&self, root: &Path) -> Option<SpaceIcon> {
        if let Some(known) = self.verdict(root) {
            return known.icon;
        }
        let verdict = Verdict::new(root, scan(root));
        if let Some(store) = self.store.get() {
            persist(store, &verdict);
        }
        let icon = verdict.icon.clone();
        lock(&self.cache).insert(root.to_path_buf(), verdict);
        icon
    }

    /// The verdict for `root`, from memory or else from the store. `None`
    /// means the folder has never been walked.
    fn verdict(&self, root: &Path) -> Option<Verdict> {
        if let Some(known) = lock(&self.cache).get(root) {
            return Some(known.clone());
        }
        let stored = load(self.store.get()?, root)?;
        lock(&self.cache).insert(root.to_path_buf(), stored.clone());
        Some(stored)
    }

    /// Forget every verdict in memory, so the next ask reads the store (or,
    /// with none, walks the folder again).
    pub fn clear(&self) {
        lock(&self.cache).clear();
    }
}

/// The store file for one folder.
fn verdict_file(store: &Path, root: &Path) -> PathBuf {
    let digest = Sha256::digest(root.to_string_lossy().as_bytes());
    let name: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    store.join(format!("{name}.json"))
}

fn load(store: &Path, root: &Path) -> Option<Verdict> {
    let bytes = std::fs::read(verdict_file(store, root)).ok()?;
    let verdict: Verdict = serde_json::from_slice(&bytes).ok()?;
    (Path::new(&verdict.path) == root).then_some(verdict)
}

fn persist(store: &Path, verdict: &Verdict) {
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(store)?;
        let file = verdict_file(store, Path::new(&verdict.path));
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(verdict)?)?;
        std::fs::rename(tmp, file)
    };
    if let Err(err) = write() {
        tracing::debug!(error = %err, path = %verdict.path, "space icon verdict not saved");
    }
}

/// Walk `root` for the best icon it carries and read its bytes.
///
/// Synchronous and self-contained so tests can point it at a tempdir.
pub fn scan(root: &Path) -> Option<SpaceIcon> {
    let candidates = ranked_candidates(root);
    // Best first; an unreadable one (oversized, permission-denied) is skipped and
    // the runner-up gets its turn.
    for best in candidates.iter().take(MAX_READ_ATTEMPTS) {
        if let Some(icon) = read_candidate(root, best) {
            tracing::debug!(
                root = %root.display(),
                icon = %best.rel,
                kind = best.kind.label(),
                tier = ?best.tier,
                declared = best.declared,
                "space icon resolved"
            );
            return Some(icon);
        }
    }
    None
}

/// Everything the walk turned up, best-first: tiered, declared-icon-promoted and
/// mtime-ranked.
fn ranked_candidates(root: &Path) -> Vec<IconCandidate> {
    let Scanned {
        mut candidates,
        site_pages,
    } = collect_candidates(root);
    let declared = declared_icons(root, &site_pages);
    if !declared.is_empty() {
        // The page may name a file the walk never classified as icon-shaped
        // (`/brand/mark-2024.png`). Trust the markup and add it.
        for rel in &declared {
            if !candidates.iter().any(|c| c.rel.eq_ignore_ascii_case(rel))
                && let Some(candidate) = declared_candidate(root, rel)
            {
                candidates.push(candidate);
            }
        }
        space_icon::mark_declared(&mut candidates, &declared);
    }
    space_icon::rank_candidates(&mut candidates);
    candidates
}

/// A candidate for a file the space's own markup named. Skips the filename
/// heuristics entirely — the declaration is better evidence than any convention —
/// but still insists on a drawable format.
fn declared_candidate(root: &Path, rel: &str) -> Option<IconCandidate> {
    let path = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mime = space_icon_mime_for_ext(rel.rsplit_once('.')?.1)?;
    Some(IconCandidate {
        rel: rel.to_string(),
        kind: SpaceIconKind::Web,
        mime,
        depth: rel.matches('/').count(),
        name_rank: 5,
        tier: space_icon::IconTier::Strict,
        declared: true,
        mtime: mtime_secs(&meta),
        family_mtime: 0,
    })
}

/// The icons the space's own pages declare, as paths from the space root.
///
/// Reads at most one page (the shallowest entry point found) plus the manifest it
/// references, capped at [`space_icon::MAX_HTML_PROBE_BYTES`] each. This is the
/// only content read during a scan, and it is what makes "the favicon of the site
/// in this folder" a fact rather than a guess.
fn declared_icons(root: &Path, site_pages: &[(String, usize)]) -> Vec<String> {
    let Some((page_rel, _)) = site_pages
        .iter()
        .min_by_key(|(rel, depth)| (*depth, rel.clone()))
    else {
        return Vec::new();
    };
    let page_dir = page_rel
        .rsplit_once('/')
        .map(|(dir, _)| dir)
        .unwrap_or("")
        .to_string();
    let Some(html) = read_capped(&root.join(page_rel.replace('/', std::path::MAIN_SEPARATOR_STR)))
    else {
        return Vec::new();
    };

    let mut declared: Vec<String> = space_icon::html_declared_icons(&html)
        .iter()
        .filter_map(|href| space_icon::resolve_site_href(&page_dir, href))
        .collect();

    // A PWA often declares its real artwork only in the manifest.
    if let Some(manifest_rel) = space_icon::html_manifest_href(&html)
        .and_then(|href| space_icon::resolve_site_href(&page_dir, &href))
    {
        let manifest_dir = manifest_rel
            .rsplit_once('/')
            .map(|(dir, _)| dir)
            .unwrap_or("");
        if let Some(json) =
            read_capped(&root.join(manifest_rel.replace('/', std::path::MAIN_SEPARATOR_STR)))
        {
            declared.extend(
                space_icon::manifest_icon_srcs(&json)
                    .iter()
                    .filter_map(|src| space_icon::resolve_site_href(manifest_dir, src)),
            );
        }
    }
    declared
}

/// Read at most [`space_icon::MAX_HTML_PROBE_BYTES`] of a text file.
fn read_capped(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(space_icon::MAX_HTML_PROBE_BYTES as u64)
        .read_to_end(&mut buf)
        .ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Modification time in whole seconds since the epoch, 0 when unavailable.
fn mtime_secs(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_secs())
        .unwrap_or(0)
}

/// What one walk produced.
struct Scanned {
    candidates: Vec<IconCandidate>,
    /// Site entry points found, as (`/`-joined rel path, depth) — the pages whose
    /// `<link rel="icon">` is worth reading.
    site_pages: Vec<(String, usize)>,
}

/// Filenames that make the directory holding them a project in its own right.
/// At the space root this decides [`SpaceScan::root_is_project`]: with one of
/// these present the folder builds something, without them it is a drawer of
/// other people's projects.
fn is_project_manifest(name: &str) -> bool {
    matches!(
        name,
        "package.json"
            | "Cargo.toml"
            | "go.mod"
            | "pyproject.toml"
            | "setup.py"
            | "requirements.txt"
            | "Gemfile"
            | "pom.xml"
            | "build.gradle"
            | "build.gradle.kts"
            | "composer.json"
            | "pubspec.yaml"
            | "Package.swift"
            | "MODULE.bazel"
            | "WORKSPACE"
            | "Makefile"
            | "CMakeLists.txt"
            | "index.html"
    ) || name.ends_with(".xcodeproj")
        || name.ends_with(".xcworkspace")
}

/// Directories worth reaching before the budget runs out: where icons actually
/// live, plus the handful of container names that lead to them. A big monorepo
/// has hundreds of top-level directories, and taking them in plain order spends
/// the whole budget on the alphabet before it reaches `design/assets`.
fn is_promising_dir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".appiconset")
        || lower.ends_with(".iconset")
        || lower.ends_with(".xcassets")
        || lower.starts_with("mipmap")
        || matches!(
            lower.as_str(),
            "assets"
                | "icons"
                | "icon"
                | "img"
                | "images"
                | "public"
                | "static"
                | "www"
                | "web"
                | "site"
                | "brand"
                | "design"
                | "resources"
                | "res"
                | "media"
                | "app"
                | "apps"
                | "src"
                | "src-tauri"
                | "build"
                | "packages"
                | "frontend"
                | "client"
                | "ios"
                | "android"
                | "macos"
                | "desktop"
        )
}

/// Every icon-shaped file in a bounded walk of `root`.
///
/// Depth-first: each branch is followed down to the depth cap before its next
/// sibling, because the likeliest candidates sit at the bottom of a chain of
/// telling names (`apps/ios/App/Assets.xcassets/AppIcon.appiconset`), and a
/// branch that is chosen well finds them without spending the directory
/// budget on every sibling first. Two things choose well:
///
/// - directories that look like they hold icons are explored before anything
///   else, which is what lets a monorepo's `design/assets/icons.iconset` be
///   reached past hundreds of unrelated top-level directories;
/// - siblings are taken freshest-first, the same preference
///   [`space_icon::rank_candidates`] applies to the finds themselves: when the
///   budget cuts the walk short, what it gives up is the corners of the tree
///   nobody has touched. Without it the order was whatever the filesystem
///   enumerated, so a decompiled APK's launcher icon could be found — and end
///   the walk — before the iOS app icon of the project sitting beside it.
///
/// Root-level files are classified on the first visit, so a shallow mark is
/// never missed; which of several finds wins is decided by the ranking, not by
/// the order they were reached in.
fn collect_candidates(root: &Path) -> Scanned {
    let mut found: Vec<IconCandidate> = Vec::new();
    let mut site_pages: Vec<(String, usize)> = Vec::new();
    let space_name = root
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    // Settled from the root listing on the first iteration, before any file in it
    // is classified.
    let mut root_is_project = false;
    // Two stacks, each depth-first: directories that look like they hold icons,
    // and everything else. The first is drained completely before the second is
    // touched, and once a Strict find is in hand the second is abandoned — in a
    // monorepo it is thousands of directories, and with siblings taken
    // freshest-first the ones left unvisited are the stalest branches, which is
    // exactly what the ranking would have discarded anyway.
    // Entries are (absolute dir, `/`-joined path from root, depth of files in it).
    let mut promising: Vec<(PathBuf, String, usize)> = vec![(root.to_path_buf(), String::new(), 0)];
    let mut rest: Vec<(PathBuf, String, usize)> = Vec::new();
    let mut visited = 0usize;
    loop {
        let has_strict = found
            .iter()
            .any(|c: &IconCandidate| c.tier == space_icon::IconTier::Strict);
        let Some((dir, rel_prefix, depth)) = promising
            .pop()
            .or_else(|| if has_strict { None } else { rest.pop() })
        else {
            break;
        };
        if visited >= MAX_SCAN_DIRS {
            break;
        }
        visited += 1;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let dir_name = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        // At the root, `dir` is the space folder itself — classify its files as
        // root-level (the empty parent name), not as living in a folder that
        // happens to be called `public`.
        let parent_name = if depth == 0 { String::new() } else { dir_name };
        // Two passes over one listing: the root's files decide whether this space
        // is a project at all, and that verdict gates every classification.
        let entries: Vec<std::fs::DirEntry> = entries.flatten().take(MAX_DIR_ENTRIES).collect();
        if depth == 0 {
            root_is_project = entries.iter().any(|entry| {
                is_project_manifest(&entry.file_name().to_string_lossy())
                    || entry.file_name() == ".git"
            });
        }
        let scan = SpaceScan {
            name: &space_name,
            root_is_project,
        };
        // Subdirectories are held back until the whole listing is read, so they
        // can be enqueued freshest-first rather than in enumeration order.
        let mut children: Vec<(u64, String, String, PathBuf)> = Vec::new();
        for entry in entries {
            let name = entry.file_name().to_string_lossy().to_string();
            // `file_type` does not follow symlinks, so a link loop cannot
            // become an infinite walk.
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let rel = if rel_prefix.is_empty() {
                name.clone()
            } else {
                format!("{rel_prefix}/{name}")
            };
            if file_type.is_dir() {
                if depth < MAX_SCAN_DEPTH && !skip_dir(&name) {
                    let mtime = entry.metadata().ok().map(|m| mtime_secs(&m)).unwrap_or(0);
                    children.push((mtime, name, rel, entry.path()));
                }
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            if space_icon::is_site_entry(&name) {
                site_pages.push((rel.clone(), depth));
            }
            // The entry's metadata is a `stat` we would otherwise pay for later;
            // taking mtime here keeps the freshness ranking free.
            let mtime = entry.metadata().ok().map(|m| mtime_secs(&m)).unwrap_or(0);
            if let Some(candidate) =
                classify_icon_file(&scan, &parent_name, &name, &rel, depth, mtime)
            {
                found.push(candidate);
            }
        }
        // A directory's mtime moves when its contents are added, removed or
        // renamed, which is a good enough proxy for "someone is working in
        // here". Name order breaks the tie, so a folder written in one go
        // resolves the same way on every device.
        children.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        // Pushed stalest-first, so the freshest sibling is popped — and
        // followed all the way down — first.
        for (_, name, rel, path) in children.into_iter().rev() {
            let next = (path, rel, depth + 1);
            if is_promising_dir(&name) {
                promising.push(next);
            } else {
                rest.push(next);
            }
        }
    }
    Scanned {
        candidates: found,
        site_pages,
    }
}

/// Read one candidate's bytes and get them down to something worth sending.
///
/// A 1024px app-icon master is routinely a megabyte, and it is drawn at 16px, so
/// oversized rasters are downscaled rather than refused — refusing them is how
/// an app project ends up with a monogram despite having a perfectly good
/// icon. SVGs pass through untouched.
fn read_candidate(root: &Path, candidate: &IconCandidate) -> Option<SpaceIcon> {
    let path = root.join(candidate.rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() as usize > MAX_SPACE_ICON_SOURCE_BYTES {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let ext = candidate.rel.rsplit_once('.')?.1;
    let mime = space_icon_mime_for_ext(ext)?;
    let (mime, bytes) = if mime == "image/svg+xml" {
        // Vector: already small, and there is nothing to downscale.
        (mime.to_string(), bytes)
    } else {
        match shrink(&bytes) {
            Some(png) => ("image/png".to_string(), png),
            // Undecodable but within budget: send it as-is and let the viewer
            // try. Too big to send unshrunk: give the runner-up a turn.
            None => (mime.to_string(), bytes),
        }
    };
    if bytes.len() > MAX_SPACE_ICON_BYTES {
        return None;
    }
    Some(SpaceIcon {
        kind: candidate.kind,
        mime,
        base64: BASE64.encode(&bytes),
        rel_path: candidate.rel.clone(),
    })
}

/// Re-encode a raster icon at [`SPACE_ICON_MAX_EDGE`] as PNG. `None` when the
/// bytes will not decode, or when the image is already small enough that
/// re-encoding would only cost quality.
fn shrink(bytes: &[u8]) -> Option<Vec<u8>> {
    let decoded = image::load_from_memory(bytes).ok()?;
    let edge = decoded.width().max(decoded.height());
    if edge <= SPACE_ICON_MAX_EDGE && bytes.len() <= MAX_SPACE_ICON_BYTES {
        return None;
    }
    // `thumbnail` is the fast integer path and documents its aliasing; an icon is
    // small enough that the good filter costs nothing worth measuring.
    let scaled = decoded.resize(
        SPACE_ICON_MAX_EDGE,
        SPACE_ICON_MAX_EDGE,
        image::imageops::FilterType::Lanczos3,
    );
    let mut out = std::io::Cursor::new(Vec::new());
    scaled.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

pub fn handles(method: &str) -> bool {
    method == methods::GET_SPACE_ICON
}

pub fn forwardable(method: &str) -> bool {
    handles(method)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpaceIconParams {
    space_id: String,
    /// The viewer cannot draw SVG; render one to PNG first.
    #[serde(default)]
    raster: bool,
    /// The fingerprint the viewer already holds (see
    /// [`SpaceIconReply::fingerprint`]).
    #[serde(default)]
    known: Option<String>,
}

/// The engine's one resolver: `GetSpaceIcon`, [`revisit_chat_space`] and
/// [`resolve_local`] share its verdicts.
fn space_icons() -> &'static SpaceIcons {
    static ICONS: OnceLock<SpaceIcons> = OnceLock::new();
    ICONS.get_or_init(SpaceIcons::default)
}

/// Persist the engine's verdicts under `dir` (normally
/// `{data_dir}/space-icons`). The first call wins: one process has one store.
pub fn persist_under(dir: PathBuf) {
    let _ = space_icons().store.set(dir);
}

/// The icon for a folder on this device, for an in-process caller that reads
/// its own folders directly. Blocking: keep it off the reactor and the render
/// thread.
pub fn resolve_local(root: &Path) -> Option<SpaceIcon> {
    space_icons().resolve_blocking(root)
}

/// A session is starting in `chat_id`: when its project lives on this device
/// and the project's verdict is due a recheck, walk the folder again in the
/// background. Never blocks the dispatch it rides on.
pub fn revisit_chat_space(workspace: &WorkspaceHost, chat_id: &str) {
    let Ok(Some(chat)) = workspace.chat(chat_id) else {
        return;
    };
    let Some(space_id) = chat.space_id.as_deref() else {
        return;
    };
    let Ok(Some(space)) = workspace.space(space_id) else {
        return;
    };
    if space.device_id != workspace.device_id() {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        if space_icons().revisit(&space.path).await {
            tracing::debug!(space = %space.id, "space icon rechecked");
        }
    });
}

pub async fn handle_rpc(
    workspace: &WorkspaceHost,
    device_id: &str,
    method: &str,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    if !handles(method) {
        return Err(RpcError::UnknownMethod(method.to_string()));
    }
    let p: SpaceIconParams = parse_params(params)?;
    // The folder comes from the space row, never from the caller: this method
    // is relay-reachable, and honouring a client-supplied path would turn it
    // into "read me any image on that device".
    let space = workspace
        .space(&p.space_id)
        .map_err(|e| RpcError::Failed(e.to_string()))?
        .filter(|space| space.device_id == device_id)
        .ok_or_else(|| RpcError::Failed("unknown space".into()))?;
    let icon = space_icons().resolve(&space.path).await;
    let current = fingerprint(icon.as_ref());
    let unchanged = p.known.as_deref() == Some(current.as_str());
    RpcReply::value(&SpaceIconReply {
        space_id: p.space_id,
        icon: match icon {
            _ if unchanged => None,
            Some(icon) if p.raster => raster::drawable(icon),
            icon => icon,
        },
        fingerprint: Some(current),
        unchanged,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Backdate a file or directory by `days`.
    fn age(path: &Path, days: u64) {
        let stale = std::time::SystemTime::now() - Duration::from_secs(days * 86_400);
        std::fs::File::open(path)
            .unwrap()
            .set_modified(stale)
            .unwrap();
    }

    fn write(root: &Path, rel: &str, bytes: &[u8]) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn a_folder_with_no_icon_resolves_to_nothing() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "README.md", b"# hi");
        write(dir.path(), "src/main.rs", b"fn main() {}");
        assert!(scan(dir.path()).is_none());
    }

    #[test]
    fn web_projects_resolve_their_favicon_bytes() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "package.json", b"{}");
        write(dir.path(), "public/favicon.svg", b"<svg/>");
        let icon = scan(dir.path()).expect("favicon");
        assert_eq!(icon.kind, SpaceIconKind::Web);
        assert_eq!(icon.mime, "image/svg+xml");
        assert_eq!(icon.rel_path, "public/favicon.svg");
        assert_eq!(BASE64.decode(icon.base64).unwrap(), b"<svg/>");
    }

    #[test]
    fn xcode_app_icons_resolve_from_a_nested_project() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "apps/ios/App/Assets.xcassets/AppIcon.appiconset/Icon-1024.png",
            b"big",
        );
        write(
            dir.path(),
            "apps/ios/App/Assets.xcassets/AppIcon.appiconset/Icon-40.png",
            b"small",
        );
        let icon = scan(dir.path()).expect("app icon");
        assert_eq!(icon.kind, SpaceIconKind::Ios);
        // The largest master wins.
        assert_eq!(BASE64.decode(icon.base64).unwrap(), b"big");
    }

    #[test]
    fn android_launcher_icons_resolve() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "app/src/main/res/mipmap-xxxhdpi/ic_launcher.png",
            b"launcher",
        );
        let icon = scan(dir.path()).expect("launcher");
        assert_eq!(icon.kind, SpaceIconKind::Android);
    }

    #[test]
    fn desktop_packaging_icons_resolve() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "src-tauri/icons/icon.png", b"tauri");
        let icon = scan(dir.path()).expect("tauri icon");
        assert_eq!(icon.kind, SpaceIconKind::Desktop);
        assert_eq!(icon.rel_path, "src-tauri/icons/icon.png");
    }

    /// A root favicon is the project's mark even when a vendored example ships
    /// a fancier app icon.
    #[test]
    fn the_projects_own_mark_beats_a_nested_one() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "favicon.ico", b"root");
        write(
            dir.path(),
            "examples/demo/A.xcassets/AppIcon.appiconset/Icon-1024.png",
            b"nested",
        );
        let icon = scan(dir.path()).expect("root favicon");
        assert_eq!(icon.rel_path, "favicon.ico");
    }

    /// Dependency trees are full of other projects' icons.
    #[test]
    fn dependency_trees_are_never_scanned() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "node_modules/pkg/public/favicon.png", b"theirs");
        write(dir.path(), ".git/hooks/public/favicon.png", b"git");
        assert!(scan(dir.path()).is_none());
    }

    /// The common shape of a real app project: one 1024px master, megabytes on
    /// disk. It has to arrive, shrunk — refusing it is how an app with a
    /// perfectly good icon ends up showing a folder.
    #[test]
    fn a_megabyte_app_icon_master_arrives_downscaled() {
        let dir = tempfile::tempdir().unwrap();
        // Noise, so the PNG encoder cannot compress the size away.
        let master = image::RgbaImage::from_fn(1024, 1024, |x, y| {
            let v = ((x * 7919) ^ (y * 104_729)) as u8;
            image::Rgba([v, v.wrapping_mul(3), v.wrapping_add(97), 255])
        });
        let path = dir
            .path()
            .join("App/Assets.xcassets/AppIcon.appiconset/AppIcon.png");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        master.save(&path).unwrap();
        assert!(
            std::fs::metadata(&path).unwrap().len() as usize > MAX_SPACE_ICON_BYTES,
            "fixture must exceed the wire budget to be worth testing"
        );

        let icon = scan(dir.path()).expect("master icon");
        assert_eq!(icon.kind, SpaceIconKind::Ios);
        assert_eq!(icon.mime, "image/png");
        let bytes = BASE64.decode(&icon.base64).unwrap();
        assert!(
            bytes.len() <= MAX_SPACE_ICON_BYTES,
            "shipped {} bytes",
            bytes.len()
        );
        let shipped = image::load_from_memory(&bytes).expect("still a png");
        assert_eq!(shipped.width().max(shipped.height()), SPACE_ICON_MAX_EDGE);
    }

    /// A small icon is forwarded byte-for-byte: re-encoding it would only lose
    /// quality and drop the format the project chose.
    #[test]
    fn small_icons_are_sent_untouched() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "package.json", b"{}");
        let small = image::RgbaImage::from_pixel(64, 64, image::Rgba([10, 20, 30, 255]));
        let path = dir.path().join("public/favicon.png");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        small.save(&path).unwrap();
        let icon = scan(dir.path()).expect("favicon");
        assert_eq!(
            BASE64.decode(icon.base64).unwrap(),
            std::fs::read(&path).unwrap()
        );
    }

    #[test]
    fn oversized_icons_fall_back_to_the_runner_up() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "package.json", b"{}");
        write(
            dir.path(),
            "public/favicon.svg",
            &vec![b'x'; MAX_SPACE_ICON_BYTES + 1],
        );
        write(dir.path(), "public/favicon.png", b"small");
        let icon = scan(dir.path()).expect("runner-up");
        assert_eq!(icon.rel_path, "public/favicon.png");
    }

    /// A monorepo keeps its packaging icon a few levels down among hundreds of
    /// unrelated top-level directories. Plain breadth-first order spends the
    /// whole directory budget before reaching it; icon-shaped directories have to
    /// jump the queue. This is the `everysphere` case.
    #[test]
    fn a_monorepos_icon_set_is_reached_past_the_directory_budget() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "Cargo.toml", b"[workspace]");
        // Far more noise than the budget allows, so the pick can only come from
        // prioritised traversal rather than from exhausting the tree.
        for ix in 0..(MAX_SCAN_DIRS + 200) {
            write(dir.path(), &format!("crate{ix:04}/src/lib.rs"), b"");
        }
        write(
            dir.path(),
            "design/assets/icons.iconset/icon_512x512@2x.png",
            b"the real mark",
        );
        write(
            dir.path(),
            "design/assets/icon.png",
            b"a stray design asset",
        );

        let icon = scan(dir.path()).expect("found past the noise");
        assert_eq!(
            icon.rel_path, "design/assets/icons.iconset/icon_512x512@2x.png",
            "the icon set is the project's mark, not the loose asset beside it"
        );
    }

    /// Between two equally plausible icon sets, the one that was updated most
    /// recently is the current branding.
    #[test]
    fn the_recently_updated_icon_set_wins() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "package.json", b"{}");
        write(dir.path(), "public/favicon.png", b"last year's");
        write(dir.path(), "static/favicon.png", b"this week's");
        // mtime resolution is coarse, and both were just written — age one by a
        // fortnight so the comparison is about freshness, not about ordering.
        age(&dir.path().join("public/favicon.png"), 14);

        let icon = scan(dir.path()).expect("favicon");
        assert_eq!(icon.rel_path, "static/favicon.png");
        assert_eq!(BASE64.decode(icon.base64).unwrap(), b"this week's");
    }

    /// Two branches, each holding an unmistakable app icon, and a budget that
    /// only stretches to one of them: the branch someone has been working in is
    /// explored first. This is the `NormCrack` shape — a decompiled APK sitting
    /// beside the iOS companion app, its launcher icon just as Strict as the
    /// app-icon set and reached first by enumeration order alone.
    #[test]
    fn the_recently_worked_branch_is_explored_first() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "README.md", b"# NormCrack");
        write(
            dir.path(),
            "apk/jadx-out/resources/res/mipmap-xxxhdpi/ic_launcher.png",
            b"someone else's app",
        );
        write(
            dir.path(),
            "companion-ios/App/Resources/Assets.xcassets/AppIcon.appiconset/Icon-1024.png",
            b"ours",
        );
        // Writing the tree stamped every directory with now; age the branch that
        // has not been opened in a month.
        age(&dir.path().join("apk"), 30);

        let icon = scan(dir.path()).expect("app icon");
        assert_eq!(icon.kind, SpaceIconKind::Ios);
        assert_eq!(
            icon.rel_path,
            "companion-ios/App/Resources/Assets.xcassets/AppIcon.appiconset/Icon-1024.png"
        );
    }

    /// Nothing below the depth cap is reachable — the walk must stay bounded on
    /// a deep tree rather than eventually finding the file.
    #[test]
    fn the_walk_stops_at_the_depth_cap() {
        let dir = tempfile::tempdir().unwrap();
        let deep = (0..MAX_SCAN_DEPTH + 2)
            .map(|ix| format!("d{ix}"))
            .collect::<Vec<_>>()
            .join("/");
        write(dir.path(), &format!("{deep}/favicon.png"), b"too deep");
        assert!(scan(dir.path()).is_none());
    }

    #[tokio::test]
    async fn verdicts_are_cached_including_the_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let icons = SpaceIcons::new();
        let path = dir.path().to_string_lossy().to_string();
        assert!(icons.resolve(&path).await.is_none());

        // The cached "nothing here" stands even after an icon appears.
        write(dir.path(), "favicon.png", b"new");
        assert!(icons.resolve(&path).await.is_none());

        icons.clear();
        assert!(icons.resolve(&path).await.is_some());
    }

    #[test]
    fn blocking_resolves_share_the_cached_verdict() {
        let dir = tempfile::tempdir().unwrap();
        let icons = SpaceIcons::default();
        assert!(icons.resolve_blocking(dir.path()).is_none());

        write(dir.path(), "favicon.png", b"new");
        assert!(icons.resolve_blocking(dir.path()).is_none());

        icons.clear();
        assert!(icons.resolve_blocking(dir.path()).is_some());
    }

    /// A project is walked once: a later resolver (the engine after a restart)
    /// reads the stored verdict instead of walking again.
    #[tokio::test]
    async fn verdicts_persist_across_resolvers() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let project = dir.path().join("site");
        write(&project, "favicon.png", b"first");
        let path = project.to_string_lossy().to_string();

        let first = SpaceIcons::with_store(store.clone());
        assert_eq!(first.resolve(&path).await.unwrap().rel_path, "favicon.png");

        // Without the store this would be found on a fresh walk.
        write(&project, "favicon.svg", b"<svg/>");
        let restarted = SpaceIcons::with_store(store.clone());
        assert_eq!(
            restarted.resolve(&path).await.unwrap().rel_path,
            "favicon.png",
            "the stored verdict stands"
        );

        // "Nothing here" is a verdict too.
        let plain = dir.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let plain_path = plain.to_string_lossy().to_string();
        assert!(first.resolve(&plain_path).await.is_none());
        write(&plain, "favicon.png", b"late");
        assert!(
            SpaceIcons::with_store(store)
                .resolve(&plain_path)
                .await
                .is_none()
        );
    }

    /// A new session revisits a project only once its verdict is due, and a
    /// better candidate found then replaces the stored one.
    #[tokio::test]
    async fn revisits_rewalk_only_stale_verdicts() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let project = dir.path().join("app");
        write(&project, "package.json", b"{}");
        write(&project, "public/logo.png", b"loose");
        let path = project.to_string_lossy().to_string();

        let icons = SpaceIcons::with_store(store.clone());
        assert_eq!(
            icons.resolve(&path).await.unwrap().rel_path,
            "public/logo.png"
        );
        write(&project, "favicon.svg", b"<svg/>");

        assert!(
            !icons.revisit(&path).await,
            "a fresh verdict is not walked again"
        );
        assert_eq!(
            icons.resolve(&path).await.unwrap().rel_path,
            "public/logo.png"
        );

        // Age the verdict past the interval.
        let stale = now_secs() - RECHECK_INTERVAL.as_secs() - 60;
        lock(&icons.cache).get_mut(&project).unwrap().checked_at = stale;
        assert!(icons.revisit(&path).await);
        assert_eq!(icons.resolve(&path).await.unwrap().rel_path, "favicon.svg");
        assert_eq!(
            SpaceIcons::with_store(store)
                .resolve(&path)
                .await
                .unwrap()
                .rel_path,
            "favicon.svg",
            "the better candidate is what is stored"
        );
    }

    /// A project nobody has drawn yet is walked by its first session.
    #[tokio::test]
    async fn a_revisit_walks_a_project_with_no_verdict() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "favicon.png", b"mark");
        let icons = SpaceIcons::new();
        let path = dir.path().to_string_lossy().to_string();
        assert!(icons.revisit(&path).await);
        assert!(icons.verdict(dir.path()).unwrap().icon.is_some());
    }

    #[test]
    fn fingerprints_follow_the_picked_file_and_its_bytes() {
        let icon = |rel: &str, bytes: &[u8]| SpaceIcon {
            kind: SpaceIconKind::Web,
            mime: "image/png".into(),
            base64: BASE64.encode(bytes),
            rel_path: rel.into(),
        };
        let a = fingerprint(Some(&icon("favicon.png", b"a")));
        assert_eq!(a, fingerprint(Some(&icon("favicon.png", b"a"))));
        assert_ne!(a, fingerprint(Some(&icon("favicon.png", b"b"))));
        assert_ne!(a, fingerprint(Some(&icon("public/favicon.png", b"a"))));
        assert_eq!(fingerprint(None), "none");
    }

    #[tokio::test]
    async fn a_missing_folder_is_not_an_error() {
        let icons = SpaceIcons::new();
        assert!(icons.resolve("/nope/not/here").await.is_none());
    }
}
