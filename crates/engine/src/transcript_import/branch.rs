//! The branch an imported chat belongs to, stamped once at import time.
//!
//! Native chats get `branch` from the command host when a run starts. Imported
//! chats never run here, so without this the footer and the History scope have
//! no branch for them. The transcript's own record wins (Claude Code writes
//! `gitBranch` on every line, Codex `session_meta.payload.git.branch`); only
//! when it has none do we read the checkout `cwd` names — `.git` files only,
//! no `git` subprocess.

use std::path::{Path, PathBuf};

/// Bound on the parent walk, so a pathological path can never spin.
const MAX_ANCESTOR_WALK: usize = 64;

/// The branch one transcript line records, if any.
pub(super) fn recorded(value: &serde_json::Value) -> Option<String> {
    value
        .get("gitBranch")
        .or_else(|| value.pointer("/payload/git/branch"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|b| !b.is_empty() && *b != "HEAD")
        .map(str::to_string)
}

/// The recorded branch, else the branch checked out at `cwd` right now.
pub(super) fn for_import(recorded: Option<&str>, cwd: Option<&str>) -> Option<String> {
    recorded
        .map(str::to_string)
        .or_else(|| checkout_branch(Path::new(cwd.filter(|c| !c.trim().is_empty())?)))
}

/// Walk up from `cwd` to the first `.git` and read the branch its `HEAD`
/// names. `None` outside a checkout (a path from another machine, a deleted
/// folder) and on a detached HEAD — never a guess.
fn checkout_branch(cwd: &Path) -> Option<String> {
    for dir in cwd.ancestors().take(MAX_ANCESTOR_WALK) {
        let dot_git = dir.join(".git");
        let Ok(meta) = std::fs::symlink_metadata(&dot_git) else {
            continue;
        };
        if meta.is_dir() {
            return head_branch(&dot_git);
        }
        if meta.is_file() {
            // Linked worktree / submodule: `.git` is a `gitdir: <path>` pointer
            // to a git dir holding this checkout's own `HEAD`.
            return gitdir_pointer(&dot_git, dir).and_then(|git_dir| head_branch(&git_dir));
        }
    }
    None
}

fn head_branch(git_dir: &Path) -> Option<String> {
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let name = head
        .trim()
        .strip_prefix("ref:")?
        .trim()
        .strip_prefix("refs/heads/")?
        .trim();
    (!name.is_empty()).then(|| name.to_string())
}

fn gitdir_pointer(dot_git_file: &Path, work_dir: &Path) -> Option<PathBuf> {
    let content = std::fs::read_to_string(dot_git_file).ok()?;
    let raw = content
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))?
        .trim();
    if raw.is_empty() {
        return None;
    }
    Some(work_dir.join(raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn transcript_lines_name_their_branch() {
        let claude = serde_json::json!({"type": "user", "gitBranch": "fix/sidebar"});
        let codex = serde_json::json!({
            "type": "session_meta",
            "payload": {"cwd": "/tmp", "git": {"branch": "main", "commit_hash": "abc"}}
        });
        assert_eq!(recorded(&claude).as_deref(), Some("fix/sidebar"));
        assert_eq!(recorded(&codex).as_deref(), Some("main"));
        // Detached and blank records say nothing.
        assert_eq!(recorded(&serde_json::json!({"gitBranch": "HEAD"})), None);
        assert_eq!(recorded(&serde_json::json!({"gitBranch": " "})), None);
        assert_eq!(recorded(&serde_json::json!({"type": "user"})), None);
    }

    #[test]
    fn recorded_branch_beats_the_checkout() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join(".git/HEAD"), "ref: refs/heads/main\n");
        let cwd = dir.path().to_str();
        assert_eq!(
            for_import(Some("feature/x"), cwd).as_deref(),
            Some("feature/x")
        );
        assert_eq!(for_import(None, cwd).as_deref(), Some("main"));
        assert_eq!(for_import(None, None), None);
        assert_eq!(for_import(None, Some("  ")), None);
    }

    #[test]
    fn checkout_walks_up_from_a_nested_cwd() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join(".git/HEAD"),
            "ref: refs/heads/fix/atlas-tool-arg-envelope\n",
        );
        let nested = dir.path().join("crates/engine/src");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(
            checkout_branch(&nested).as_deref(),
            Some("fix/atlas-tool-arg-envelope")
        );
    }

    #[test]
    fn detached_missing_and_plain_folders_have_no_branch() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("repo/.git/HEAD"),
            "9fceb02d0ae598e95dc970b74767f19372d61af8\n",
        );
        fs::create_dir_all(dir.path().join("plain")).unwrap();
        assert_eq!(checkout_branch(&dir.path().join("repo")), None);
        assert_eq!(checkout_branch(&dir.path().join("does/not/exist")), None);
        assert_eq!(checkout_branch(&dir.path().join("plain")), None);
    }

    #[test]
    fn linked_worktree_reads_its_own_head() {
        let dir = tempfile::tempdir().unwrap();
        let git_dir = dir.path().join("main/.git/worktrees/feature");
        write(&git_dir.join("HEAD"), "ref: refs/heads/feature-branch\n");
        let worktree = dir.path().join("feature");
        write(
            &worktree.join(".git"),
            &format!("gitdir: {}\n", git_dir.display()),
        );
        assert_eq!(
            checkout_branch(&worktree).as_deref(),
            Some("feature-branch")
        );
    }
}
