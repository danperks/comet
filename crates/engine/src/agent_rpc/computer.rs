//! Computer-use RPCs: approval-gated desktop control for `zeron mcp`.
//!
//! Every method that looks at or drives the desktop names its chat and is
//! refused unless the user approved that chat on this device. That check is
//! here as well as in the MCP server's gate, because the IPC socket is open
//! to any local process, not only to `zeron mcp`. `ComputerUnlock` is the one
//! way to ask; nothing on this surface grants (see
//! [`crate::computer_use::approval`]).

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use zeron_proto::computer_use::{
    ComputerActionRequest, ComputerRegion, ComputerUnlockStatus, normalize_reason,
};
use zeron_rpc::{RpcError, RpcReply, methods, parse_params};

use super::AgentHubs;
use crate::computer_use::approval::Decision;
use crate::computer_use::{ComputerApprovals, ComputerClaim, ComputerUse};

/// How long an unlock waits for the user before reporting no answer.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How often a waiting unlock checks that its turn is still running.
const TURN_POLL: Duration = Duration::from_millis(500);
/// How long `ComputerWait` parks when the caller does not say.
const DEFAULT_WAIT_MS: i64 = 120_000;
/// Ceiling on one `ComputerWait` call; the tool tells its caller to call
/// again if the desktop is still busy.
const MAX_WAIT_MS: i64 = 600_000;

/// The desktop and who may use it. Cheap to clone.
#[derive(Clone)]
pub struct ComputerHub {
    pub desktop: Arc<ComputerUse>,
    pub approvals: ComputerApprovals,
}

impl Default for ComputerHub {
    fn default() -> Self {
        Self {
            desktop: ComputerUse::new(),
            approvals: ComputerApprovals::default(),
        }
    }
}

impl ComputerHub {
    pub fn load(data_dir: &std::path::Path) -> Self {
        crate::computer_use::desktop_socket::serve(data_dir);
        Self {
            desktop: ComputerUse::new(),
            approvals: ComputerApprovals::load(data_dir),
        }
    }
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::COMPUTER_USE_STATUS
            | methods::COMPUTER_UNLOCK
            | methods::COMPUTER_WAIT
            | methods::COMPUTER_RELEASE
            | methods::COMPUTER_SCREENSHOT
            | methods::COMPUTER_ACT
            | methods::COMPUTER_APPS
            | methods::WATCH_COMPUTER_USE
    )
}

/// Who is asking. The holder id names one MCP server process (one agent);
/// the chat is what the user approved.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(default)]
    holder_id: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    timeout_ms: Option<i64>,
    #[serde(default)]
    display_id: Option<u32>,
    #[serde(default)]
    region: Option<ComputerRegion>,
}

impl Params {
    fn chat_id(&self) -> Option<&str> {
        self.chat_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
    }
}

/// The refusal for a chat the user has not approved on this device.
fn not_approved() -> RpcError {
    RpcError::Failed(
        "computer use is not approved for this chat: call unlock_computer_use and wait for the \
         user to approve it in Zeron on the machine that hosts the chat"
            .into(),
    )
}

fn require_approved(hub: &ComputerHub, params: &Params) -> Result<(), RpcError> {
    match params.chat_id() {
        Some(chat_id) if hub.approvals.is_approved(chat_id) => Ok(()),
        _ => Err(not_approved()),
    }
}

pub async fn handle(
    hubs: &AgentHubs,
    method: &str,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let hub = &hubs.computer;
    match method {
        methods::COMPUTER_USE_STATUS => {
            let p: Params = parse_params(params)?;
            let permissions = hub.desktop.permissions();
            RpcReply::value(&serde_json::json!({
                "permissions": permissions,
                "ready": permissions.is_ready(),
                "blocked": permissions.blocking_message(),
                "displays": zeron_capture::available_displays().await.unwrap_or_default(),
                "approved": p.chat_id().is_some_and(|id| hub.approvals.is_approved(id)),
                "holder": hub.desktop.current_holder(None),
            }))
        }
        methods::COMPUTER_UNLOCK => {
            let p: Params = parse_params(params)?;
            let status = unlock(hubs, &p).await?;
            RpcReply::value(&status)
        }
        methods::WATCH_COMPUTER_USE => Ok(RpcReply::Stream(super::watch_stream(
            hub.approvals.subscribe(),
        ))),
        methods::COMPUTER_RELEASE => {
            let p: Params = parse_params(params)?;
            let holder = p
                .holder_id
                .ok_or_else(|| RpcError::BadParams("holderId is required".into()))?;
            hub.desktop.release(&holder);
            RpcReply::value(&serde_json::json!({}))
        }
        methods::COMPUTER_WAIT => {
            let p: Params = parse_params(params)?;
            require_approved(hub, &p)?;
            let timeout_ms = p.timeout_ms.unwrap_or(DEFAULT_WAIT_MS).min(MAX_WAIT_MS);
            let outcome = hub
                .desktop
                .wait_free(p.holder_id.as_deref(), timeout_ms)
                .await;
            RpcReply::value(&outcome)
        }
        methods::COMPUTER_SCREENSHOT => {
            let p: Params = parse_params(params)?;
            if let Some(region) = p.region {
                region.validate().map_err(RpcError::BadParams)?;
            }
            require_approved(hub, &p)?;
            let shot = hub
                .desktop
                .capture(p.display_id, p.region)
                .await
                .map_err(RpcError::Failed)?;
            RpcReply::value(&shot)
        }
        methods::COMPUTER_ACT => {
            // Validate first: a malformed batch says what is wrong with it
            // whether or not the chat is approved.
            let request =
                ComputerActionRequest::from_arguments(&params).map_err(RpcError::BadParams)?;
            let p: Params = serde_json::from_value(params).unwrap_or_default();
            require_approved(hub, &p)?;
            // An acting batch takes the desktop lease under the holder id, so
            // two agents cannot interleave clicks.
            let claim = p.holder_id.clone().map(|holder| ComputerClaim {
                holder,
                chat_id: p.chat_id().map(str::to_owned),
            });
            let outcome = hub
                .desktop
                .run(&request, claim.as_ref())
                .await
                .map_err(RpcError::Failed)?;
            RpcReply::value(&outcome)
        }
        methods::COMPUTER_APPS => {
            let p: Params = parse_params(params)?;
            require_approved(hub, &p)?;
            let apps = hub
                .desktop
                .apps(p.display_id)
                .await
                .map_err(RpcError::Failed)?;
            RpcReply::value(&serde_json::json!({ "apps": apps }))
        }
        other => Err(RpcError::UnknownMethod(other.to_owned())),
    }
}

/// `ComputerUnlock`: granted at once for an approved chat; otherwise a request
/// the host's desktop UI answers, while the chat's turn is still running.
async fn unlock(hubs: &AgentHubs, p: &Params) -> Result<ComputerUnlockStatus, RpcError> {
    let hub = &hubs.computer;
    let chat_id = p
        .chat_id()
        .ok_or_else(|| RpcError::BadParams("chatId is required".into()))?;
    let holder = p.holder_id.as_deref();
    if hub.approvals.is_approved(chat_id) {
        return Ok(hub.desktop.unlock(holder));
    }
    let reason = normalize_reason(p.reason.as_deref()).map_err(RpcError::BadParams)?;
    hubs.workspace()?
        .chat(chat_id)
        .map_err(|e| RpcError::Failed(e.to_string()))?
        .ok_or_else(|| RpcError::Failed("unknown chat".into()))?;
    let sessions = hubs.runs()?;
    if !sessions.turn_in_flight(chat_id) {
        return Err(RpcError::Failed(
            "computer-use approval can only be requested while this chat's turn is running".into(),
        ));
    }

    let (guard, mut decision) = hub.approvals.request(chat_id, &reason, crate::now_ms());
    let deadline = tokio::time::sleep(ANSWER_TIMEOUT);
    tokio::pin!(deadline);
    let refused = loop {
        tokio::select! {
            answered = &mut decision => {
                break match answered {
                    Ok(Decision::Approved) => None,
                    Ok(Decision::Denied) => Some("the user denied computer use for this chat"),
                    Err(_) => Some("the approval request was withdrawn"),
                };
            }
            () = &mut deadline => {
                break Some("the user did not answer within 10 minutes");
            }
            () = tokio::time::sleep(TURN_POLL) => {
                if !sessions.turn_in_flight(chat_id) {
                    break Some("the turn ended before the user answered");
                }
            }
        }
    };
    drop(guard);
    Ok(match refused {
        None => hub.desktop.unlock(holder),
        Some(reason) => ComputerUnlockStatus {
            granted: false,
            reason: Some(reason.to_owned()),
            other: None,
        },
    })
}
