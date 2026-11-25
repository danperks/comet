//! NotifyUser RPC: validation, debounce, the WatchNotifyUser generation stream
//! and the registry relay (WatchAgentNotify) other devices follow.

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
async fn notify_user_validates_debounces_and_watches() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());

    for bad in [
        json!({ "title": "", "body": "x" }),
        json!({ "title": "x" }),
        json!({ "title": "x", "body": "y", "urgency": "loud" }),
    ] {
        let err = client.call(methods::NOTIFY_USER, bad.clone()).await;
        assert!(err.is_err(), "{bad} must be rejected");
    }

    let mut rx = client
        .subscribe(methods::WATCH_NOTIFY_USER, json!({}))
        .await
        .expect("WatchNotifyUser");
    let initial = rx.recv().await.expect("initial frame");
    assert_eq!(initial["generation"], 0);

    let first = client
        .call(
            methods::NOTIFY_USER,
            json!({
                "title": "Blocked",
                "body": "VPN down",
                "urgency": "high",
                "sessionId": "chat-1"
            }),
        )
        .await
        .expect("NotifyUser");
    assert_eq!(first["generation"], 1);
    assert!(
        first.get("debounced").is_none(),
        "an accepted ping is not debounced: {first}"
    );
    assert_eq!(first["host"]["delivered"], true);
    assert_eq!(first["relay"]["delivered"], true);

    let watched = rx.recv().await.expect("watch after notify");
    assert_eq!(watched["generation"], 1);
    assert_eq!(watched["title"], "Blocked");
    assert_eq!(watched["body"], "VPN down");
    assert_eq!(watched["urgency"], "high");
    assert_eq!(watched["sessionId"], "chat-1");
    assert_eq!(watched["sourceDeviceId"], core.device_id);

    // Same text via the aliases, inside the window: dropped.
    let debounced = client
        .call(
            methods::NOTIFY_USER,
            json!({ "title": "Blocked", "message": "VPN down", "chatId": "chat-2" }),
        )
        .await
        .expect("debounced NotifyUser");
    assert_eq!(debounced["debounced"], true);
    assert_eq!(debounced["generation"], 1);
    assert_eq!(debounced["host"]["delivered"], false);

    // The IPC server and the in-process UI client are separate services
    // built from one core; both see the same hub.
    let other = zeron_rpc::memory_client(core.rpc_service());
    let mut rx2 = other
        .subscribe(methods::WATCH_NOTIFY_USER, json!({}))
        .await
        .expect("WatchNotifyUser on a second service");
    assert_eq!(rx2.recv().await.expect("latest")["generation"], 1);

    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notify_user_relays_through_the_registry() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());

    let mut rx = client
        .subscribe(methods::WATCH_AGENT_NOTIFY, json!({}))
        .await
        .expect("WatchAgentNotify");
    let initial = rx.recv().await.expect("initial");
    assert_eq!(initial["generation"], 0);

    client
        .call(
            methods::NOTIFY_USER,
            json!({ "title": "Ping", "body": "hello", "chatId": "chat-9" }),
        )
        .await
        .expect("NotifyUser");

    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("relayed frame in time")
        .expect("relayed frame");
    assert_eq!(frame["generation"], 1);
    assert_eq!(frame["title"], "Ping");
    assert_eq!(frame["body"], "hello");
    assert_eq!(frame["sessionId"], "chat-9");
    assert_eq!(frame["sourceDeviceId"], core.device_id);

    // The registry keeps the latest ping: a new subscriber starts from it.
    let mut late = client
        .subscribe(methods::WATCH_AGENT_NOTIFY, json!({}))
        .await
        .expect("WatchAgentNotify again");
    assert_eq!(late.recv().await.expect("latest")["title"], "Ping");
    assert_eq!(core.workspace.agent_notify().map(|e| e.generation), Some(1));

    core.shutdown().await;
}
