//! Move a chat to another project: its folder and its space in one write, so
//! no device ever folds a row whose cwd sits in one project and whose space
//! names another.

use super::*;

impl RegistryDoc {
    /// `false` when the chat row does not exist.
    pub fn set_chat_workspace(
        &mut self,
        chat_id: &str,
        cwd: &str,
        space_id: &str,
    ) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([("cwd", json!(cwd)), ("spaceId", json!(space_id))]),
        );
        Ok(true)
    }
}
