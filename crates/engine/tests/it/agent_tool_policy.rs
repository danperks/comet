//! Get/SetAgentToolPolicy: defaults, patching, persistence, and the policy
//! switching agent MCP injection off for new runs.

use std::sync::Arc;

use serde_json::json;
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_proto::HarnessId;
use zeron_rpc::methods;

fn assemble(dir: &std::path::Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    EngineCore::assemble(dir, Arc::new(HarnessRegistry::new()), HarnessId::Mock, None)
        .expect("engine assembles")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn policy_round_trips_persists_and_gates_injection() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data = tmp.path().join("data");
    let core = assemble(&data);
    let device = core.device_id.clone();
    let client = zeron_rpc::memory_client(core.rpc_service());

    let policy = client
        .call(methods::GET_AGENT_TOOL_POLICY, json!({}))
        .await
        .expect("GetAgentToolPolicy");
    assert_eq!(
        policy,
        json!({ "inject": true, "disabledHarnesses": [], "chatHistory": true, "chatControl": true, "computerUse": true })
    );
    assert!(zeron_engine::agent_mcp::injects(&device, HarnessId::Codex));

    let saved = client
        .call(
            methods::SET_AGENT_TOOL_POLICY,
            json!({ "chatControl": false, "disabledHarnesses": ["codex"] }),
        )
        .await
        .expect("SetAgentToolPolicy");
    assert_eq!(saved["chatControl"], false);
    assert_eq!(
        saved["chatHistory"], true,
        "untouched fields keep their value"
    );
    assert_eq!(saved["disabledHarnesses"], json!(["codex"]));
    assert!(!zeron_engine::agent_mcp::injects(&device, HarnessId::Codex));
    assert!(zeron_engine::agent_mcp::injects(
        &device,
        HarnessId::ClaudeCode
    ));

    // Addressed to this device: served locally, not forwarded.
    let local = client
        .call(
            methods::SET_AGENT_TOOL_POLICY,
            json!({ "inject": false, "targetDeviceId": device }),
        )
        .await
        .expect("SetAgentToolPolicy addressed to self");
    assert_eq!(local["inject"], false);
    assert!(!zeron_engine::agent_mcp::injects(
        &device,
        HarnessId::ClaudeCode
    ));

    core.shutdown().await;
    drop(client);
    drop(core);

    let reopened = assemble(&data);
    let client = zeron_rpc::memory_client(reopened.rpc_service());
    let policy = client
        .call(methods::GET_AGENT_TOOL_POLICY, json!({}))
        .await
        .expect("GetAgentToolPolicy after restart");
    assert_eq!(
        policy,
        json!({ "inject": false, "disabledHarnesses": ["codex"], "chatHistory": true, "chatControl": false, "computerUse": true })
    );
    reopened.shutdown().await;
}
