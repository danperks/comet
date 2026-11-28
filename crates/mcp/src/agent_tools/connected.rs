//! Tell the engine this server's agent connected to it.
//!
//! An agent session can come up without Zeron's server and say nothing: the
//! agent failed to start it (cursor-agent drops a stdio server that has not
//! answered `initialize` within 60s, and its sandboxed launch of this binary
//! has been measured at 52s on a loaded machine), the session opened anyway,
//! and every turn ran without the tools. The engine cannot see that from its
//! side of the agent, so the server reports in: the engine puts a token for
//! the run in this process's environment
//! ([`zeron_proto::McpServer::RUN_ENV`]) and the server sends it back once
//! the agent has finished the MCP handshake. A session the engine does not
//! hear from is restarted.
//!
//! The handshake's end is the agent's `notifications/initialized`, not this
//! server's answer to `initialize`: an agent that gave up on a slow start
//! has stopped reading by the time that answer is written. A `tools/list`
//! counts too, for a client that skips the notification. Agents connect as
//! the session opens but may not list until a prompt needs the tools
//! (cursor-agent), so the listing alone would come too late.
//!
//! Tools the engine serves itself ([`crate::http`]) have no process to put
//! the token in: the engine names the run on its grant ([`expect`]), and any
//! message past the opening `initialize` is the agent having the server. A
//! runtime started ahead of its run (a new chat's warm start) connects
//! before there is a run to name, so a run named afterwards is reported at
//! once.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde_json::json;
use zeron_rpc::{RpcError, methods};

use crate::tools::Tools;
use crate::zeron::Zeron;

/// Waits before each try: the engine may be restarting under the agent.
const TRIES: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_secs(2),
    Duration::from_secs(10),
];

/// The run's token until it has been sent, and whether the agent has
/// connected yet.
#[derive(Default)]
pub struct Report {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    run: Option<String>,
    connected: bool,
}

impl Report {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Owe the engine a report for `run` (none: nothing is sent). `true`
    /// when the agent has already connected.
    pub fn arm(&self, run: Option<String>) -> bool {
        let mut state = self.state();
        state.run = run.map(|run| run.trim().to_owned()).filter(|run| !run.is_empty());
        state.connected
    }

    /// The agent has connected: the run to report, if one is still owed.
    fn take(&self) -> Option<String> {
        let mut state = self.state();
        state.connected = true;
        state.run.take()
    }
}

/// The engine started `run` on tools it serves: owe it the report. An agent
/// that connected before the run was named is reported now.
pub fn expect(tools: &Tools, run: &str) {
    if tools.agent.report.arm(Some(run.to_owned())) {
        reached(tools);
    }
}

/// The agent finished the handshake (or already uses the server): report
/// it, once, off the reply's path.
pub fn reached(tools: &Tools) {
    let Some(chat) = tools.zeron.origin().chat_id.clone() else {
        return;
    };
    let Some(run) = tools.agent.report.take() else {
        return;
    };
    let zeron = tools.zeron.clone();
    tokio::spawn(async move { deliver(&zeron, &chat, &run).await });
}

async fn deliver(zeron: &Zeron, chat: &str, run: &str) {
    for wait in TRIES {
        tokio::time::sleep(wait).await;
        match zeron
            .call_rpc(methods::MCP_CONNECTED, json!({ "chatId": chat, "run": run }))
            .await
        {
            Ok(_) => return,
            // An engine from before this check: nobody is waiting to hear.
            Err(RpcError::UnknownMethod(_)) => return,
            Err(err) => tracing::debug!(error = %err, "mcp: connection report not delivered"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};
    use tokio::sync::mpsc;
    use zeron_rpc::methods;

    use super::super::tests::{Engine, tools_with};
    use crate::jsonrpc::route;
    use crate::tools::Tools;
    use crate::zeron::Origin;

    fn chat() -> Origin {
        Origin {
            chat_id: Some("chat-1".into()),
            device_id: Some("dev-local".into()),
            side_chats_only: false,
            waits_on_background: false,
            delegation: Default::default(),
        }
    }

    fn reports(engine: &Engine) -> Vec<Value> {
        engine
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(method, _)| method == methods::MCP_CONNECTED)
            .map(|(_, params)| params.clone())
            .collect()
    }

    /// A server launched for `run`, and its engine.
    fn server(origin: Origin, run: Option<&str>) -> (Arc<Engine>, Arc<Tools>) {
        let engine = Arc::new(Engine::default());
        engine.reply(methods::MCP_CONNECTED, json!({}));
        let tools = tools_with(engine.clone(), origin);
        tools.agent.report.arm(run.map(str::to_owned));
        (engine, Arc::new(tools))
    }

    /// The agent writes `message`; the server has dealt with it.
    async fn receive(tools: &Arc<Tools>, message: Value) {
        let (out, mut written) = mpsc::channel(8);
        let answered = message.get("id").is_some();
        assert!(route(tools, message, &out, &Default::default()).is_none());
        if answered {
            written.recv().await.expect("a response");
        }
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    fn request(method: &str) -> Value {
        json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": {} })
    }

    fn initialized() -> Value {
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    }

    /// The engine restarts a session it does not hear from, so the report
    /// goes out as soon as the agent is connected, and only once.
    #[tokio::test]
    async fn the_end_of_the_handshake_reports_the_run_once() {
        let (engine, tools) = server(chat(), Some("run-7"));
        receive(&tools, request("initialize")).await;
        assert!(
            reports(&engine).is_empty(),
            "answering initialize is not the agent having read the answer"
        );

        receive(&tools, initialized()).await;
        assert_eq!(
            reports(&engine),
            vec![json!({ "chatId": "chat-1", "run": "run-7" })]
        );

        receive(&tools, request("tools/list")).await;
        receive(&tools, initialized()).await;
        assert_eq!(reports(&engine).len(), 1);
    }

    #[tokio::test]
    async fn a_client_that_skips_the_notification_reports_when_it_lists_the_tools() {
        let (engine, tools) = server(chat(), Some("run-7"));
        receive(&tools, request("initialize")).await;
        receive(&tools, request("tools/list")).await;
        assert_eq!(
            reports(&engine),
            vec![json!({ "chatId": "chat-1", "run": "run-7" })]
        );
    }

    /// A server the engine did not launch for a run (run by hand, or by an
    /// engine from before the check) has nothing to report.
    #[tokio::test]
    async fn a_server_without_a_run_token_reports_nothing() {
        for (origin, run) in [
            (chat(), None),
            (chat(), Some("  ")),
            (Origin::default(), Some("run-7")),
        ] {
            let (engine, tools) = server(origin, run);
            receive(&tools, initialized()).await;
            receive(&tools, request("tools/list")).await;
            assert!(reports(&engine).is_empty());
        }
    }
}
