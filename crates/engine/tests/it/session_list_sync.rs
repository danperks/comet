//! Account session-list display: SetSessionListDisplay writes only the
//! choices that changed, and WatchSessionListDisplay follows them.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::time::timeout;
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_proto::HarnessId;
use zeron_proto::session_list::{SessionListFrame, SessionListOrganization, methods};

fn assemble(dir: &std::path::Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    EngineCore::assemble(dir, Arc::new(HarnessRegistry::new()), HarnessId::Mock, None)
        .expect("engine assembles")
}

async fn recv(rx: &mut tokio::sync::mpsc::Receiver<serde_json::Value>) -> SessionListFrame {
    let value = timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("WatchSessionListDisplay timed out")
        .expect("WatchSessionListDisplay closed");
    serde_json::from_value(value).expect("WatchSessionListDisplay shape")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_writes_and_watch_follows_without_echo() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());
    let mut rx = client
        .subscribe(methods::WATCH_SESSION_LIST_DISPLAY, json!({}))
        .await
        .expect("WatchSessionListDisplay");

    let initial = recv(&mut rx).await;
    assert!(initial.ready, "an offline host is ready to seed");
    assert!(initial.display.is_empty());

    let reply: SessionListFrame = serde_json::from_value(
        client
            .call(
                methods::SET_SESSION_LIST_DISPLAY,
                json!({ "organization": "byLastUpdated", "statusDot": true }),
            )
            .await
            .expect("SetSessionListDisplay"),
    )
    .expect("reply shape");
    assert_eq!(
        reply.display.organization,
        Some(SessionListOrganization::ByLastUpdated)
    );
    assert_eq!(reply.display.status_dot, Some(true));

    let mut followed = recv(&mut rx).await;
    while followed.display.status_dot.is_none() {
        followed = recv(&mut rx).await;
    }
    assert_eq!(followed.display, reply.display);

    client
        .call(
            methods::SET_SESSION_LIST_DISPLAY,
            json!({ "statusDot": true }),
        )
        .await
        .expect("echo");
    assert!(
        timeout(Duration::from_millis(200), rx.recv())
            .await
            .is_err(),
        "an unchanged choice must not emit another frame"
    );
}
