//! Bind an imported chat's cwd to one of this device's spaces.

use zeron_proto::Space;

use super::{ImportSource, imported_chat_id};
use crate::EngineError;
use crate::repos::home_dir;
use crate::workspace_host::WorkspaceHost;

/// Last path segments too generic to mint (or match) a space by.
const GENERIC_FOLDER_KEYS: &[&str] = &[
    "cloud",
    "home",
    "tmp",
    "temp",
    "untitled",
    "workspace",
    "project",
    "repo",
    "src",
    "code",
    "git",
    "www",
    "app",
];

/// The space an imported chat belongs in: an exact path match on this device,
/// else a same-named project folder on this device, else a new space for a
/// real project directory. `None` leaves the chat project-less.
///
/// Only this device's spaces qualify — a space fixes the host device, and an
/// imported transcript's follow-ups belong on the machine that ran it.
pub(super) fn match_or_create_space(
    workspace: &WorkspaceHost,
    device_id: &str,
    cwd: Option<&str>,
) -> Result<Option<String>, EngineError> {
    let Some(cwd) = cwd.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let spaces: Vec<Space> = workspace
        .read_spaces()?
        .into_iter()
        .filter(|s| s.device_id == device_id)
        .collect();
    if let Some(space) = spaces.iter().find(|s| paths_equal(&s.path, cwd)) {
        return Ok(Some(space.id.clone()));
    }
    if let Some(key) = folder_key(cwd).filter(|k| folder_key_is_project(k))
        && let Some(space) = spaces
            .iter()
            .filter(|s| folder_key(&s.path).as_deref() == Some(key.as_str()))
            .min_by_key(|s| s.created_at)
    {
        return Ok(Some(space.id.clone()));
    }
    if !cwd_can_mint_space(cwd) {
        return Ok(None);
    }
    let space_id = imported_chat_id(device_id, ImportSource::CursorIde, &format!("space:{cwd}"));
    let git_detected = std::path::Path::new(cwd).join(".git").exists();
    workspace.create_space(&space_id, device_id, cwd, None, git_detected)?;
    Ok(Some(space_id))
}

/// Mint only for a real project directory — not `$HOME`, `/tmp`, `src`, `cloud`.
fn cwd_can_mint_space(cwd: &str) -> bool {
    if !std::path::Path::new(cwd).is_dir() {
        return false;
    }
    if home_dir()
        .to_str()
        .is_some_and(|home| paths_equal(cwd, home))
    {
        return false;
    }
    folder_key(cwd).is_some_and(|key| folder_key_is_project(&key))
}

/// Lowercased last path segment: `/Users/you/everysphere` → `everysphere`.
fn folder_key(path: &str) -> Option<String> {
    let key = path
        .trim()
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()?
        .trim()
        .to_ascii_lowercase();
    (!key.is_empty() && key != "." && key != "..").then_some(key)
}

fn folder_key_is_project(key: &str) -> bool {
    !key.is_empty() && !GENERIC_FOLDER_KEYS.contains(&key)
}

fn paths_equal(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_keys_are_last_segments() {
        assert_eq!(
            folder_key("/Users/you/everysphere/").as_deref(),
            Some("everysphere")
        );
        assert_eq!(folder_key("C:\\code\\Zeron").as_deref(), Some("zeron"));
        assert_eq!(folder_key(""), None);
        assert!(!folder_key_is_project("src"));
        assert!(folder_key_is_project("everysphere"));
    }

    #[test]
    fn generic_cwd_does_not_mint_a_space() {
        assert!(!cwd_can_mint_space("/tmp"), "/tmp is a junk slug");
        assert!(!cwd_can_mint_space("/var/folders/xx/cloud"));
        assert!(!cwd_can_mint_space(""));
        if let Some(home) = home_dir().to_str() {
            assert!(!cwd_can_mint_space(home), "user home is not a space");
        }
        assert!(
            cwd_can_mint_space(env!("CARGO_MANIFEST_DIR")),
            "real crate dir is a project folder"
        );
    }
}
