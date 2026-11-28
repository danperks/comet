//! `SetChatWorkspace`: move a chat this device hosts into a project (space)
//! and/or folder. The registry row gets the new cwd and space in one write;
//! the harness side is retargeted by the caller.

use std::path::{Component, Path};

use zeron_proto::set_workspace::SetChatWorkspaceResult;

use super::WorkspaceHost;
use crate::EngineError;

impl WorkspaceHost {
    /// `path`: an absolute folder on this device (`~/` expands). `space_id`:
    /// one of this device's projects. With both, the folder must sit inside
    /// the project (a subfolder or worktree), else the project root is used.
    /// With only a path, the project is the one at that folder (or its
    /// linked worktree's checkout root), created when missing.
    pub fn set_chat_workspace(
        &self,
        chat_id: &str,
        path: Option<&str>,
        space_id: Option<&str>,
    ) -> Result<SetChatWorkspaceResult, EngineError> {
        let fail = |message: String| EngineError::Other(message);
        let device_id = self.inner.config.device_id.clone();
        let chat = self
            .chat(chat_id)?
            .ok_or_else(|| fail(format!("no such chat: {chat_id}")))?;
        if chat.device_id != device_id {
            return Err(fail(
                "this chat is hosted on another device; set_workspace only moves chats within their host".into(),
            ));
        }
        let path = path.map(str::trim).filter(|p| !p.is_empty());
        let space_id = space_id.map(str::trim).filter(|s| !s.is_empty());
        let resolved = path.map(resolve_local_dir).transpose().map_err(fail)?;

        let (space_id, cwd, created) = match space_id {
            Some(id) => {
                let space = self
                    .space(id)?
                    .ok_or_else(|| fail(format!("no such project: {id}")))?;
                if space.device_id != device_id {
                    return Err(fail(format!(
                        "project {} is on another device",
                        space.display_name()
                    )));
                }
                let cwd = match resolved {
                    Some(dir) if inside(Path::new(&dir), &space.path) => dir,
                    _ => space.path.clone(),
                };
                (space.id, cwd, false)
            }
            None => {
                let dir = resolved.ok_or_else(|| fail("path or spaceId is required".into()))?;
                let before: Vec<String> = self.read_spaces()?.into_iter().map(|s| s.id).collect();
                let id = self.space_for_path(&dir)?;
                let created = !before.contains(&id);
                (id, dir, created)
            }
        };
        let name = self
            .space(&space_id)?
            .map(|space| space.display_name().to_owned())
            .unwrap_or_default();
        if !self.mutate(|doc| doc.set_chat_workspace(chat_id, &cwd, &space_id))? {
            return Err(fail(format!("no such chat: {chat_id}")));
        }
        Ok(SetChatWorkspaceResult {
            chat_id: chat_id.to_owned(),
            space_id,
            cwd,
            created,
            name,
        })
    }
}

/// An existing directory on this device, canonical. Absolute (or `~/…`) and
/// free of `..`, so what the agent names is what gets bound.
fn resolve_local_dir(raw: &str) -> Result<String, String> {
    let expanded = match raw.strip_prefix("~/").or((raw == "~").then_some("")) {
        Some(rest) => {
            let home = std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .ok_or_else(|| "cannot expand ~: HOME is not set".to_owned())?;
            Path::new(&home).join(rest)
        }
        None => Path::new(raw).to_path_buf(),
    };
    if !expanded.is_absolute() {
        return Err(format!("path must be absolute: {raw}"));
    }
    if expanded.components().any(|c| c == Component::ParentDir) {
        return Err(format!("path must not contain ..: {raw}"));
    }
    let meta = std::fs::metadata(&expanded).map_err(|_| format!("path does not exist: {raw}"))?;
    if !meta.is_dir() {
        return Err(format!("path is not a directory: {raw}"));
    }
    let canonical =
        std::fs::canonicalize(&expanded).map_err(|e| format!("cannot resolve {raw}: {e}"))?;
    Ok(canonical.to_string_lossy().into_owned())
}

fn inside(path: &Path, root: &str) -> bool {
    let root = Path::new(root);
    path.starts_with(root)
        || std::fs::canonicalize(root)
            .ok()
            .is_some_and(|root| path.starts_with(root))
}
