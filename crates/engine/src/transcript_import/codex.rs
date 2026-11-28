//! Codex threads: `~/.codex/sessions/**/*.jsonl` plus `state_*.sqlite` `threads`.

use std::fs;
use std::path::{Path, PathBuf};

use super::state::ImportedState;
use super::{ChatLoader, ScannedChat, file_mtime_ms};
use crate::repos::home_dir;

pub fn home() -> PathBuf {
    if let Ok(dir) = std::env::var("CODEX_HOME") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    home_dir().join(".codex")
}

pub fn scan() -> Result<Vec<ScannedChat>, String> {
    let home = home();
    let mut chats = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in [home.join("sessions"), home.join("archived_sessions")] {
        if dir.is_dir() {
            collect_jsonl(&dir, &mut chats, &mut seen);
        }
    }
    for db in state_dbs(&home) {
        if let Err(err) = scan_sqlite(&db, &mut chats, &mut seen) {
            tracing::warn!(path = %db.display(), error = %err, "codex sqlite scan skipped");
        }
    }
    Ok(chats)
}

fn state_dbs(home: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(home) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("state_") && name.ends_with(".sqlite") {
            out.push(entry.path());
        }
    }
    out.sort();
    out
}

fn collect_jsonl(
    root: &Path,
    chats: &mut Vec<ScannedChat>,
    seen: &mut std::collections::HashSet<String>,
) {
    let Ok(walker) = fs::read_dir(root) else {
        return;
    };
    let mut stack: Vec<PathBuf> = walker.flatten().map(|e| e.path()).collect();
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            if let Ok(inner) = fs::read_dir(&path) {
                stack.extend(inner.flatten().map(|e| e.path()));
            }
            continue;
        }
        if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            continue;
        }
        push_jsonl(path, None, None, None, chats, seen);
    }
}

/// `threads.archived` is the only state column Codex exposes that Zeron has a
/// home for. `is_pinned` is real too, but Zeron chats have no pinned flag.
fn thread_state(archived: Option<bool>) -> ImportedState {
    match archived {
        Some(archived) => ImportedState::default().with_archived(archived),
        None => ImportedState::default(),
    }
}

fn scan_sqlite(
    db: &Path,
    chats: &mut Vec<ScannedChat>,
    seen: &mut std::collections::HashSet<String>,
) -> Result<(), String> {
    let conn = rusqlite::Connection::open(db).map_err(|e| e.to_string())?;
    let mut stmt = conn
        .prepare(
            "SELECT id, rollout_path, title, cwd, created_at_ms, updated_at_ms, archived
             FROM threads",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, Option<i64>>(5)?,
                row.get::<_, Option<bool>>(6)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    for row in rows.flatten() {
        let (id, rollout, title, cwd, created, updated, archived) = row;
        let Some(path) = rollout.filter(|p| !p.is_empty()).map(PathBuf::from) else {
            continue;
        };
        if !path.is_file() {
            continue;
        }
        push_jsonl(path, Some(id), title, cwd, chats, seen);
        if let Some(last) = chats.last_mut() {
            if let Some(ms) = updated.or(created) {
                last.activity_ms = last.activity_ms.max(ms);
            }
            if last.created_ms.is_none() {
                last.created_ms = created;
            }
            last.state = thread_state(archived);
        }
    }
    Ok(())
}

fn push_jsonl(
    path: PathBuf,
    foreign_id: Option<String>,
    title: Option<String>,
    cwd: Option<String>,
    chats: &mut Vec<ScannedChat>,
    seen: &mut std::collections::HashSet<String>,
) {
    let id = foreign_id.unwrap_or_else(|| path.display().to_string());
    if !seen.insert(id.clone()) {
        return;
    }
    let mtime = file_mtime_ms(&path).unwrap_or(0);
    chats.push(ScannedChat {
        foreign_id: id,
        title,
        cwd,
        created_ms: None,
        activity_ms: mtime,
        loader: ChatLoader::Jsonl { path },
        state: ImportedState::default(),
    });
}
