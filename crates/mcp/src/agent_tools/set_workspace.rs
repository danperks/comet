//! `set_workspace`: move this chat into a project or folder on its host.
//!
//! The reply spells out what moving costs: the current turn keeps its folder,
//! and the next turn is a fresh agent session in the new one (harness resume
//! is folder-scoped), which can catch up with `read_chat` on this chat.

use serde_json::{Value, json};
use zeron_rpc::methods;

use crate::tools::{ToolDef, Tools};

pub const NAME: &str = "set_workspace";

pub fn def() -> ToolDef {
    ToolDef {
        name: NAME,
        description: "Move this chat to a project or folder on the machine it runs on. Use it when the user wants to work in a repo or folder, especially if this chat started with no project (Home). Give project (a project id, path or name from list_projects) and/or path (an absolute folder; a folder with no project becomes one). This turn keeps the folder it started in, so do not read or write paths in the new folder yet. The next turn runs there as a fresh agent session without this conversation in context; before ending your turn, tell the user what you set up, and the next session can call read_chat on this chat to catch up.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "project": {
                    "type": "string",
                    "description": "Project id, path, or name (see list_projects). Must be on this chat's machine."
                },
                "path": {
                    "type": "string",
                    "description": "Absolute folder on this chat's machine (~/ allowed). With project, a folder inside it (e.g. a worktree)."
                }
            }
        }),
    }
}

pub async fn call(tools: &Tools, args: Value) -> Result<Value, String> {
    let chat_id = tools.zeron.origin().chat_id.clone().ok_or(
        "set_workspace needs the chat it runs in (ZERON_CHAT_ID), which only a server Zeron starts for a chat has",
    )?;
    let text = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let (project, path) = (text("project"), text("path"));
    if project.is_none() && path.is_none() {
        return Err("project or path is required".into());
    }
    let mut params = json!({ "chatId": chat_id });
    if let Some(project) = project {
        let space = tools
            .zeron
            .resolve_space(&project)
            .await
            .map_err(|e| e.to_string())?;
        params["spaceId"] = json!(space.id);
    }
    if let Some(path) = path {
        params["path"] = json!(path);
    }
    let result = tools
        .zeron
        .call(methods::SET_CHAT_WORKSPACE, params)
        .await
        .map_err(|e| e.to_string())?;
    let verb = if result["created"] == true {
        "Created project"
    } else {
        "Moved to project"
    };
    Ok(json!({
        "chatId": result["chatId"],
        "projectId": result["spaceId"],
        "project": result["name"],
        "cwd": result["cwd"],
        "created": result["created"],
        "note": format!(
            "{verb} {} at {}. This turn keeps its old folder; the next turn runs there as a fresh agent session (it can read_chat this chat to catch up).",
            result["name"].as_str().unwrap_or(""),
            result["cwd"].as_str().unwrap_or(""),
        ),
    }))
}
