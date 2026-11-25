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
//! chat is archived, and no other live chat works in that worktree, the
//! `target/` is removed on a low-priority thread. The worktree, its branch and
//! its git state stay, so the commit can still be cherry-picked. Removal only
//! ever touches `<worktrees root>/<repo>/<name>/target` of a linked worktree.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Utc};

/// Worktrees whose chats are all archived for this long lose their `target/`
/// in the sweep at engine start.
pub(crate) const SWEEP_AFTER: chrono::Duration = chrono::Duration::days(3);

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

/// Worktrees under `root` holding a `target/` whose chats on `device_id` are
/// all archived, the newest of them older than [`SWEEP_AFTER`]. Worktrees no
/// chat has used are left alone: they may be the user's own.
pub(crate) fn stale_worktrees(
    root: &Path,
    device_id: &str,
    chats: &[zeron_proto::Chat],
    now: DateTime<Utc>,
) -> Vec<PathBuf> {
    let mut stale = Vec::new();
    for repo in read_dirs(root) {
        for worktree in read_dirs(&repo) {
            if !worktree.join("target").is_dir() {
                continue;
            }
            let mut newest: Option<DateTime<Utc>> = None;
            let mut live = false;
            for chat in chats.iter().filter(|chat| chat.device_id == device_id) {
                let Some(cwd) = chat.cwd.as_deref() else {
                    continue;
                };
                if worktree_of(root, Path::new(cwd)).as_deref() != Some(worktree.as_path()) {
                    continue;
                }
                live |= !chat.archived;
                let touched = chat.last_message_at.unwrap_or(chat.created_at);
                newest = Some(newest.map_or(touched, |n| n.max(touched)));
            }
            if let Some(newest) = newest
                && !live
                && now - newest >= SWEEP_AFTER
            {
                stale.push(worktree);
            }
        }
    }
    stale.sort();
    stale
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

/// Remove `<worktree>/target` on a low-priority thread. Idempotent: a
/// worktree without one, or one already being removed, is left alone.
pub(crate) fn delete_in_background(root: &Path, worktree: &Path) {
    static IN_FLIGHT: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);
    let claim = |path: &Path| {
        IN_FLIGHT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(HashSet::new)
            .insert(path.to_path_buf())
    };
    let release = |path: &Path| {
        if let Some(set) = IN_FLIGHT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            set.remove(path);
        }
    };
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
                "worktree target removed"
            ),
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(worktree = %worktree.display(), error = %err, "worktree target not removed")
            }
        }
        release(&worktree);
    });
    if let Err(err) = spawned {
        release(&worktree);
        tracing::warn!(worktree = %worktree.display(), error = %err, "could not start target removal");
    }
}

/// Remove `<worktree>/target` (and leftovers of earlier removals). `Ok(true)`
/// when something was removed. Refuses anything that is not a linked
/// worktree directly under `<root>/<repo>/`.
pub(crate) fn delete_target(root: &Path, worktree: &Path) -> Result<bool, String> {
    guard_worktree(root, worktree)?;
    let target = worktree.join("target");
    let mut removed = false;
    match target.symlink_metadata() {
        Ok(meta) if meta.is_dir() => {
            // Rename first: a build starting now gets a fresh `target`, and a
            // second removal finds nothing to do.
            let trash = worktree.join(format!(
                "{TRASH_PREFIX}{}",
                Utc::now().timestamp_nanos_opt().unwrap_or_default()
            ));
            std::fs::rename(&target, &trash).map_err(|err| format!("rename target: {err}"))?;
            std::fs::remove_dir_all(&trash)
                .map_err(|err| format!("remove {}: {err}", trash.display()))?;
            removed = true;
        }
        Ok(_) => return Err("target is not a directory".into()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("stat target: {err}")),
    }
    for leftover in read_dirs(worktree) {
        let name = leftover
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if (name.starts_with(TRASH_PREFIX) || name.starts_with(SEED_PREFIX))
            && leftover.symlink_metadata().is_ok_and(|meta| meta.is_dir())
        {
            std::fs::remove_dir_all(&leftover)
                .map_err(|err| format!("remove {}: {err}", leftover.display()))?;
            removed = true;
        }
    }
    Ok(removed)
}

/// `worktree` must be `<root>/<repo>/<name>` (by canonical path too, so a
/// symlink cannot point elsewhere) and a linked worktree: its `.git` is a
/// file, where a primary checkout's is a directory.
fn guard_worktree(root: &Path, worktree: &Path) -> Result<(), String> {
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
    if !real.join(".git").is_file() {
        return Err(format!("{} is not a linked worktree", worktree.display()));
    }
    Ok(())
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
}
