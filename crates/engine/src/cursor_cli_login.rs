//! The `cursor-agent` CLI's login on this device, relay-forwardable so
//! Settings → Agents → Cursor can sign in the CLI on any machine. The link
//! goes back to the asking device, which opens it in its browser.

use serde::{Deserialize, Serialize};
use zeron_rpc::{RpcError, RpcReply};

pub use zeron_harness::cursor_cli_login::CliLoginStatus;

pub mod methods {
    /// `{}` → [`super::CliLoginStatus`].
    pub const GET_CURSOR_CLI_LOGIN: &str = "GetCursorCliLogin";
    /// `{}` → [`super::CliLoginStarted`]; poll `GetCursorCliLogin` after.
    pub const START_CURSOR_CLI_LOGIN: &str = "StartCursorCliLogin";
    /// `{}` → `{}`: the started login given up.
    pub const CANCEL_CURSOR_CLI_LOGIN: &str = "CancelCursorCliLogin";
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CliLoginStarted {
    pub url: String,
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::GET_CURSOR_CLI_LOGIN
            | methods::START_CURSOR_CLI_LOGIN
            | methods::CANCEL_CURSOR_CLI_LOGIN
    )
}

pub fn forwardable(method: &str) -> bool {
    handles(method)
}

pub async fn handle_rpc(method: &str) -> Result<RpcReply, RpcError> {
    match method {
        methods::GET_CURSOR_CLI_LOGIN => {
            RpcReply::value(&zeron_harness::cursor_cli_login::status().await)
        }
        methods::START_CURSOR_CLI_LOGIN => {
            let url = zeron_harness::cursor_cli_login::start_login()
                .await
                .map_err(RpcError::Failed)?;
            RpcReply::value(&CliLoginStarted { url })
        }
        methods::CANCEL_CURSOR_CLI_LOGIN => {
            zeron_harness::cursor_cli_login::cancel_login();
            RpcReply::value(&serde_json::json!({}))
        }
        _ => Err(RpcError::UnknownMethod(method.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_the_cli_login_is_forwarded_and_answered() {
        assert!(handles(methods::CANCEL_CURSOR_CLI_LOGIN));
        assert!(forwardable(methods::CANCEL_CURSOR_CLI_LOGIN));
        assert!(!handles("CancelAgentLogin"));
    }
}
