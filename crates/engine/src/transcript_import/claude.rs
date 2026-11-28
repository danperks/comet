//! Claude Code sessions: `~/.claude/projects/<slug>/<session-id>.jsonl`.

use std::fs;
use std::path::{Path, PathBuf};

use super::scan::project_slug_to_path;
use super::state::ImportedState;
use super::{ChatLoader, ScannedChat, file_mtime_ms};
use crate::repos::home_dir;

pub fn project_roots() -> Vec<PathBuf> {
    let home = home_dir();
    [
        home.join(".claude").join("projects"),
        home.join(".config").join("claude").join("projects"),
    ]
    .into_iter()
    .filter(|p| p.is_dir())
    .collect()
}

pub fn scan() -> Result<Vec<ScannedChat>, String> {
    let mut chats = Vec::new();
    for root in project_roots() {
        scan_projects(&root, &mut chats)?;
    }
    Ok(chats)
}

fn scan_projects(root: &Path, chats: &mut Vec<ScannedChat>) -> Result<(), String> {
    let entries = fs::read_dir(root).map_err(|e| format!("read {}: {e}", root.display()))?;
    for project in entries.flatten() {
        if !project.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let slug = project.file_name().to_string_lossy().into_owned();
        let cwd = claude_slug_to_path(&slug);
        let Ok(files) = fs::read_dir(project.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let mtime = file_mtime_ms(&path).unwrap_or(0);
            chats.push(ScannedChat {
                foreign_id: format!("{slug}/{stem}"),
                title: None,
                cwd: cwd.clone(),
                created_ms: None,
                activity_ms: mtime,
                loader: ChatLoader::Jsonl { path },
                // Claude Code keeps no session index: the only state on disk
                // is `isApiErrorMessage`, read from the transcript body.
                state: ImportedState::default(),
            });
        }
    }
    Ok(())
}

/// `-Users-danperks-Documents-foo` → `/Users/danperks/Documents/foo`.
fn claude_slug_to_path(slug: &str) -> Option<String> {
    let trimmed = slug.trim_start_matches('-');
    if trimmed.is_empty() {
        return None;
    }
    project_slug_to_path(trimmed).map(|p| {
        if p.starts_with('/') {
            p
        } else {
            format!("/{p}")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_leading_dash_project_slug() {
        let path = claude_slug_to_path("-Users-danperks-Documents-Coding-backoffice").unwrap();
        assert!(path.contains("Users"));
        assert!(path.contains("backoffice"));
        assert!(path.starts_with('/'));
    }
}
