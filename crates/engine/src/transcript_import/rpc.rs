//! Settings → Import RPCs. All three read this machine's provider stores, so
//! clients call them over local IPC only. The work runs on a blocking thread:
//! scans walk directories and open SQLite stores.

use serde::Deserialize;
use zeron_rpc::{RpcError, RpcReply, parse_params};

use super::{
    ImportRequest, ImportSource, apply_import, clear_imported, preview_source, scan_source,
};
use crate::doc_host::DocHost;
use crate::uploads::Uploads;
use crate::workspace_host::WorkspaceHost;

pub mod methods {
    /// Scan one local store. `{ source, range?, sinceDate?, sinceMs? }` →
    /// `ImportPreview` (counts filtered by the cutoff).
    pub const PREVIEW_IMPORT: &str = "PreviewImport";
    /// Import one source into the current workspace. Same params →
    /// `ImportResult`.
    pub const IMPORT_CHATS: &str = "ImportChats";
    /// Delete the chats one importer created. `{ source }` →
    /// `ClearImportedResult`.
    pub const CLEAR_IMPORTED: &str = "ClearImported";
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::PREVIEW_IMPORT | methods::IMPORT_CHATS | methods::CLEAR_IMPORTED
    )
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClearParams {
    source: ImportSource,
}

pub async fn handle_rpc(
    workspace: &WorkspaceHost,
    docs: &DocHost,
    uploads: &Uploads,
    method: &str,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let joined = |e: tokio::task::JoinError| RpcError::Failed(e.to_string());
    match method {
        methods::PREVIEW_IMPORT => {
            let p: ImportRequest = parse_params(params)?;
            let preview = tokio::task::spawn_blocking(move || {
                let cutoff = p.cutoff_ms(crate::now_ms());
                let mut preview = preview_source(p.source);
                if let Ok(chats) = scan_source(p.source) {
                    let within = chats.iter().filter(|c| c.within_cutoff(cutoff));
                    preview.chat_count = within.clone().count();
                    preview.last_activity_ms = within.map(|c| c.activity_ms).max();
                }
                preview
            })
            .await
            .map_err(joined)?;
            RpcReply::value(&preview)
        }
        methods::IMPORT_CHATS => {
            let p: ImportRequest = parse_params(params)?;
            let (workspace, docs, uploads) = (workspace.clone(), docs.clone(), uploads.clone());
            let result = tokio::task::spawn_blocking(move || {
                let cutoff = p.cutoff_ms(crate::now_ms());
                let chats = scan_source(p.source).map_err(RpcError::Failed)?;
                Ok::<_, RpcError>(apply_import(
                    &workspace, &docs, &uploads, p.source, &chats, cutoff,
                ))
            })
            .await
            .map_err(joined)??;
            RpcReply::value(&result)
        }
        methods::CLEAR_IMPORTED => {
            let p: ClearParams = parse_params(params)?;
            let workspace = workspace.clone();
            let result = tokio::task::spawn_blocking(move || {
                clear_imported(&workspace, p.source).map_err(|e| RpcError::Failed(e.to_string()))
            })
            .await
            .map_err(joined)??;
            RpcReply::value(&result)
        }
        other => Err(RpcError::UnknownMethod(other.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript_import::ImportRange;

    #[test]
    fn handles_exactly_the_import_methods() {
        for m in [
            methods::PREVIEW_IMPORT,
            methods::IMPORT_CHATS,
            methods::CLEAR_IMPORTED,
        ] {
            assert!(handles(m), "{m}");
        }
        assert!(!handles("ImportLocalWorkspace"));
        assert!(!handles("LocalImportStatus"));
        assert!(!handles("SyncCloudAgents"));
    }

    #[test]
    fn params_take_kebab_ids_and_camel_keys() {
        let req: ImportRequest = parse_params(serde_json::json!({
            "source": "cursor-glass",
            "range": "days30",
            "sinceDate": "2026-08-01",
            "sinceMs": 5,
        }))
        .expect("import request");
        assert_eq!(req.source, ImportSource::CursorGlass);
        assert_eq!(req.range, Some(ImportRange::Days30));
        assert_eq!(req.since_date.as_deref(), Some("2026-08-01"));
        assert_eq!(req.since_ms, Some(5));
        let bare: ImportRequest =
            parse_params(serde_json::json!({ "source": "claude-code" })).expect("bare request");
        assert_eq!(bare.range, None);
        let clear: ClearParams =
            parse_params(serde_json::json!({ "source": "codex" })).expect("clear params");
        assert_eq!(clear.source, ImportSource::Codex);
        assert!(
            parse_params::<ClearParams>(serde_json::json!({ "source": "cursor-cloud" })).is_err()
        );
    }
}
