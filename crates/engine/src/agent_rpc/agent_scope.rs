//! What an agent (its `zeron mcp` server's scoped token,
//! [`zeron_rpc::Caller::Agent`]) may ask of Zeron's own agent tools' methods,
//! beyond reaching them (`zeron_rpc::methods::AGENT_TOOL_METHODS`):
//!
//! - A method that acts on the chat it names acts on the calling chat,
//!   whatever the agent sends: its own sleep, its own folder, a secret for
//!   its own run, the desktop approval the person gave its own chat.
//! - A method that acts on the Agent it names is only for that Agent's
//!   coordinator chat: one chat can't read or write another Agent's ledger,
//!   run its checks, or ask the person in its name.
//!
//! Called from `rpc/agent_gate.rs`, before anything is forwarded or handled.
//! The calling chat is the one the MCP server names (`x-zeron-chat`), which
//! the engine sets in that server's environment. Every other caller passes
//! untouched.

use serde_json::{Value, json};
use zeron_rpc::{RpcError, methods};

use super::AgentHubs;

/// Methods whose `chatId` is the calling chat's.
const OWN_CHAT: &[&str] = &[
    methods::SLEEP,
    methods::SECURE_INPUT,
    methods::SET_CHAT_WORKSPACE,
    methods::COMPUTER_USE_STATUS,
    methods::COMPUTER_UNLOCK,
    methods::COMPUTER_WAIT,
    methods::COMPUTER_SCREENSHOT,
    methods::COMPUTER_ACT,
    methods::COMPUTER_APPS,
    methods::EXPECT_REPLY,
    methods::AGENT_FOR_CHAT,
    methods::MCP_CONNECTED,
];

/// Methods whose `agentId` must be the Agent the calling chat coordinates.
const OWN_AGENT: &[&str] = &[
    methods::AGENT_DETAIL,
    methods::AGENT_LEDGER,
    methods::AGENT_VERIFY,
    methods::AGENT_ASK,
];

fn refused(message: impl Into<String>) -> RpcError {
    RpcError::Failed(message.into())
}

/// `params` as an agent running in `chat` may send them for `method`, or why
/// not.
pub(crate) fn agent_scope(
    hubs: &AgentHubs,
    chat: Option<&str>,
    method: &str,
    mut params: Value,
) -> Result<Value, RpcError> {
    if OWN_CHAT.contains(&method) {
        let Some(chat) = chat else {
            return Err(refused(format!(
                "{method} is for an agent running in a Zeron chat"
            )));
        };
        let Some(object) = params.as_object_mut() else {
            return Err(RpcError::BadParams(format!("{method} takes an object")));
        };
        object.insert("chatId".into(), json!(chat));
    }
    if OWN_AGENT.contains(&method) {
        let asked = params.get("agentId").and_then(Value::as_str);
        let agents = hubs.workspace()?.agents();
        let own = chat.and_then(|chat| zeron_proto::agents::agent_for_chat(&agents, chat));
        if own.is_none() || own.map(|agent| agent.id.as_str()) != asked {
            return Err(refused(
                "Only an Agent's coordinator chat can do that, and only for its own Agent",
            ));
        }
    }
    Ok(params)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_bound_call_is_pinned_to_the_calling_chat() {
        let hubs = AgentHubs::default();
        for method in OWN_CHAT {
            let scoped = agent_scope(
                &hubs,
                Some("mine"),
                method,
                json!({ "chatId": "someone-elses", "kept": 1 }),
            )
            .unwrap();
            assert_eq!(scoped, json!({ "chatId": "mine", "kept": 1 }), "{method}");
            let named = agent_scope(&hubs, Some("mine"), method, json!({})).unwrap();
            assert_eq!(named["chatId"], "mine", "{method}");
            assert!(
                agent_scope(&hubs, None, method, json!({ "chatId": "any" })).is_err(),
                "{method}: no calling chat"
            );
            assert!(
                agent_scope(&hubs, Some("mine"), method, json!(["chat"])).is_err(),
                "{method}: not an object"
            );
        }
    }

    #[test]
    fn other_methods_pass_untouched() {
        let hubs = AgentHubs::default();
        let params = json!({ "chatId": "other", "title": "t" });
        for method in [methods::OPEN_URL] {
            assert_eq!(
                agent_scope(&hubs, None, method, params.clone()).unwrap(),
                params,
                "{method}"
            );
        }
    }

    #[test]
    fn an_agent_method_needs_its_own_coordinator() {
        // No registry wired, no calling chat: refused either way.
        let hubs = AgentHubs::default();
        for method in OWN_AGENT {
            for chat in [None, Some("mine")] {
                assert!(
                    agent_scope(&hubs, chat, method, json!({ "agentId": "a1" })).is_err(),
                    "{method} {chat:?}"
                );
            }
        }
    }
}
