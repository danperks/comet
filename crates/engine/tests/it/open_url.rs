//! OpenUrl RPC: http(s) validation, omitted vs explicit target, and the
//! WatchOpenUrl generation stream the desktop UI follows.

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
async fn open_url_validates_and_watches() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());

    let err = client
        .call(methods::OPEN_URL, json!({ "url": "javascript:alert(1)" }))
        .await;
    assert!(err.is_err(), "javascript: must be rejected");

    let err = client
        .call(methods::OPEN_URL, json!({ "url": "file:///etc/passwd" }))
        .await;
    assert!(err.is_err(), "file: must be rejected");

    let err = client
        .call(
            methods::OPEN_URL,
            json!({ "url": "https://a.dev", "target": "popup" }),
        )
        .await;
    assert!(err.is_err(), "unknown target must be rejected");

    let mut rx = client
        .subscribe(methods::WATCH_OPEN_URL, json!({}))
        .await
        .expect("WatchOpenUrl");
    let initial = rx.recv().await.expect("initial frame");
    assert_eq!(initial["generation"], 0);

    let omitted = client
        .call(
            methods::OPEN_URL,
            json!({ "url": "https://example.com", "chatId": "chat-1" }),
        )
        .await
        .expect("OpenUrl omit target");
    assert_eq!(omitted["url"], "https://example.com");
    assert_eq!(omitted["generation"], 1);
    assert_eq!(omitted["chatId"], "chat-1");
    assert!(
        omitted.get("target").is_none(),
        "omitted target stays unset so the UI applies its setting: {omitted}"
    );

    let watched = rx.recv().await.expect("watch after omit");
    assert_eq!(watched["generation"], 1);
    assert_eq!(watched["url"], "https://example.com");

    let internal = client
        .call(
            methods::OPEN_URL,
            json!({ "url": "https://a.dev", "target": "internal" }),
        )
        .await
        .expect("OpenUrl internal");
    assert_eq!(internal["target"], "internal");
    assert_eq!(internal["generation"], 2);

    let external = client
        .call(
            methods::OPEN_URL,
            json!({ "url": "https://b.dev", "where": "external" }),
        )
        .await
        .expect("OpenUrl where=external");
    assert_eq!(external["target"], "external");
    assert_eq!(external["generation"], 3);

    // A second service built from the same core shares the hub (the IPC
    // server and the in-process UI client are separate EngineRpc values).
    let other = zeron_rpc::memory_client(core.rpc_service());
    let mut rx2 = other
        .subscribe(methods::WATCH_OPEN_URL, json!({}))
        .await
        .expect("WatchOpenUrl on a second service");
    assert_eq!(rx2.recv().await.expect("latest")["generation"], 3);
    client
        .call(methods::OPEN_URL, json!({ "url": "https://c.dev" }))
        .await
        .expect("OpenUrl");
    let seen = rx2.recv().await.expect("cross-service frame");
    assert_eq!(seen["generation"], 4);
    assert_eq!(seen["url"], "https://c.dev");

    core.shutdown().await;
}
