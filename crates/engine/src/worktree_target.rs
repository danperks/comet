//! Each worker worktree's own `target/`: seeded from the repository's shared
//! build cache when the worktree is created, deleted when the work in it
//! closes.
//!
//! Concurrent cargo processes must not share one target directory (cargo
//! keys workspace crates by path hash, so two worktrees overwrite each
//! other's artifacts), yet a cold `target/` per worktree costs 10–40 GB and a
//! full dependency compile, with endpoint security scanning every file
//! written. On APFS a directory `clonefile(2)` of the shared cache gives each
//! worktree a private, copy-on-write `target/` for free: no extra disk until
//! files diverge, one syscall instead of one scanned copy per file.
//!
//! When the task that used a worktree is done or cancelled, or its worker
//! chat is archived, and no other live chat works in that worktree, its build
//! caches ([`CACHE_DIRS`], at the root and up to two folders down) are removed
//! on a low-priority thread. The worktree, its branch and its git state stay,
//! so the commit can still be cherry-picked. Removal only ever touches real
//! directories inside `<worktrees root>/<repo>/<name>` of a linked worktree;
//! symlinks are never followed.
//!
//! A day after its last chat was archived, a clean checkout itself goes
//! ([`prune_worktree`]): `git worktree remove` without `--force`, so anything
//! uncommitted keeps it, and its `zeron/*` branch only when the branch holds
//! no commit the main checkout lacks. A worktree whose repository forgot it
//! (its `gitdir:` is gone) is deleted outright.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Utc};

/// Worktrees whose chats are all archived for this long lose their build
/// caches in the sweep.
pub(crate) const SWEEP_AFTER: chrono::Duration = chrono::Duration::days(3);
/// Worktrees whose chats are all archived for this long are removed when
/// clean.
pub(crate) const PRUNE_AFTER: chrono::Duration = chrono::Duration::hours(24);
/// A worktree whose `gitdir:` is missing is left alone this long after it
/// last changed: `git worktree add` writes the folder before the gitdir.
const DETACHED_AFTER: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Build output and dependency folders, rebuilt by the next build.
const CACHE_DIRS: &[&str] = &["target", "node_modules", ".next", ".turbo", ".venv"];
/// How many folders below the worktree root caches are looked for in
/// (`apps/web/node_modules` is two down).
const CACHE_DEPTH: usize = 2;
/// A removed worktree in flight, beside it under `<root>/<repo>/`.
const PRUNE_TRASH_PREFIX: &str = ".prune-trash-";

/// Remote branches whose history also counts as merged when pruning.
const REMOTE_DEFAULT_REFS: &[&str] = &[
    "refs/remotes/origin/HEAD",
    "refs/remotes/origin/main",
    "refs/remotes/origin/master",
];
/// Git flags for every call here: housekeeping must not set off a repack.
const NO_AUTO_GC: [&str; 4] = crate::repos::NO_AUTO_GC;

/// A leftover of an interrupted removal, inside the worktree.
const TRASH_PREFIX: &str = ".target-trash-";
/// A clone in progress, inside the worktree; renamed to `target` when done.
const SEED_PREFIX: &str = ".target-seed-";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Seed {
    Cloned,
    Skipped(String),
}

/// Seed `<worktree>/target` from the shared cache in the background. Never
/// delays the caller; logs the outcome.
pub(crate) fn seed_in_background(worktree: &Path) {
    let worktree = worktree.to_path_buf();
    let path = worktree.clone();
    let spawned = low_priority_thread("worktree-target-seed", move || {
        let worktree = path;
        match seed(&crate::worker_build::targets_root(), &worktree) {
            Seed::Cloned => {
                tracing::info!(worktree = %worktree.display(), "target seeded from the shared build cache")
            }
            Seed::Skipped(why) => {
                tracing::info!(worktree = %worktree.display(), why, "target not seeded")
            }
        }
    });
    if let Err(err) = spawned {
        tracing::warn!(worktree = %worktree.display(), error = %err, "could not start target seeding");
    }
}

/// Decide and clone: a Rust project in a linked worktree, a cache for its
/// repository, no `target` yet.
pub(crate) fn seed(targets_root: &Path, worktree: &Path) -> Seed {
    let Some(cache) = crate::worker_build::shared_target(targets_root, worktree) else {
        return Seed::Skipped("not a Rust project in a linked worktree".into());
    };
    seed_from(&cache, worktree)
}

/// Clone `cache` to `<worktree>/target` when neither side rules it out.
pub(crate) fn seed_from(cache: &Path, worktree: &Path) -> Seed {
    if !cache.is_dir() {
        return Seed::Skipped(format!("no shared build cache at {}", cache.display()));
    }
    let target = worktree.join("target");
    if target.symlink_metadata().is_ok() {
        return Seed::Skipped("target already exists".into());
    }
    // Clone beside the final name, then rename: a directory clone is not
    // atomic, and a build may have started in the meantime.
    let staging = worktree.join(format!("{SEED_PREFIX}{}", std::process::id()));
    // No file-by-file fallback here: a cold build is cheaper than writing
    // tens of thousands of files past endpoint security.
    if let Err(err) = crate::clone_tree::clone(cache, &staging) {
        let _ = std::fs::remove_dir_all(&staging);
        return Seed::Skipped(format!("clone failed: {err}"));
    }
    match std::fs::rename(&staging, &target) {
        Ok(()) => Seed::Cloned,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&staging);
            Seed::Skipped(format!("target appeared during the clone: {err}"))
        }
    }
}

// ── cleanup ─────────────────────────────────────────────────────────────────

/// The worktree `<root>/<repo>/<name>` that `cwd` is in, if any.
pub(crate) fn worktree_of(root: &Path, cwd: &Path) -> Option<PathBuf> {
    let rel = cwd.strip_prefix(root).ok()?;
    let mut parts = rel.components();
    let repo = parts.next()?;
    let name = parts.next()?;
    if !matches!(repo, std::path::Component::Normal(_))
        || !matches!(name, std::path::Component::Normal(_))
    {
        return None;
    }
    Some(root.join(repo).join(name))
}

/// Worktrees freed by the chats in `closing`: each one some closing chat on
/// `device_id` works in, that no other live chat on the device works in.
pub(crate) fn released_worktrees(
    root: &Path,
    device_id: &str,
    chats: &[zeron_proto::Chat],
    closing: &HashSet<String>,
) -> Vec<PathBuf> {
    let local = |chat: &&zeron_proto::Chat| chat.device_id == device_id;
    let in_use: HashSet<PathBuf> = chats
        .iter()
        .filter(local)
        .filter(|chat| !chat.archived && !closing.contains(&chat.id))
        .filter_map(|chat| worktree_of(root, Path::new(chat.cwd.as_deref()?)))
        .collect();
    let mut released: Vec<PathBuf> = chats
        .iter()
        .filter(local)
        .filter(|chat| closing.contains(&chat.id))
        .filter_map(|chat| worktree_of(root, Path::new(chat.cwd.as_deref()?)))
        .filter(|worktree| !in_use.contains(worktree))
        .collect();
    released.sort();
    released.dedup();
    released
}

/// How the chats on one device have used one worktree.
#[derive(Default)]
struct Usage {
    live: bool,
    /// The newest activity of any chat in it; `None` when no chat used it.
    newest: Option<DateTime<Utc>>,
}

fn usage(root: &Path, worktree: &Path, device_id: &str, chats: &[zeron_proto::Chat]) -> Usage {
    let mut usage = Usage::default();
    for chat in chats.iter().filter(|chat| chat.device_id == device_id) {
        let Some(cwd) = chat.cwd.as_deref() else {
            continue;
        };
        if worktree_of(root, Path::new(cwd)).as_deref() != Some(worktree) {
            continue;
        }
        usage.live |= !chat.archived;
        let touched = chat.last_message_at.unwrap_or(chat.created_at);
        usage.newest = Some(usage.newest.map_or(touched, |n| n.max(touched)));
    }
    usage
}

/// Worktrees under `root` holding a build cache whose chats on `device_id`
/// are all archived, the newest of them older than [`SWEEP_AFTER`]. Worktrees
/// no chat has used are left alone: they may be the user's own.
pub(crate) fn stale_worktrees(
    root: &Path,
    device_id: &str,
    chats: &[zeron_proto::Chat],
    now: DateTime<Utc>,
) -> Vec<PathBuf> {
    let mut stale = Vec::new();
    for repo in read_dirs(root) {
        for worktree in read_dirs(&repo) {
            if cache_dirs(&worktree).is_empty() {
                continue;
            }
            let usage = usage(root, &worktree, device_id, chats);
            if let Some(newest) = usage.newest
                && !usage.live
                && now - newest >= SWEEP_AFTER
            {
                stale.push(worktree);
            }
        }
    }
    stale.sort();
    stale
}

/// Worktrees under `root` to remove: no live chat on `device_id` works in
/// them, none is `protected` (an open task's), and either their repository
/// forgot them (the `gitdir:` their `.git` names is gone, and the folder is
/// over an hour old) or chats used them and the newest went quiet
/// [`PRUNE_AFTER`] ago. Worktrees no chat has used are left alone.
pub(crate) fn prunable_worktrees(
    root: &Path,
    device_id: &str,
    chats: &[zeron_proto::Chat],
    protected: &HashSet<PathBuf>,
    now: DateTime<Utc>,
) -> Vec<PathBuf> {
    let mut prunable = Vec::new();
    for repo in read_dirs(root) {
        for worktree in read_dirs(&repo) {
            if protected.contains(&worktree) || is_symlink(&worktree) {
                continue;
            }
            let usage = usage(root, &worktree, device_id, chats);
            if usage.live {
                continue;
            }
            let detached = matches!(linked_gitdir(&worktree), Some(gitdir) if forgotten(&gitdir))
                && older_than(&worktree, DETACHED_AFTER);
            let long_archived = usage
                .newest
                .is_some_and(|newest| now - newest >= PRUNE_AFTER);
            if detached || long_archived {
                prunable.push(worktree);
            }
        }
    }
    prunable.sort();
    prunable
}

/// Removed worktrees an interrupted prune left under `<root>/<repo>/`.
pub(crate) fn prune_leftovers(root: &Path) -> Vec<PathBuf> {
    read_dirs(root)
        .iter()
        .flat_map(|repo| read_dirs(repo))
        .filter(|path| {
            !is_symlink(path)
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(PRUNE_TRASH_PREFIX))
        })
        .collect()
}

fn is_symlink(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink())
}

fn older_than(path: &Path, age: std::time::Duration) -> bool {
    path.symlink_metadata()
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|elapsed| elapsed >= age)
}

/// The `gitdir:` a linked worktree's `.git` file names, resolved against the
/// worktree. `None` when `.git` is not a regular file or names nothing.
fn linked_gitdir(worktree: &Path) -> Option<PathBuf> {
    let dot_git = worktree.join(".git");
    if !dot_git.symlink_metadata().ok()?.file_type().is_file() {
        return None;
    }
    let text = std::fs::read_to_string(dot_git).ok()?;
    let target = text
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))?
        .trim();
    (!target.is_empty()).then(|| worktree.join(target))
}

/// The repository no longer knows this worktree: its gitdir is gone, but
/// enough of the path exists that the volume holding it is mounted.
fn forgotten(gitdir: &Path) -> bool {
    if gitdir.symlink_metadata().is_ok() {
        return false;
    }
    let Some(existing) = gitdir
        .ancestors()
        .find(|dir| dir.symlink_metadata().is_ok())
    else {
        return false;
    };
    // Only the filesystem root or the mount folder left: an unplugged drive.
    existing.parent().is_some() && existing != Path::new("/Volumes")
}

fn read_dirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

/// Worktrees with removal or pruning running now: one job per worktree.
static IN_FLIGHT: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

fn claim(path: &Path) -> bool {
    IN_FLIGHT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(HashSet::new)
        .insert(path.to_path_buf())
}

fn release(path: &Path) {
    if let Some(set) = IN_FLIGHT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        set.remove(path);
    }
}

/// Remove the worktree's build caches on a low-priority thread. Idempotent:
/// a worktree without any, or one already being worked on, is left alone.
pub(crate) fn delete_in_background(root: &Path, worktree: &Path) {
    if !claim(worktree) {
        return;
    }
    let root = root.to_path_buf();
    let worktree = worktree.to_path_buf();
    let path = worktree.clone();
    let spawned = low_priority_thread("worktree-target-delete", move || {
        let worktree = path;
        let started = std::time::Instant::now();
        match delete_target(&root, &worktree) {
            Ok(true) => tracing::info!(
                worktree = %worktree.display(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "worktree build caches removed"
            ),
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(worktree = %worktree.display(), error = %err, "worktree build caches not all removed")
            }
        }
        release(&worktree);
    });
    if let Err(err) = spawned {
        release(&worktree);
        tracing::warn!(worktree = %worktree.display(), error = %err, "could not start target removal");
    }
}

/// Remove the worktree's build caches: each real directory named in
/// [`CACHE_DIRS`] at its root or up to [`CACHE_DEPTH`] folders below, and
/// leftovers of earlier removals and seeds. `Ok(true)` when something was
/// removed. Refuses anything that is not a linked worktree directly under
/// `<root>/<repo>/`, and a root `target` that is not a directory; symlinks
/// elsewhere are skipped, never followed.
pub(crate) fn delete_target(root: &Path, worktree: &Path) -> Result<bool, String> {
    guard_worktree(root, worktree)?;
    let mut removed = false;
    let mut failed = None;
    match worktree.join("target").symlink_metadata() {
        Ok(meta) if !meta.file_type().is_dir() => {
            failed = Some("target is not a directory".to_owned());
        }
        Ok(_) | Err(_) => {}
    }
    for cache in cache_dirs(worktree) {
        // Rename first: a build starting now gets a fresh folder, and a
        // second removal finds nothing to do.
        let trash = worktree.join(format!("{TRASH_PREFIX}{}", trash_suffix()));
        let outcome = std::fs::rename(&cache, &trash)
            .map_err(|err| format!("rename {}: {err}", cache.display()))
            .and_then(|()| {
                std::fs::remove_dir_all(&trash)
                    .map_err(|err| format!("remove {}: {err}", trash.display()))
            });
        match outcome {
            Ok(()) => removed = true,
            Err(err) => {
                failed.get_or_insert(err);
            }
        }
    }
    for leftover in children(worktree) {
        let name = leftover
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.starts_with(TRASH_PREFIX) || name.starts_with(SEED_PREFIX) {
            match std::fs::remove_dir_all(&leftover) {
                Ok(()) => removed = true,
                Err(err) => {
                    failed.get_or_insert(format!("remove {}: {err}", leftover.display()));
                }
            }
        }
    }
    match failed {
        Some(err) => Err(err),
        None => Ok(removed),
    }
}

/// The cache directories under `worktree`, outermost first. Only real
/// directories are listed or descended into; `.git` and the caches
/// themselves are not descended into.
fn cache_dirs(worktree: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut level = vec![worktree.to_path_buf()];
    for depth in 0..=CACHE_DEPTH {
        let mut next = Vec::new();
        for dir in &level {
            for child in children(dir) {
                let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if CACHE_DIRS.contains(&name) {
                    if depth == 0 || name != "target" || is_cargo_target(&child) {
                        found.push(child);
                    }
                } else if depth < CACHE_DEPTH
                    && name != ".git"
                    && !name.starts_with(TRASH_PREFIX)
                    && !name.starts_with(SEED_PREFIX)
                {
                    next.push(child);
                }
            }
        }
        level = next;
    }
    found
}

/// A nested `target` is only taken for Cargo's: a source folder can share
/// the name.
fn is_cargo_target(dir: &Path) -> bool {
    dir.join("CACHEDIR.TAG").is_file()
        || dir
            .parent()
            .is_some_and(|parent| parent.join("Cargo.toml").is_file())
}

/// Real directories directly in `dir` (symlinks excluded).
fn children(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default()
}

fn trash_suffix() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        Utc::now().timestamp_nanos_opt().unwrap_or_default(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// `worktree` must be `<root>/<repo>/<name>` (by canonical path too, so a
/// symlink cannot point elsewhere) and a linked worktree: its `.git` is a
/// regular file, where a primary checkout's is a directory.
fn guard_worktree(root: &Path, worktree: &Path) -> Result<(), String> {
    let real = guard_under_root(root, worktree)?;
    let is_file = real
        .join(".git")
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_file());
    if !is_file {
        return Err(format!("{} is not a linked worktree", worktree.display()));
    }
    Ok(())
}

/// `worktree` is `<root>/<repo>/<name>`, by its path and its canonical path.
/// Returns the canonical path.
fn guard_under_root(root: &Path, worktree: &Path) -> Result<PathBuf, String> {
    if worktree_of(root, worktree).as_deref() != Some(worktree) {
        return Err(format!(
            "{} is not a worktree under {}",
            worktree.display(),
            root.display()
        ));
    }
    let real_root = std::fs::canonicalize(root).map_err(|err| format!("worktrees root: {err}"))?;
    let real = std::fs::canonicalize(worktree).map_err(|err| format!("worktree: {err}"))?;
    if worktree_of(&real_root, &real).as_deref() != Some(real.as_path()) {
        return Err(format!(
            "{} resolves outside {}",
            worktree.display(),
            real_root.display()
        ));
    }
    Ok(real)
}

// ── pruning ─────────────────────────────────────────────────────────────────

/// Prune `worktrees` one after another on a low-priority thread, then clear
/// `leftovers` of earlier prunes. A worktree already being worked on is
/// skipped.
pub(crate) fn prune_in_background(root: &Path, worktrees: Vec<PathBuf>, leftovers: Vec<PathBuf>) {
    if worktrees.is_empty() && leftovers.is_empty() {
        return;
    }
    let root = root.to_path_buf();
    let spawned = low_priority_thread("worktree-prune", move || {
        for worktree in worktrees {
            if !claim(&worktree) {
                continue;
            }
            let started = std::time::Instant::now();
            match prune_worktree(&root, &worktree) {
                Ok(true) => tracing::info!(
                    worktree = %worktree.display(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "worktree pruned"
                ),
                Ok(false) => {
                    tracing::info!(worktree = %worktree.display(), "worktree kept: uncommitted changes")
                }
                Err(err) => {
                    tracing::warn!(worktree = %worktree.display(), error = %err, "worktree not pruned")
                }
            }
            release(&worktree);
        }
        for leftover in leftovers {
            if guard_under_root(&root, &leftover).is_ok()
                && let Err(err) = std::fs::remove_dir_all(&leftover)
            {
                tracing::warn!(path = %leftover.display(), error = %err, "prune leftover not removed");
            }
        }
    });
    if let Err(err) = spawned {
        tracing::warn!(error = %err, "could not start worktree pruning");
    }
}

/// Remove the worktree `<root>/<repo>/<name>`. One its repository forgot is
/// deleted outright. A linked one loses its caches, then is removed with
/// `git worktree remove` (no `--force`) only when `git status` shows nothing
/// uncommitted or untracked; `Ok(false)` when it was kept for that. Its
/// `zeron/*` branch is deleted too when the main checkout's `HEAD` or the
/// remote's default branch ([`REMOTE_DEFAULT_REFS`]) already contains it; a
/// branch with commits of its own stays.
pub(crate) fn prune_worktree(root: &Path, worktree: &Path) -> Result<bool, String> {
    if is_symlink(worktree) {
        return Err(format!("{} is a symlink", worktree.display()));
    }
    let real = guard_under_root(root, worktree)?;
    let gitdir = linked_gitdir(&real)
        .ok_or_else(|| format!("{} is not a linked worktree", worktree.display()))?;
    if forgotten(&gitdir) {
        let repo = real.parent().ok_or("worktree has no parent")?;
        let trash = repo.join(format!("{PRUNE_TRASH_PREFIX}{}", trash_suffix()));
        std::fs::rename(&real, &trash).map_err(|err| format!("rename worktree: {err}"))?;
        std::fs::remove_dir_all(&trash)
            .map_err(|err| format!("remove {}: {err}", trash.display()))?;
        return Ok(true);
    }
    guard_worktree(root, worktree)?;
    let common = gitdir
        .parent()
        .filter(|parent| parent.file_name().is_some_and(|n| n == "worktrees"))
        .and_then(Path::parent)
        .filter(|common| common.is_dir())
        .ok_or_else(|| format!("{} is not under a repository's worktrees", gitdir.display()))?;
    let common_arg = format!("--git-dir={}", common.display());

    delete_target(root, worktree)?;
    let status = git(
        Some(&real),
        &["status", "--porcelain=v1", "--untracked-files=normal"],
    )?;
    if !status.status.success() || !status.stdout.is_empty() {
        return Ok(false);
    }
    let branch = git(Some(&real), &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .filter(|out| out.status.success())
        .map(|out| stdout(&out));
    let branch_sha = git_ok(Some(&real), &["rev-parse", "HEAD"])?;
    let main_head = git_ok(None, &[&common_arg, "rev-parse", "HEAD"])?;

    let worktree_arg = real.to_string_lossy();
    git_ok(None, &[&common_arg, "worktree", "remove", &worktree_arg])?;
    git_ok(None, &[&common_arg, "worktree", "prune"])?;

    if let Some(branch) = branch.filter(|b| b.starts_with("zeron/")) {
        // A local `main` far behind its remote never contains branches
        // merged upstream, so the remote's default branch counts too.
        let remote_defaults = REMOTE_DEFAULT_REFS.iter().filter_map(|reference| {
            git(
                None,
                &[&common_arg, "rev-parse", "--verify", "--quiet", reference],
            )
            .ok()
            .filter(|out| out.status.success())
            .map(|out| stdout(&out))
        });
        let merged = std::iter::once(main_head)
            .chain(remote_defaults)
            .any(|tip| {
                branch_sha == tip
                    || git(
                        None,
                        &[
                            &common_arg,
                            "merge-base",
                            "--is-ancestor",
                            &branch_sha,
                            &tip,
                        ],
                    )
                    .is_ok_and(|out| out.status.success())
            });
        if merged {
            let reference = format!("refs/heads/{branch}");
            if let Err(err) = git_ok(
                None,
                &[&common_arg, "update-ref", "-d", &reference, &branch_sha],
            ) {
                tracing::warn!(branch, error = %err, "merged worktree branch not deleted");
            }
        }
    }
    Ok(true)
}

fn git(cwd: Option<&Path>, args: &[&str]) -> Result<std::process::Output, String> {
    let mut cmd = Command::new("git");
    if let Some(cwd) = cwd {
        cmd.arg("-C").arg(cwd);
    }
    cmd.args(NO_AUTO_GC)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(std::process::Stdio::null());
    cmd.output()
        .map_err(|err| format!("git {}: {err}", args.join(" ")))
}

/// `git`, failing on a non-zero exit; trimmed stdout.
fn git_ok(cwd: Option<&Path>, args: &[&str]) -> Result<String, String> {
    let out = git(cwd, args)?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(stdout(&out))
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn low_priority_thread(
    name: &str,
    work: impl FnOnce() + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            lower_thread_priority();
            work();
        })
}

/// Disk-heavy housekeeping yields to the user's builds and the scanners
/// they wake.
fn lower_thread_priority() {
    #[cfg(target_os = "macos")]
    // SAFETY: plain syscall on the calling thread; a failure is harmless.
    unsafe {
        libc::setpriority(libc::PRIO_DARWIN_THREAD as _, 0, libc::PRIO_DARWIN_BG);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: adjusts the calling thread's nice value only.
    unsafe {
        libc::nice(10);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(id: &str, device: &str, cwd: Option<&Path>, archived: bool) -> zeron_proto::Chat {
        zeron_proto::Chat {
            id: id.into(),
            device_id: device.into(),
            title: None,
            archived,
            cwd: cwd.map(|p| p.to_string_lossy().into_owned()),
            branch: None,
            checkout_id: None,
            source_context: None,
            config: None,
            next_config: None,
            last_message_preview: None,
            last_message_author: None,
            last_message_at: None,
            created_at: Utc::now(),
            harness_session_id: None,
            harness_session_cwd: None,
            harness_session_harness: None,
            space_id: None,
            last_seen_at: None,
            room_gen: None,
            parent_chat_id: None,
            child_kind: None,
            sleep: None,
            ..Default::default()
        }
    }

    /// `<tmp>/worktrees/Zeron/<name>` as a linked worktree of `<tmp>/Zeron`.
    fn linked_worktree(tmp: &Path, name: &str, rust: bool) -> (PathBuf, PathBuf) {
        let root = tmp.join("worktrees");
        let main = tmp.join("Zeron");
        std::fs::create_dir_all(main.join(".git/worktrees").join(name)).unwrap();
        let worktree = root.join("Zeron").join(name);
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!(
                "gitdir: {}\n",
                main.join(".git/worktrees").join(name).display()
            ),
        )
        .unwrap();
        if rust {
            std::fs::write(worktree.join("Cargo.toml"), "[workspace]\n").unwrap();
        }
        (root, worktree)
    }

    fn cache_for(targets_root: &Path, worktree: &Path) -> PathBuf {
        let cache = crate::worker_build::shared_target(targets_root, worktree).unwrap();
        std::fs::create_dir_all(cache.join("debug/deps")).unwrap();
        std::fs::write(cache.join("debug/deps/libserde.rlib"), b"rlib bytes").unwrap();
        std::fs::write(
            cache.join("CACHEDIR.TAG"),
            b"Signature: 8a477f597d28d172789f06886806bc55",
        )
        .unwrap();
        cache
    }

    #[test]
    fn worktree_seed_clones_the_cache_when_one_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let targets = tmp.path().join("cargo-target");
        let (_, worktree) = linked_worktree(tmp.path(), "quiet-fox", true);
        let cache = cache_for(&targets, &worktree);

        let outcome = seed(&targets, &worktree);
        if cfg!(target_os = "macos") {
            assert_eq!(outcome, Seed::Cloned);
            let cloned = worktree.join("target/debug/deps/libserde.rlib");
            assert_eq!(std::fs::read(&cloned).unwrap(), b"rlib bytes");
            // A clone, not a link: writes stay private to each side.
            std::fs::write(&cloned, b"changed here").unwrap();
            assert_eq!(
                std::fs::read(cache.join("debug/deps/libserde.rlib")).unwrap(),
                b"rlib bytes"
            );
        } else {
            assert!(matches!(outcome, Seed::Skipped(why) if why.contains("clone failed")));
            assert!(!worktree.join("target").exists());
        }
        assert!(!std::fs::read_dir(&worktree).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(SEED_PREFIX)
        }));
    }

    #[test]
    fn worktree_seed_skips_when_target_exists_or_cache_is_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let targets = tmp.path().join("cargo-target");
        let (_, worktree) = linked_worktree(tmp.path(), "quiet-fox", true);

        assert!(
            matches!(seed(&targets, &worktree), Seed::Skipped(why) if why.contains("no shared build cache"))
        );
        assert!(!worktree.join("target").exists());

        cache_for(&targets, &worktree);
        std::fs::create_dir(worktree.join("target")).unwrap();
        std::fs::write(worktree.join("target/mine"), b"").unwrap();
        assert!(
            matches!(seed(&targets, &worktree), Seed::Skipped(why) if why.contains("already exists"))
        );
        assert!(worktree.join("target/mine").exists());
        assert!(!worktree.join("target/debug").exists());
    }

    #[test]
    fn worktree_seed_leaves_a_non_rust_project_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let targets = tmp.path().join("cargo-target");
        let (_, worktree) = linked_worktree(tmp.path(), "quiet-fox", false);
        std::fs::create_dir_all(targets.join("Zeron-00000000/debug")).unwrap();

        assert!(
            matches!(seed(&targets, &worktree), Seed::Skipped(why) if why.contains("not a Rust project"))
        );
        assert!(!worktree.join("target").exists());
        assert_eq!(
            std::fs::read_dir(&worktree).unwrap().count(),
            1,
            "only .git"
        );
    }

    #[test]
    fn worktree_release_frees_a_worktree_only_when_no_other_live_chat_uses_it() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, fox) = linked_worktree(tmp.path(), "quiet-fox", true);
        let (_, owl) = linked_worktree(tmp.path(), "late-owl", true);
        let chats = vec![
            chat("worker", "here", Some(&fox), false),
            chat("sibling", "here", Some(&fox.join("crates/engine")), false),
            chat("archived", "here", Some(&fox), true),
            chat("owl", "here", Some(&owl), false),
            chat("elsewhere", "there", Some(&fox), false),
            chat("nowhere", "here", None, false),
        ];
        let closing = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<HashSet<_>>();

        // A live sibling in the same worktree keeps it.
        assert!(released_worktrees(&root, "here", &chats, &closing(&["worker"])).is_empty());
        // Both closing together frees it; the archived chat and the other
        // device's chat don't count as users.
        assert_eq!(
            released_worktrees(&root, "here", &chats, &closing(&["worker", "sibling"])),
            vec![fox.clone()]
        );
        assert_eq!(
            released_worktrees(&root, "here", &chats, &closing(&["owl", "nowhere"])),
            vec![owl]
        );
        // A chat hosted elsewhere closing says nothing about this device.
        assert!(released_worktrees(&root, "here", &chats, &closing(&["elsewhere"])).is_empty());
    }

    #[test]
    fn worktree_target_delete_removes_only_target_and_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, worktree) = linked_worktree(tmp.path(), "quiet-fox", true);
        std::fs::create_dir_all(worktree.join("target/debug")).unwrap();
        std::fs::write(worktree.join("target/debug/zeron"), b"bin").unwrap();
        std::fs::create_dir_all(worktree.join(format!("{TRASH_PREFIX}1"))).unwrap();
        std::fs::create_dir_all(worktree.join("src")).unwrap();
        std::fs::write(worktree.join("src/lib.rs"), b"").unwrap();

        assert_eq!(delete_target(&root, &worktree), Ok(true));
        assert!(!worktree.join("target").exists());
        assert!(!worktree.join(format!("{TRASH_PREFIX}1")).exists());
        assert!(worktree.join("src/lib.rs").is_file());
        assert!(worktree.join(".git").is_file());
        assert!(worktree.join("Cargo.toml").is_file());

        assert_eq!(delete_target(&root, &worktree), Ok(false));
    }

    #[test]
    fn worktree_target_delete_refuses_paths_outside_the_worktrees_root() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, worktree) = linked_worktree(tmp.path(), "quiet-fox", true);
        let main = tmp.path().join("Zeron");
        std::fs::create_dir_all(main.join("target")).unwrap();
        std::fs::create_dir_all(worktree.join("target")).unwrap();

        // The primary checkout, the root itself, a repo folder, a nested
        // folder, a traversal.
        for bad in [
            main.clone(),
            root.clone(),
            root.join("Zeron"),
            worktree.join("crates"),
            root.join("Zeron/quiet-fox/../../../Zeron"),
        ] {
            assert!(delete_target(&root, &bad).is_err(), "{}", bad.display());
        }
        assert!(main.join("target").is_dir());
        assert!(worktree.join("target").is_dir());

        // A primary checkout parked under the root (`.git` is a directory).
        let parked = root.join("Zeron/parked");
        std::fs::create_dir_all(parked.join(".git")).unwrap();
        std::fs::create_dir_all(parked.join("target")).unwrap();
        assert!(delete_target(&root, &parked).is_err());
        assert!(parked.join("target").is_dir());

        // A symlink under the root that resolves outside it.
        #[cfg(unix)]
        {
            let outside = tmp.path().join("outside");
            std::fs::create_dir_all(outside.join("target")).unwrap();
            std::fs::write(outside.join(".git"), "gitdir: x\n").unwrap();
            let link = root.join("Zeron/linked");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(delete_target(&root, &link).is_err());
            assert!(outside.join("target").is_dir());

            // And a `target` that is itself a symlink is not followed.
            let (root2, wt2) = linked_worktree(&tmp.path().join("two"), "late-owl", true);
            std::os::unix::fs::symlink(&outside, wt2.join("target")).unwrap();
            assert!(delete_target(&root2, &wt2).is_err());
            assert!(outside.join("target").is_dir());
        }
    }

    #[test]
    fn worktree_sweep_picks_long_archived_worktrees_with_a_target() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, old) = linked_worktree(tmp.path(), "old-fox", true);
        let (_, recent) = linked_worktree(tmp.path(), "new-owl", true);
        let (_, live) = linked_worktree(tmp.path(), "live-elk", true);
        let (_, unused) = linked_worktree(tmp.path(), "own-ant", true);
        let (_, bare) = linked_worktree(tmp.path(), "bare-bee", true);
        for wt in [&old, &recent, &live, &unused] {
            std::fs::create_dir_all(wt.join("target")).unwrap();
        }
        let now = Utc::now();
        let long_ago = now - SWEEP_AFTER - chrono::Duration::hours(1);
        let mut chats = vec![
            chat("old", "here", Some(&old), true),
            chat("recent", "here", Some(&recent), true),
            chat("live", "here", Some(&live), false),
            chat("live-archived", "here", Some(&live), true),
            chat("bare", "here", Some(&bare), true),
        ];
        for c in &mut chats {
            c.created_at = long_ago;
            c.last_message_at = Some(long_ago);
        }
        chats[1].last_message_at = Some(now - chrono::Duration::hours(1));

        assert_eq!(stale_worktrees(&root, "here", &chats, now), vec![old]);
        assert!(stale_worktrees(&root, "there", &chats, now).is_empty());
    }

    #[test]
    fn worktree_target_delete_strips_nested_caches_and_never_follows_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, worktree) = linked_worktree(tmp.path(), "quiet-fox", true);
        let caches = [
            "node_modules/react",
            ".next/cache",
            ".turbo/cache",
            ".venv/lib",
            "frontend/node_modules/vite",
            "apps/web/node_modules/next",
            "apps/web/.next/server",
            "packages/ui/.turbo/runs",
            "services/api/.venv/bin",
            "apps/zgx/target/debug",
        ];
        for cache in caches {
            std::fs::create_dir_all(worktree.join(cache)).unwrap();
        }
        std::fs::write(worktree.join("apps/zgx/Cargo.toml"), "[package]\n").unwrap();
        // Kept: a source folder named `target`, a cache deeper than two
        // folders down, the sources beside the caches.
        for kept in [
            "src/target/mod.rs",
            "a/b/c/node_modules/x",
            "apps/web/src/page.tsx",
        ] {
            let path = worktree.join(kept);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"").unwrap();
        }
        #[cfg(unix)]
        let outside = {
            let outside = tmp.path().join("outside");
            std::fs::create_dir_all(outside.join("node_modules/dep")).unwrap();
            std::os::unix::fs::symlink(
                outside.join("node_modules"),
                worktree.join("apps/linked-modules"),
            )
            .unwrap();
            std::os::unix::fs::symlink(&outside, worktree.join("packages/linked")).unwrap();
            std::fs::create_dir_all(worktree.join("services/api")).unwrap();
            std::os::unix::fs::symlink(
                outside.join("node_modules"),
                worktree.join("services/api/node_modules"),
            )
            .unwrap();
            outside
        };

        assert_eq!(delete_target(&root, &worktree), Ok(true));
        for cache in caches {
            let top = cache.rsplit_once('/').unwrap().0;
            assert!(!worktree.join(top).exists(), "{top}");
        }
        for kept in [
            "src/target/mod.rs",
            "a/b/c/node_modules/x",
            "apps/web/src/page.tsx",
        ] {
            assert!(worktree.join(kept).is_file(), "{kept}");
        }
        #[cfg(unix)]
        {
            assert!(outside.join("node_modules/dep").is_dir());
            assert!(worktree.join("services/api/node_modules").is_symlink());
        }
        assert_eq!(delete_target(&root, &worktree), Ok(false));
    }

    #[test]
    fn worktree_sweep_counts_nested_caches() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, web) = linked_worktree(tmp.path(), "web-fox", false);
        std::fs::create_dir_all(web.join("apps/site/node_modules")).unwrap();
        let mut old = chat("old", "here", Some(&web), true);
        old.created_at = Utc::now() - SWEEP_AFTER - chrono::Duration::hours(1);
        assert_eq!(
            stale_worktrees(&root, "here", &[old], Utc::now()),
            vec![web]
        );
    }

    fn age(path: &Path, by: std::time::Duration) {
        let when = std::time::SystemTime::now() - by;
        std::fs::File::open(path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(when))
            .unwrap();
    }

    #[test]
    fn worktree_prune_picks_long_archived_and_forgotten_worktrees() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, long) = linked_worktree(tmp.path(), "long-fox", true);
        let (_, recent) = linked_worktree(tmp.path(), "new-owl", true);
        let (_, live) = linked_worktree(tmp.path(), "live-elk", true);
        let (_, unused) = linked_worktree(tmp.path(), "own-ant", true);
        let (_, guarded) = linked_worktree(tmp.path(), "open-bee", true);
        let forgotten_wt = |name: &str| {
            let wt = root.join("Zeron").join(name);
            std::fs::create_dir_all(&wt).unwrap();
            let gone = tmp.path().join("Zeron/.git/worktrees").join(name);
            std::fs::write(wt.join(".git"), format!("gitdir: {}\n", gone.display())).unwrap();
            wt
        };
        let old_forgotten = forgotten_wt("gone-cat");
        let new_forgotten = forgotten_wt("gone-dog");
        age(
            &old_forgotten,
            DETACHED_AFTER + std::time::Duration::from_secs(60),
        );

        let now = Utc::now();
        let long_ago = now - PRUNE_AFTER - chrono::Duration::hours(1);
        let mut chats = vec![
            chat("long", "here", Some(&long), true),
            chat("recent", "here", Some(&recent), true),
            chat("live", "here", Some(&live), false),
            chat("live-archived", "here", Some(&live), true),
            chat("guarded", "here", Some(&guarded), true),
        ];
        for c in &mut chats {
            c.created_at = long_ago;
        }
        chats[1].last_message_at = Some(now - chrono::Duration::hours(1));
        let protected: HashSet<PathBuf> = [guarded.clone()].into();

        assert_eq!(
            prunable_worktrees(&root, "here", &chats, &protected, now),
            vec![old_forgotten.clone(), long]
        );
        let _ = (unused, new_forgotten);

        // A forgotten worktree is deleted outright; nothing outside it.
        assert_eq!(prune_worktree(&root, &old_forgotten), Ok(true));
        assert!(!old_forgotten.exists());
        assert!(prune_leftovers(&root).is_empty());
        assert!(tmp.path().join("Zeron/.git").is_dir());
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@test")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@test")
            .env_remove("GIT_CONFIG_COUNT")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn worktree_prune_removes_clean_checkouts_and_keeps_work() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("Zeron");
        std::fs::create_dir_all(&main).unwrap();
        git_in(&main, &["init", "-q", "-b", "main"]);
        std::fs::write(main.join(".gitignore"), "node_modules/\ntarget/\n").unwrap();
        std::fs::write(main.join("README"), "hi\n").unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-qm", "init"]);
        let root = tmp.path().join("worktrees");
        std::fs::create_dir_all(root.join("Zeron")).unwrap();
        let add = |name: &str, branch: &str| {
            let wt = root.join("Zeron").join(name);
            git_in(
                &main,
                &["worktree", "add", "-q", "-b", branch, &wt.to_string_lossy()],
            );
            std::fs::create_dir_all(wt.join("node_modules/dep")).unwrap();
            wt
        };
        let branch_exists = |branch: &str| {
            Command::new("git")
                .args([
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ])
                .current_dir(&main)
                .status()
                .unwrap()
                .success()
        };

        // Unmoved zeron/* branch: checkout and branch go.
        let unmoved = add("unmoved", "zeron/unmoved");
        assert_eq!(prune_worktree(&root, &unmoved), Ok(true));
        assert!(!unmoved.exists());
        assert!(!branch_exists("zeron/unmoved"));

        // A branch with a commit main lacks: checkout goes, branch stays.
        let ahead = add("ahead", "zeron/ahead");
        std::fs::write(ahead.join("work.rs"), "fn main() {}\n").unwrap();
        git_in(&ahead, &["add", "work.rs"]);
        git_in(&ahead, &["commit", "-qm", "work"]);
        assert_eq!(prune_worktree(&root, &ahead), Ok(true));
        assert!(!ahead.exists());
        assert!(branch_exists("zeron/ahead"));

        // Not Zeron's branch: kept even when unmoved.
        let theirs = add("theirs", "feature/theirs");
        assert_eq!(prune_worktree(&root, &theirs), Ok(true));
        assert!(branch_exists("feature/theirs"));

        // Uncommitted work: caches go, checkout and branch stay.
        let dirty = add("dirty", "zeron/dirty");
        std::fs::write(dirty.join("notes.txt"), "wip\n").unwrap();
        assert_eq!(prune_worktree(&root, &dirty), Ok(false));
        assert!(dirty.join("notes.txt").is_file());
        assert!(!dirty.join("node_modules").exists());
        assert!(branch_exists("zeron/dirty"));
        let listed = git_in(&main, &["worktree", "list", "--porcelain"]);
        assert!(listed.contains("dirty"), "{listed}");
        assert!(!listed.contains("unmoved"), "{listed}");

        // The primary checkout is never pruned.
        assert!(prune_worktree(&root, &main).is_err());
    }

    #[test]
    fn worktree_prune_counts_branches_merged_into_origin_main_when_head_is_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("Zeron");
        std::fs::create_dir_all(&main).unwrap();
        git_in(&main, &["init", "-q", "-b", "main"]);
        std::fs::write(main.join("README"), "hi\n").unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-qm", "init"]);
        git_in(&main, &["commit", "-q", "--allow-empty", "-m", "upstream"]);
        git_in(&main, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git_in(&main, &["reset", "-q", "--hard", "HEAD~1"]);
        let root = tmp.path().join("worktrees");
        std::fs::create_dir_all(root.join("Zeron")).unwrap();
        let add = |name: &str| {
            let wt = root.join("Zeron").join(name);
            git_in(
                &main,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &format!("zeron/{name}"),
                    &wt.to_string_lossy(),
                    "refs/remotes/origin/main",
                ],
            );
            wt
        };
        let branch_exists = |branch: &str| {
            Command::new("git")
                .args([
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ])
                .current_dir(&main)
                .status()
                .unwrap()
                .success()
        };

        // At origin/main, which local HEAD lacks: the branch goes.
        let upstream = add("upstream");
        assert_eq!(prune_worktree(&root, &upstream), Ok(true));
        assert!(!upstream.exists());
        assert!(!branch_exists("zeron/upstream"));

        // A commit ahead of origin/main: the branch stays.
        let ahead = add("ahead");
        git_in(&ahead, &["commit", "-q", "--allow-empty", "-m", "work"]);
        assert_eq!(prune_worktree(&root, &ahead), Ok(true));
        assert!(!ahead.exists());
        assert!(branch_exists("zeron/ahead"));
    }
}
