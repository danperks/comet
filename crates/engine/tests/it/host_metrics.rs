//! GetHostMetrics / GetHostMetricsHistory over the engine's RPC surface:
//! identity is always filled; gauges are real on unix; rates stay null until
//! a second sample.

use std::sync::Arc;

use serde_json::json;
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_proto::HarnessId;
use zeron_proto::host_metrics::{HostHistory, HostMetrics, methods};

fn assemble(dir: &std::path::Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    EngineCore::assemble(dir, Arc::new(HarnessRegistry::new()), HarnessId::Mock, None)
        .expect("engine assembles")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_host_metrics_samples_this_machine() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());

    let first: HostMetrics = serde_json::from_value(
        client
            .call(methods::GET_HOST_METRICS, json!({}))
            .await
            .expect("GetHostMetrics"),
    )
    .expect("decode");
    assert_eq!(first.os.as_deref(), Some(std::env::consts::OS));
    assert_eq!(first.arch.as_deref(), Some(std::env::consts::ARCH));
    assert!(first.app_version.is_some());

    tokio::time::sleep(std::time::Duration::from_millis(120)).await;

    let second: HostMetrics = serde_json::from_value(
        client
            .call(
                methods::GET_HOST_METRICS,
                json!({ "workspacePath": tmp.path().to_string_lossy() }),
            )
            .await
            .expect("GetHostMetrics 2"),
    )
    .expect("decode");
    assert_eq!(second.os.as_deref(), Some(std::env::consts::OS));
    assert!(second.sampled_at_ms >= first.sampled_at_ms);

    #[cfg(unix)]
    {
        assert!(first.memory.is_some());
        assert!(first.disk.is_some());
        assert!(first.uptime_secs.is_some());
        assert!(first.load.is_some());
        assert!(second.memory.is_some());
        assert!(second.disk.is_some());
        // Workspace path is a temp dir on the same root volume → omitted.
        assert!(
            second.workspace_disk.is_none(),
            "same-volume workspace must not duplicate Storage"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_host_metrics_history_answers_each_range() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());

    for (range, step) in [("5m", 5_000), ("1h", 5_000), ("24h", 60_000)] {
        let history: HostHistory = serde_json::from_value(
            client
                .call(methods::GET_HOST_METRICS_HISTORY, json!({ "range": range }))
                .await
                .expect("GetHostMetricsHistory"),
        )
        .expect("decode");
        assert_eq!(history.step_ms, step, "{range}");
        assert!(
            history.points.windows(2).all(|w| w[0].t <= w[1].t),
            "{range} points are oldest→newest"
        );
    }

    let err = client
        .call(methods::GET_HOST_METRICS_HISTORY, json!({ "range": "1w" }))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("1w"), "{err}");
}
