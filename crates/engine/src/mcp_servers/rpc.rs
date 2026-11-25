//! The MCP settings RPC surface (`zeron_proto::mcp::methods`).

use serde::Deserialize;
use zeron_proto::mcp::{McpSecretPatch, McpServerPublic, methods};
use zeron_proto::slack_link::{UnfurlSlackLinkParams, methods as slack_methods};
use zeron_rpc::{RpcError, RpcReply, parse_params};

use super::McpStore;
use crate::EngineRpc;

impl EngineRpc {
    /// Share the engine core's MCP store with this RPC surface.
    pub fn with_mcp(mut self, mcp: McpStore) -> Self {
        self.mcp = Some(mcp);
        self
    }

    pub fn mcp(&self) -> Result<&McpStore, RpcError> {
        self.mcp
            .as_ref()
            .ok_or_else(|| RpcError::Failed("MCP settings are not available on this engine".into()))
    }
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::LIST_MCP_SERVERS
            | methods::UPSERT_MCP_SERVER
            | methods::DELETE_MCP_SERVER
            | methods::SET_MCP_SERVER_ENABLED
            | methods::TEST_MCP_SERVER
            | methods::START_MCP_OAUTH
            | methods::COMPLETE_MCP_OAUTH
            | methods::POLL_MCP_OAUTH
            | methods::REFRESH_MCP_OAUTH
            | methods::REVOKE_MCP_OAUTH
            | methods::IMPORT_MCP_SERVERS
            | slack_methods::UNFURL_SLACK_LINK
    )
}

/// Every settings method is relay-forwardable: servers are managed on the
/// device that runs the agents, whichever device the Settings page is open
/// on. A Slack preview is asked of the composer's own engine.
pub fn forwardable(method: &str) -> bool {
    handles(method) && method != slack_methods::UNFURL_SLACK_LINK
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdParams {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetEnabledParams {
    id: String,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpsertParams {
    server: McpServerPublic,
    #[serde(default)]
    secrets: McpSecretPatch,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompleteOAuthParams {
    id: String,
    code: String,
}

pub async fn handle_rpc(
    store: &McpStore,
    method: &str,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let failed = RpcError::Failed;
    match method {
        // Cached state only: explicit refresh actions own every probe.
        methods::LIST_MCP_SERVERS => RpcReply::value(&store.list()),
        methods::UPSERT_MCP_SERVER => {
            let p: UpsertParams = parse_params(params)?;
            RpcReply::value(&store.upsert(p.server, p.secrets).map_err(failed)?)
        }
        methods::DELETE_MCP_SERVER => {
            let p: IdParams = parse_params(params)?;
            store.delete(&p.id).map_err(failed)?;
            RpcReply::value(&serde_json::json!({ "ok": true }))
        }
        methods::SET_MCP_SERVER_ENABLED => {
            let p: SetEnabledParams = parse_params(params)?;
            RpcReply::value(&store.set_enabled(&p.id, p.enabled).map_err(failed)?)
        }
        methods::TEST_MCP_SERVER => {
            let p: IdParams = parse_params(params)?;
            RpcReply::value(&store.test(&p.id).await.map_err(failed)?)
        }
        methods::START_MCP_OAUTH => {
            let p: IdParams = parse_params(params)?;
            RpcReply::value(&store.start_oauth(&p.id).await.map_err(failed)?)
        }
        methods::COMPLETE_MCP_OAUTH => {
            let p: CompleteOAuthParams = parse_params(params)?;
            RpcReply::value(&store.complete_oauth(&p.id, &p.code).await.map_err(failed)?)
        }
        methods::POLL_MCP_OAUTH => {
            let p: IdParams = parse_params(params)?;
            RpcReply::value(&store.poll_oauth(&p.id).await.map_err(failed)?)
        }
        methods::REFRESH_MCP_OAUTH => {
            let p: IdParams = parse_params(params)?;
            RpcReply::value(&store.refresh_oauth(&p.id).await.map_err(failed)?)
        }
        methods::REVOKE_MCP_OAUTH => {
            let p: IdParams = parse_params(params)?;
            RpcReply::value(&store.revoke_oauth(&p.id).await.map_err(failed)?)
        }
        methods::IMPORT_MCP_SERVERS => {
            let imported = store.import_from_disk().map_err(failed)?;
            RpcReply::value(&serde_json::json!({
                "imported": imported,
                "servers": store.list(),
            }))
        }
        slack_methods::UNFURL_SLACK_LINK => {
            let p: UnfurlSlackLinkParams = parse_params(params)?;
            RpcReply::value(&store.unfurl_slack_link(&p.url).await.map_err(failed)?)
        }
        other => Err(RpcError::UnknownMethod(other.to_string())),
    }
}
