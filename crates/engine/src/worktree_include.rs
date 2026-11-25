//! `.worktreeinclude`: the ignored files a new worktree starts with.
//!
//! A fresh worktree has only what git tracks, so the project's setup then
//! recreates the rest: env files copied over, `node_modules` installed again.
//! With endpoint security handling every file created, that is the slow part
//! of making a worktree. A `.worktreeinclude` at the project root lists, in
//! `.gitignore` syntax, what to bring over instead; each match that git
//! ignores is cloned from the project checkout into the new worktree by
//! [`crate::clone_tree`], a whole directory in one call.
//!
//! Only paths git ignores are taken, so nothing brought over can show up as a
//! change in the worktree, and nothing already there is replaced.

use std::collections::HashSet;
use std::path::{Component, Path};

use crate::clone_tree::{self, Method};

pub(crate) const INCLUDE_FILE: &str = ".worktreeinclude";

/// More matches than this is a pattern gone wrong (`*`), not a seed.
const MAX_ENTRIES: usize = 2_000;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Seeded {
    pub cloned: usize,
    pub copied: usize,
    pub skipped: usize,
}

/// The paths to bring over: those of `matched` that git ignores. Both are
/// `git ls-files --others --ignored --directory -z` output, where a wholly
/// untracked directory is one entry ending in `/`: `matched` against the
/// include patterns, `ignored` against the repository's own ignore rules.
pub(crate) fn select(matched: &str, ignored: &str) -> Vec<String> {
    let ignored: HashSet<&str> = ignored
        .split('\0')
        .filter(|path| !path.is_empty())
        .collect();
    let is_ignored = |path: &str| {
        ignored.contains(path)
            // Or it is inside a directory that is ignored as a whole.
            || path
                .match_indices('/')
                .any(|(slash, _)| ignored.contains(&path[..=slash]))
    };
    matched
        .split('\0')
        .filter(|path| !path.is_empty() && is_ignored(path))
        .map(str::to_owned)
        .collect()
}

/// Clone each of `entries` (paths relative to `source`, from [`select`])
/// into the same place in `worktree`. Never fails the worktree: an entry
/// that can't be brought over is logged and counted as skipped.
pub(crate) fn seed(source: &Path, worktree: &Path, entries: &[String]) -> Seeded {
    let mut seeded = Seeded::default();
    if entries.len() > MAX_ENTRIES {
        tracing::warn!(
            worktree = %worktree.display(),
            matches = entries.len(),
            "{INCLUDE_FILE} matches too many paths; none brought over"
        );
        seeded.skipped = entries.len();
        return seeded;
    }
    let Ok(real_worktree) = std::fs::canonicalize(worktree) else {
        seeded.skipped = entries.len();
        return seeded;
    };
    for entry in entries {
        let rel = Path::new(entry.trim_end_matches('/'));
        match bring_over(source, worktree, &real_worktree, rel) {
            Ok(Method::Cloned) => seeded.cloned += 1,
            Ok(Method::Copied) => seeded.copied += 1,
            Err(why) => {
                tracing::debug!(worktree = %worktree.display(), path = %entry, why, "not brought over");
                seeded.skipped += 1;
            }
        }
    }
    seeded
}

fn bring_over(
    source: &Path,
    worktree: &Path,
    real_worktree: &Path,
    rel: &Path,
) -> Result<Method, String> {
    let plain = rel.components().next().is_some()
        && rel
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
    if !plain {
        return Err("not a path inside the checkout".into());
    }
    let dst = worktree.join(rel);
    if dst.symlink_metadata().is_ok() {
        return Err("already in the worktree".into());
    }
    // The branch may track a link where the project has a folder; nothing
    // may be made outside the worktree through it.
    let parent = dst.parent().unwrap_or(worktree);
    let inside = parent
        .ancestors()
        .find(|folder| folder.exists())
        .and_then(|folder| std::fs::canonicalize(folder).ok())
        .is_some_and(|real| real.starts_with(real_worktree));
    if !inside {
        return Err("its folder resolves outside the worktree".into());
    }
    std::fs::create_dir_all(parent).map_err(|err| format!("create its folder: {err}"))?;
    clone_tree::clone_or_copy(&source.join(rel), &dst).map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nul(paths: &[&str]) -> String {
        paths.iter().map(|path| format!("{path}\0")).collect()
    }

    #[test]
    fn worktree_include_takes_only_matches_that_git_ignores() {
        let matched = nul(&[
            ".env",
            "node_modules/",
            "apps/web/node_modules/",
            "secrets/local/.env",
            "notes.env",
            "drafts/",
        ]);
        // `drafts/` is untracked but only partly ignored, so git lists the
        // ignored file in it, not the folder.
        let ignored = nul(&[
            ".env",
            "node_modules/",
            "apps/web/node_modules/",
            "secrets/",
            "drafts/a.log",
            "target/",
        ]);
        assert_eq!(
            select(&matched, &ignored),
            [
                ".env",
                "node_modules/",
                "apps/web/node_modules/",
                "secrets/local/.env"
            ]
        );
        assert!(select(&matched, "").is_empty());
        assert!(select("", &ignored).is_empty());
    }

    #[test]
    fn worktree_include_clones_files_and_whole_folders_without_replacing() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("project");
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(source.join("node_modules/pkg")).unwrap();
        std::fs::write(source.join("node_modules/pkg/index.js"), b"module").unwrap();
        std::fs::create_dir_all(source.join("apps/web")).unwrap();
        std::fs::write(source.join("apps/web/.env.local"), b"WEB=1").unwrap();
        std::fs::write(source.join(".env"), b"ROOT=1").unwrap();
        std::fs::create_dir_all(worktree.join("apps")).unwrap();
        std::fs::write(worktree.join(".env"), b"tracked on this branch").unwrap();

        let entries = [
            "node_modules/".to_owned(),
            "apps/web/.env.local".to_owned(),
            ".env".to_owned(),
            "gone".to_owned(),
            "../project/.env".to_owned(),
            "/etc/hosts".to_owned(),
        ];
        let seeded = seed(&source, &worktree, &entries);
        assert_eq!(seeded.cloned + seeded.copied, 2, "{seeded:?}");
        assert_eq!(seeded.skipped, 4, "{seeded:?}");
        if cfg!(target_os = "macos") {
            assert_eq!(seeded.cloned, 2, "whole folders are one clone on APFS");
        }
        assert_eq!(
            std::fs::read(worktree.join("node_modules/pkg/index.js")).unwrap(),
            b"module"
        );
        assert_eq!(
            std::fs::read(worktree.join("apps/web/.env.local")).unwrap(),
            b"WEB=1"
        );
        assert_eq!(
            std::fs::read(worktree.join(".env")).unwrap(),
            b"tracked on this branch"
        );
        assert!(!worktree.join("gone").exists());
        // The worktree's copy is its own.
        std::fs::write(worktree.join("node_modules/pkg/index.js"), b"patched").unwrap();
        assert_eq!(
            std::fs::read(source.join("node_modules/pkg/index.js")).unwrap(),
            b"module"
        );
    }

    #[cfg(unix)]
    #[test]
    fn worktree_include_never_writes_outside_the_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("project");
        let worktree = tmp.path().join("worktree");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(source.join("apps/web/node_modules")).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        // On this branch `apps` is a link out of the worktree.
        std::os::unix::fs::symlink(&outside, worktree.join("apps")).unwrap();

        let seeded = seed(&source, &worktree, &["apps/web/node_modules/".to_owned()]);
        assert_eq!(
            seeded,
            Seeded {
                cloned: 0,
                copied: 0,
                skipped: 1
            }
        );
        assert!(!outside.join("web").exists(), "not even its folder is made");
    }

    #[test]
    fn worktree_include_refuses_a_pattern_that_matches_everything() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("project");
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(source.join("f0"), b"x").unwrap();
        let entries: Vec<String> = (0..=MAX_ENTRIES).map(|i| format!("f{i}")).collect();

        let seeded = seed(&source, &worktree, &entries);
        assert_eq!(seeded.skipped, entries.len());
        assert!(!worktree.join("f0").exists());
    }
}
