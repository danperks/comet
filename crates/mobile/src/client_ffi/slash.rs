//! The composer's `/` menu (`zc::slash`): the token under the caret, the
//! chat's agent commands asked of its host, and the draft after a pick.
//! Offsets are UTF-16 code units, like a text view's selection.

use std::sync::Arc;

use zeron_client as zc;

use super::{CoreClient, CoreResult, on_runtime};

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SlashCommandRow {
    pub name: String,
    /// Description and argument hint on one line.
    pub subtitle: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SlashMenuView {
    /// The `/…` span a pick replaces.
    pub start: u32,
    pub end: u32,
    pub query: String,
    pub rows: Vec<SlashCommandRow>,
    /// The agent's list isn't known yet: call `load()`.
    pub loading: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SlashEdit {
    pub text: String,
    pub cursor: u32,
}

/// One chat's slash catalog; lives as long as its screen.
#[derive(uniffi::Object)]
pub struct SlashMenuSource(Arc<zc::slash::SlashCatalog>);

#[uniffi::export]
impl CoreClient {
    pub fn slash_menu(&self, chat_id: String) -> Arc<SlashMenuSource> {
        Arc::new(SlashMenuSource(Arc::new(zc::slash::SlashCatalog::new(
            self.client.clone(),
            chat_id,
        ))))
    }
}

#[uniffi::export]
impl SlashMenuSource {
    /// The menu for `text` with the caret at `cursor`, or `None` when the
    /// caret isn't in a `/` token (or the chat can't offer commands).
    pub fn menu(&self, text: String, cursor: u32) -> Option<SlashMenuView> {
        let menu = self.0.menu(&text, cursor as usize)?;
        Some(SlashMenuView {
            start: menu.token.start as u32,
            end: menu.token.end as u32,
            query: menu.token.query,
            rows: menu
                .rows
                .iter()
                .map(|c| SlashCommandRow {
                    name: c.name.clone(),
                    subtitle: zc::slash::subtitle(c),
                })
                .collect(),
            loading: menu.loading,
        })
    }

    /// Ask the chat's host for its agent's commands (from memory once known).
    /// Throws when the host can't answer; the next call asks again.
    pub async fn load(&self) -> CoreResult<()> {
        let catalog = self.0.clone();
        on_runtime(async move { catalog.load().await.map(drop) }).await
    }

    /// `text` with `/name ` written over the token at `cursor`.
    pub fn accept(&self, text: String, cursor: u32, name: String) -> Option<SlashEdit> {
        let token = zc::slash::token(&text, cursor as usize)?;
        let edit = zc::slash::accept(&text, &token, &name)?;
        Some(SlashEdit {
            text: edit.text,
            cursor: edit.cursor as u32,
        })
    }
}
