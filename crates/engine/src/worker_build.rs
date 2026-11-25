//! The fast build path for agent work: Rust builds in a linked git worktree
//! skip the compile cache wrapper, and the worktree's `target/` starts as a
//! clone of the repository's shared build cache.
//!
//! Each worker worktree had its own `target/`, so every new one cold-compiled
//! the whole workspace, and a `verify_task` check could spend its whole
//! budget compiling. Pointing every worktree at one shared `CARGO_TARGET_DIR`
//! was tried first, but cargo keys workspace crates by path hash relative to
//! the workspace root, so concurrent worktrees overwrote each other's
//! artifacts (a check in one failed on symbols that existed only in another).
//! Now each worktree builds in its own `target/`, seeded on creation by
//! [`crate::worktree_target`] from the cache under [`targets_root`]: an APFS
//! copy-on-write clone, so dependencies arrive compiled without a copy. The
//! machine-wide sccache wrapper queued every rustc behind one server for a
//! hit rate near zero on incremental crates, so these builds go without it.
//!
//! The user's own checkouts (`.git` is a directory) are left alone.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Where the shared build caches live, one directory per repository.
pub(crate) fn targets_root() -> PathBuf {
    std::env::var_os("ZERON_CARGO_TARGETS_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::repos::home_dir().join(".zeron").join("cargo-target"))
}

/// Build env for an agent run or check in `cwd`; empty outside a Rust
/// project in a linked worktree, or when the user pinned a target dir.
/// Never sets `CARGO_TARGET_DIR`: the build lands in the worktree's own
/// `target/`, which no concurrent cargo shares.
pub fn worker_build_env(cwd: &Path) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if std::env::var_os("CARGO_TARGET_DIR").is_some() {
        return env;
    }
    if shared_target(&targets_root(), cwd).is_none() {
        return env;
    }
    env.insert("CARGO_BUILD_RUSTC_WRAPPER".into(), String::new());
    env.insert("RUSTC_WRAPPER".into(), String::new());
    env
}

/// The shared build cache for the linked worktree holding `cwd`, keyed by
/// the repository it belongs to.
pub(crate) fn shared_target(root: &Path, cwd: &Path) -> Option<PathBuf> {
    let checkout = cwd.ancestors().find(|dir| dir.join(".git").exists())?;
    if !checkout.join("Cargo.toml").is_file() {
        return None;
    }
    // A linked worktree's `.git` is a file: `gitdir: <common>/worktrees/<name>`.
    let pointer = std::fs::read_to_string(checkout.join(".git")).ok()?;
    let gitdir = pointer.strip_prefix("gitdir:")?.trim();
    let common = Path::new(gitdir).parent()?.parent()?;
    let repo = common
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".into());
    let slug: String = repo
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    Some(root.join(format!("{slug}-{:08x}", fnv1a(common.to_string_lossy().as_bytes()))))
}

/// Stable across runs and builds (std's hasher is randomly seeded).
fn fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_with_worktree(tmp: &Path) -> (PathBuf, PathBuf) {
        let main = tmp.join("Zeron");
        std::fs::create_dir_all(main.join(".git/worktrees/quiet-fox")).unwrap();
        std::fs::write(main.join("Cargo.toml"), "[workspace]\n").unwrap();
        let worktree = tmp.join("worktrees/Zeron/quiet-fox");
        std::fs::create_dir_all(worktree.join("crates/engine")).unwrap();
        std::fs::write(worktree.join("Cargo.toml"), "[workspace]\n").unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", main.join(".git/worktrees/quiet-fox").display()),
        )
        .unwrap();
        (main, worktree)
    }

    #[test]
    fn worktrees_of_one_repo_share_a_target_and_the_main_checkout_keeps_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("targets");
        let (main, worktree) = repo_with_worktree(tmp.path());

        let from_root = shared_target(&root, &worktree).expect("linked worktree");
        let from_subdir = shared_target(&root, &worktree.join("crates/engine")).unwrap();
        assert_eq!(from_root, from_subdir);
        assert!(from_root.starts_with(&root));
        assert!(from_root.file_name().unwrap().to_string_lossy().starts_with("Zeron-"));

        assert_eq!(shared_target(&root, &main), None, "the user's checkout keeps ./target");
    }

    #[test]
    fn worktree_builds_never_share_a_target_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, worktree) = repo_with_worktree(tmp.path());
        let env = worker_build_env(&worktree);
        assert!(!env.contains_key("CARGO_TARGET_DIR"), "{env:?}");
        if std::env::var_os("CARGO_TARGET_DIR").is_none() {
            assert_eq!(env.get("RUSTC_WRAPPER").map(String::as_str), Some(""));
        }
    }

    #[test]
    fn a_worktree_without_cargo_gets_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, worktree) = repo_with_worktree(tmp.path());
        std::fs::remove_file(worktree.join("Cargo.toml")).unwrap();
        assert_eq!(shared_target(&tmp.path().join("targets"), &worktree), None);
    }
}
