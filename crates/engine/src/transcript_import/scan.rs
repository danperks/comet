//! Locate Claude Code, Codex, and Cursor stores on this machine.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::cli::CliMeta;
use super::composer::ComposerHeader;
use super::state::ImportedState;
use super::{ChatLoader, ImportPreview, ImportSource, ScannedChat, cursor_home, file_mtime_ms};

pub fn preview_source(source: ImportSource) -> ImportPreview {
    match scan_source(source) {
        Ok(chats) => {
            let last = chats.iter().map(|c| c.activity_ms).max();
            let paths = store_paths(source);
            let found = !paths.is_empty() || !chats.is_empty();
            let note = if !found {
                Some(missing_note(source))
            } else {
                Some(cutoff_doc())
            };
            ImportPreview {
                source,
                found,
                coming_soon: false,
                chat_count: chats.len(),
                last_activity_ms: last,
                store_paths: paths,
                note,
            }
        }
        Err(err) => ImportPreview {
            source,
            found: false,
            coming_soon: false,
            chat_count: 0,
            last_activity_ms: None,
            store_paths: store_paths(source),
            note: Some(err),
        },
    }
}

pub fn scan_source(source: ImportSource) -> Result<Vec<ScannedChat>, String> {
    match source {
        ImportSource::CursorIde => scan_ide(),
        ImportSource::CursorGlass => scan_glass(),
        ImportSource::CursorCli => scan_cli(),
        ImportSource::ClaudeCode => super::claude::scan(),
        ImportSource::Codex => super::codex::scan(),
    }
}

fn cutoff_doc() -> String {
    "How far back filters by the later of the file's mtime and the newest message timestamp.".into()
}

fn missing_note(source: ImportSource) -> String {
    match source {
        ImportSource::CursorIde => {
            "No Cursor IDE agent transcripts found under ~/.cursor/projects/*/agent-transcripts."
                .into()
        }
        ImportSource::CursorGlass => {
            "Cursor Glass store not found. Looked in Application Support/Cursor and Cursor Nightly (composerHeaders / glass tab state)."
                .into()
        }
        ImportSource::CursorCli => {
            "No Cursor CLI sessions found under ~/.cursor/chats.".into()
        }
        ImportSource::ClaudeCode => {
            "No Claude Code transcripts found under ~/.claude/projects.".into()
        }
        ImportSource::Codex => {
            "No Codex sessions found under ~/.codex/sessions or state_*.sqlite.".into()
        }
    }
}

fn store_paths(source: ImportSource) -> Vec<String> {
    match source {
        ImportSource::CursorIde => {
            let root = cursor_home().join("projects");
            if root.is_dir() {
                vec![root.display().to_string()]
            } else {
                Vec::new()
            }
        }
        ImportSource::CursorGlass => cursor_user_data_dirs()
            .into_iter()
            .map(|p| p.join("User/globalStorage/state.vscdb"))
            .filter(|p| p.is_file())
            .map(|p| p.display().to_string())
            .collect(),
        ImportSource::CursorCli => {
            let root = cursor_home().join("chats");
            if root.is_dir() {
                vec![root.display().to_string()]
            } else {
                Vec::new()
            }
        }
        ImportSource::ClaudeCode => super::claude::project_roots()
            .into_iter()
            .map(|p| p.display().to_string())
            .collect(),
        ImportSource::Codex => {
            let home = super::codex::home();
            let mut paths = Vec::new();
            for p in [home.join("sessions"), home.join("archived_sessions")] {
                if p.is_dir() {
                    paths.push(p.display().to_string());
                }
            }
            if home.is_dir() && paths.is_empty() {
                paths.push(home.display().to_string());
            }
            paths
        }
    }
}

pub fn cursor_user_data_dirs() -> Vec<PathBuf> {
    let home = crate::repos::home_dir();
    let mut dirs = Vec::new();
    #[cfg(target_os = "macos")]
    {
        dirs.push(home.join("Library/Application Support/Cursor Nightly"));
        dirs.push(home.join("Library/Application Support/Cursor"));
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(app) = std::env::var("APPDATA") {
            dirs.push(PathBuf::from(app).join("Cursor Nightly"));
            dirs.push(PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("Cursor"));
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let cfg = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home.join(".config"));
        dirs.push(cfg.join("Cursor Nightly"));
        dirs.push(cfg.join("Cursor"));
    }
    dirs.into_iter().filter(|p| p.is_dir()).collect()
}

fn scan_ide() -> Result<Vec<ScannedChat>, String> {
    let mut chats = Vec::new();
    let projects = cursor_home().join("projects");
    if projects.is_dir() {
        scan_transcripts(&projects, &mut chats);
    }
    // Classic IDE composer chats (stable Cursor app) that Glass did not claim.
    for user_dir in cursor_user_data_dirs() {
        if user_dir.file_name().and_then(|s| s.to_str()) == Some("Cursor Nightly") {
            continue;
        }
        let db = user_dir.join("User/globalStorage/state.vscdb");
        if !db.is_file() {
            continue;
        }
        match super::composer::list_headers(&db) {
            Ok(headers) => {
                for header in headers {
                    if header.glass_referenced {
                        continue;
                    }
                    chats.push(composer_chat(&db, header, None));
                }
            }
            Err(err) => tracing::warn!(path = %db.display(), error = %err, "composer scan skipped"),
        }
    }
    Ok(chats)
}

fn scan_glass() -> Result<Vec<ScannedChat>, String> {
    let mut chats = Vec::new();
    let transcripts = index_transcripts();
    let dirs = cursor_user_data_dirs();
    if dirs.is_empty() {
        return Ok(chats);
    }
    let mut saw_glass = false;
    for user_dir in dirs {
        let is_nightly = user_dir
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.contains("Nightly"));
        let db = user_dir.join("User/globalStorage/state.vscdb");
        if !db.is_file() {
            continue;
        }
        let headers = match super::composer::list_headers(&db) {
            Ok(h) => h,
            Err(err) => {
                tracing::warn!(path = %db.display(), error = %err, "glass composer scan failed");
                continue;
            }
        };
        for header in headers {
            let treat_as_glass = is_nightly || header.glass_referenced;
            if !treat_as_glass {
                continue;
            }
            saw_glass = true;
            let transcript = transcripts.get(&header.composer_id).cloned();
            chats.push(composer_chat(&db, header, transcript));
        }
    }
    if !saw_glass {
        tracing::info!("no Glass-associated composers in Application Support");
    }
    Ok(chats)
}

fn composer_chat(db: &Path, header: ComposerHeader, transcript: Option<PathBuf>) -> ScannedChat {
    let mtime = file_mtime_ms(db).unwrap_or(0);
    let activity_ms = header
        .last_updated_ms
        .or(header.created_ms)
        .unwrap_or(mtime)
        .max(mtime);
    ScannedChat {
        foreign_id: header.composer_id.clone(),
        title: header.name,
        cwd: header.workspace_path,
        created_ms: header.created_ms,
        activity_ms,
        loader: ChatLoader::Composer {
            db: db.to_path_buf(),
            composer_id: header.composer_id,
            bubble_ids: header.bubble_ids,
            transcript,
        },
        state: header.state,
    }
}

fn scan_cli() -> Result<Vec<ScannedChat>, String> {
    let root = cursor_home().join("chats");
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut chats = Vec::new();
    let buckets = fs::read_dir(&root).map_err(|e| format!("read {}: {e}", root.display()))?;
    for bucket in buckets.flatten() {
        if !bucket.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let sessions = match fs::read_dir(bucket.path()) {
            Ok(s) => s,
            Err(_) => continue,
        };
        for session in sessions.flatten() {
            let dir = session.path();
            if !dir.is_dir() {
                continue;
            }
            if let Some(chat) = cli_chat(&dir) {
                chats.push(chat);
            }
        }
    }
    Ok(chats)
}

fn cli_chat(session_dir: &Path) -> Option<ScannedChat> {
    let meta = super::cli::read_meta(session_dir).unwrap_or(CliMeta {
        title: None,
        cwd: None,
        created_at_ms: None,
        updated_at_ms: None,
        has_conversation: None,
        is_subagent: None,
    });
    if meta.is_subagent == Some(true) {
        return None;
    }
    if meta.has_conversation == Some(false) {
        return None;
    }
    if !session_dir.join("store.db").is_file() {
        return None;
    }
    let session_id = session_dir.file_name()?.to_string_lossy().into_owned();
    let mtime = file_mtime_ms(&session_dir.join("store.db"))
        .or_else(|| file_mtime_ms(&session_dir.join("meta.json")))
        .unwrap_or(0);
    let activity_ms = meta.updated_at_ms.or(meta.created_at_ms).unwrap_or(mtime);
    Some(ScannedChat {
        foreign_id: session_id,
        title: meta.title,
        cwd: meta.cwd,
        created_ms: meta.created_at_ms,
        activity_ms,
        loader: ChatLoader::Cli {
            session_dir: session_dir.to_path_buf(),
        },
        // `meta.json` / `store.db` carry no read marker or run outcome.
        state: ImportedState::default(),
    })
}

fn scan_transcripts(projects: &Path, chats: &mut Vec<ScannedChat>) {
    let Ok(entries) = fs::read_dir(projects) else {
        return;
    };
    for project in entries.flatten() {
        let transcripts = project.path().join("agent-transcripts");
        if !transcripts.is_dir() {
            continue;
        }
        let nested = nested_subagent_ids(&transcripts);
        let cwd = project_slug_to_path(&project.file_name().to_string_lossy());
        let Ok(sessions) = fs::read_dir(&transcripts) else {
            continue;
        };
        for session in sessions.flatten() {
            let dir = session.path();
            if !dir.is_dir() {
                continue;
            }
            let id = dir.file_name().unwrap().to_string_lossy().into_owned();
            if id == "subagents" || nested.contains(&id) {
                continue;
            }
            let jsonl = dir.join(format!("{id}.jsonl"));
            if !jsonl.is_file() || path_is_nested_subagent(&jsonl) {
                continue;
            }
            let mtime = file_mtime_ms(&jsonl).unwrap_or(0);
            chats.push(ScannedChat {
                foreign_id: format!("{}/{}", project.file_name().to_string_lossy(), id),
                title: None,
                cwd: cwd.clone(),
                created_ms: None,
                activity_ms: mtime,
                loader: ChatLoader::Jsonl { path: jsonl },
                // Lifecycle comes from the transcript's trailing `turn_ended`
                // once the body is parsed; there is no read marker on disk.
                state: ImportedState::default(),
            });
        }
    }
}

fn index_transcripts() -> std::collections::HashMap<String, PathBuf> {
    let mut map = std::collections::HashMap::new();
    let projects = cursor_home().join("projects");
    let Ok(entries) = fs::read_dir(projects) else {
        return map;
    };
    for project in entries.flatten() {
        let transcripts = project.path().join("agent-transcripts");
        let nested = nested_subagent_ids(&transcripts);
        let Ok(sessions) = fs::read_dir(&transcripts) else {
            continue;
        };
        for session in sessions.flatten() {
            let dir = session.path();
            let Some(id) = dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if id == "subagents" || nested.contains(id) {
                continue;
            }
            let jsonl = dir.join(format!("{id}.jsonl"));
            if jsonl.is_file() && !path_is_nested_subagent(&jsonl) {
                map.insert(id.to_string(), jsonl);
            }
        }
    }
    map
}

/// UUIDs Cursor stored under `agent-transcripts/<parent>/subagents/*.jsonl`.
/// Those threads also often exist as sibling `agent-transcripts/<uuid>/<uuid>.jsonl`
/// folders — skip both.
fn nested_subagent_ids(transcripts: &Path) -> HashSet<String> {
    let mut ids = HashSet::new();
    let Ok(sessions) = fs::read_dir(transcripts) else {
        return ids;
    };
    for session in sessions.flatten() {
        let sub = session.path().join("subagents");
        if !sub.is_dir() {
            continue;
        }
        let Ok(files) = fs::read_dir(&sub) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                ids.insert(stem.to_string());
            }
        }
    }
    ids
}

/// True when a JSONL lives under a `subagents/` directory (never a parent chat).
pub(crate) fn path_is_nested_subagent(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str() == "subagents")
}

/// Sibling `subagents/*.jsonl` next to an imported parent transcript.
/// These stay off Home — the parent session doc attaches them as viewable
/// children. Does not mint registry chats.
pub(crate) fn sibling_subagent_jsonls(parent_path: &Path) -> Vec<(String, std::path::PathBuf)> {
    let Some(dir) = parent_path.parent() else {
        return Vec::new();
    };
    let sub = if dir.file_name().is_some_and(|n| n == "subagents") {
        dir.to_path_buf()
    } else {
        dir.join("subagents")
    };
    let Ok(files) = fs::read_dir(&sub) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for file in files.flatten() {
        let path = file.path();
        if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if stem.trim().is_empty() {
            continue;
        }
        out.push((stem.to_string(), path));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Best-effort reverse of Cursor's `path.replace('/', '-')` project slug.
pub fn project_slug_to_path(slug: &str) -> Option<String> {
    if slug.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let path = format!("/{}", slug.replace('-', "/"));
    if Path::new(&path).is_dir() {
        return Some(path);
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_source_is_scannable() {
        for source in ImportSource::ALL {
            let preview = preview_source(source);
            assert!(!preview.coming_soon, "{source:?}");
        }
    }

    #[test]
    fn scan_keeps_parent_skips_nested_and_sibling_subagents() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let transcripts = tmp.path().join("proj").join("agent-transcripts");
        let parent = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let child = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
        let parent_dir = transcripts.join(parent);
        std::fs::create_dir_all(parent_dir.join("subagents")).unwrap();
        std::fs::create_dir_all(transcripts.join(child)).unwrap();
        let parent_jsonl = parent_dir.join(format!("{parent}.jsonl"));
        let nested_jsonl = parent_dir.join("subagents").join(format!("{child}.jsonl"));
        let sibling_jsonl = transcripts.join(child).join(format!("{child}.jsonl"));
        let line = r#"{"role":"user","message":{"content":[{"type":"text","text":"hi"}]}}"#;
        std::fs::write(&parent_jsonl, line).unwrap();
        std::fs::write(&nested_jsonl, line).unwrap();
        std::fs::write(&sibling_jsonl, line).unwrap();

        let mut chats = Vec::new();
        scan_transcripts(tmp.path(), &mut chats);
        assert_eq!(chats.len(), 1, "{chats:?}");
        assert_eq!(chats[0].foreign_id, format!("proj/{parent}"));
        assert!(!path_is_nested_subagent(&parent_jsonl));
        assert!(path_is_nested_subagent(&nested_jsonl));
        assert_eq!(
            sibling_subagent_jsonls(&parent_jsonl),
            vec![(child.to_string(), nested_jsonl.clone())]
        );
    }
}
