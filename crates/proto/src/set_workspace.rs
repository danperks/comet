//! `set_workspace`: move a chat to another project (space) or folder on its
//! host device.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetChatWorkspaceResult {
    pub chat_id: String,
    pub space_id: String,
    /// The folder the chat's next turn runs in (canonical).
    pub cwd: String,
    /// True when this call created the project (vs binding an existing one).
    pub created: bool,
    /// The project's display name (rename, else folder name).
    pub name: String,
}
