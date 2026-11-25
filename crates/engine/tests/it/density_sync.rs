//! Account transcript density: SetDensity writes the registry replica and
//! WatchDensity notifies subscribers. The same density is a no-op, and an
//! unknown one is rejected.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::time::timeout;
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_proto::HarnessId;
use zeron_proto::density::{DensitySettings, methods};

fn assemble(dir: &std::path::Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    EngineCore::assemble(dir, Arc::new(HarnessRegistry::new()), HarnessId::Mock, None)
        .expect("engine assembles")
}

async fn recv_density(rx: &mut tokio::sync::mpsc::Receiver<serde_json::Value>) -> DensitySettings {
    let value = timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("WatchDensity timed out")
        .expect("WatchDensity closed");
    serde_json::from_value(value).expect("WatchDensity shape")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_density_writes_registry_replica() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));

    let before = core.workspace.density_settings();
    assert!(before.ready, "an offline host is ready to seed");
    assert_eq!(before.density, None);

    let client = zeron_rpc::memory_client(core.rpc_service());
    let reply: DensitySettings = serde_json::from_value(
        client
            .call(methods::SET_DENSITY, json!({ "density": "compact" }))
            .await
            .expect("SetDensity"),
    )
    .expect("SetDensity reply");
    assert_eq!(reply.density.as_deref(), Some("compact"));

    assert_eq!(
        core.workspace.density_settings().density.as_deref(),
        Some("compact")
    );
    assert!(!core.workspace.set_transcript_density("compact").unwrap());

    let err = client
        .call(methods::SET_DENSITY, json!({ "density": "verbose" }))
        .await;
    assert!(err.is_err(), "unknown densities are rejected");
    assert_eq!(
        core.workspace.density_settings().density.as_deref(),
        Some("compact")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_density_notifies_watch_density() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());

    let mut rx = client
        .subscribe(methods::WATCH_DENSITY, json!({}))
        .await
        .expect("WatchDensity");

    let initial = recv_density(&mut rx).await;
    assert!(initial.ready);
    assert_eq!(initial.apply_key(None), None);

    client
        .call(methods::SET_DENSITY, json!({ "density": "detailed" }))
        .await
        .expect("SetDensity detailed");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    let mut saw_detailed = false;
    while tokio::time::Instant::now() < deadline {
        if recv_density(&mut rx).await.key() == Some("detailed") {
            saw_detailed = true;
            break;
        }
    }
    assert!(saw_detailed, "WatchDensity must emit the new density key");

    client
        .call(methods::SET_DENSITY, json!({ "density": "detailed" }))
        .await
        .expect("echo SetDensity");
    assert!(!core.workspace.set_transcript_density("detailed").unwrap());

    let echo = timeout(Duration::from_millis(200), rx.recv()).await;
    assert!(
        echo.is_err(),
        "an unchanged density must not emit another WatchDensity frame"
    );
}
