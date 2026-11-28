//! The untyped host-RPC bridge (`Client::host_call` / `host_watch`) against
//! the in-process edge's device relay, with the test playing the host engine.

use crate::support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::mock_edge::MockEdge;
use zeron_client::events::NullListener;
use zeron_client::{Client, ClientConfig, ClientError, Credentials, DemoOptions};
use zeron_rpc::{RpcError, RpcReply};

const HOST: &str = "dev-mac";

/// Sets its flag when the host drops the stream (finished or cancelled).
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Host {
    ticks_dropped: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl zeron_rpc::RpcService for Host {
    async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
        match method {
            // The link cache's readiness probe.
            zeron_rpc::methods::LIST_HARNESSES => Ok(RpcReply::Value(json!([]))),
            "Echo" => Ok(RpcReply::Value(json!({ "echo": params }))),
            "Fail" => Err(RpcError::Failed("nope".into())),
            "Ticks" => {
                let guard = DropFlag(self.ticks_dropped.clone());
                let items = futures::stream::iter((1..=3).map(|n| json!({ "n": n })));
                let stream = futures::StreamExt::chain(
                    items,
                    futures::stream::unfold(guard, |guard| async move {
                        futures::future::pending::<()>().await;
                        Some((Value::Null, guard))
                    }),
                );
                Ok(RpcReply::Stream(Box::pin(stream)))
            }
            "Finite" => Ok(RpcReply::Stream(Box::pin(futures::stream::iter([
                json!("a"),
                json!("b"),
            ])))),
            other => Err(RpcError::UnknownMethod(other.to_owned())),
        }
    }
}

fn phone(edge: &MockEdge, dir: &std::path::Path) -> Client {
    let mut config = ClientConfig::new(edge.edge_url(), dir);
    config.device_id = "ios-bridge".into();
    config.device_name = "Bridge iPhone".into();
    Client::new(
        config,
        Credentials::Dev {
            user_id: "user-1".into(),
            org_id: "org-1".into(),
        },
        Arc::new(NullListener),
    )
    .unwrap()
}

async fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_calls_and_streams_ride_the_device_relay() {
    let edge = MockEdge::start().await;
    let host = Arc::new(Host::default());
    let _relay = zeron_rpc::HostRelay::spawn(
        zeron_rpc::HostRelayConfig::new(
            edge.edge_url(),
            HOST,
            Arc::new(zeron_rpc::StaticToken("t".into())),
        ),
        host.clone(),
        Arc::new(|_| true),
    );
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    wait_until("host relay", || edge.relay_host_connected(HOST)).await;

    // Unary: any method by name, JSON both ways.
    let c = client.clone();
    let reply = zeron_client::runtime::run(async move {
        c.host_call(HOST, "Echo", json!({ "path": "~" })).await
    })
    .await
    .unwrap();
    assert_eq!(reply, json!({ "echo": { "path": "~" } }));

    let c = client.clone();
    let err = zeron_client::runtime::run(async move { c.host_call(HOST, "Fail", json!({})).await })
        .await
        .unwrap_err();
    assert_eq!(err, ClientError::HostError("Fail: nope".into()));

    let c = client.clone();
    let err =
        zeron_client::runtime::run(async move { c.host_call(HOST, "Newer", json!({})).await })
            .await
            .unwrap_err();
    assert!(matches!(err, ClientError::Unsupported(_)), "{err:?}");

    // A stream the engine doesn't know fails at open, not as a silent stream.
    let c = client.clone();
    let err = zeron_client::runtime::run(async move {
        c.host_watch(HOST, "WatchNewer", json!({}), |_| {}, || {})
            .await
    })
    .await
    .unwrap_err();
    assert!(matches!(err, ClientError::Unsupported(_)), "{err:?}");

    // Items arrive in order; cancel stops the host's stream and `on_end`.
    let items = Arc::new(Mutex::new(Vec::new()));
    let ended = Arc::new(AtomicBool::new(false));
    let (seen, end) = (items.clone(), ended.clone());
    let c = client.clone();
    let watch = zeron_client::runtime::run(async move {
        c.host_watch(
            HOST,
            "Ticks",
            json!({}),
            move |item| seen.lock().unwrap().push(item["n"].as_i64().unwrap()),
            move || end.store(true, Ordering::SeqCst),
        )
        .await
    })
    .await
    .unwrap();
    wait_until("three ticks", || items.lock().unwrap().len() == 3).await;
    assert_eq!(*items.lock().unwrap(), [1, 2, 3]);
    assert!(!host.ticks_dropped.load(Ordering::SeqCst));
    watch.cancel();
    wait_until("host-side cancel", || {
        host.ticks_dropped.load(Ordering::SeqCst)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!ended.load(Ordering::SeqCst), "cancel never reports an end");

    // A stream the host finishes reports its end once, after every item.
    let items = Arc::new(Mutex::new(Vec::new()));
    let (seen, done) = (items.clone(), items.clone());
    let c = client.clone();
    let _watch = zeron_client::runtime::run(async move {
        c.host_watch(
            HOST,
            "Finite",
            json!({}),
            move |item| seen.lock().unwrap().push(item),
            move || done.lock().unwrap().push(json!("end")),
        )
        .await
    })
    .await
    .unwrap();
    wait_until("finite stream end", || items.lock().unwrap().len() == 3).await;
    assert_eq!(
        *items.lock().unwrap(),
        [json!("a"), json!("b"), json!("end")]
    );

    client.shutdown();
}

#[tokio::test]
async fn demo_mode_has_no_host_behind_the_bridge() {
    let dir = tempfile::tempdir().unwrap();
    let config = ClientConfig::new("https://edge.invalid", dir.path());
    let client = Client::new(
        config,
        Credentials::Demo(DemoOptions::default()),
        Arc::new(NullListener),
    )
    .unwrap();
    let c = client.clone();
    let err = zeron_client::runtime::run(async move { c.host_call(HOST, "Echo", json!({})).await })
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::Unsupported(_)), "{err:?}");
    let c = client.clone();
    let err = zeron_client::runtime::run(async move {
        c.host_watch(HOST, "Ticks", json!({}), |_| {}, || {}).await
    })
    .await
    .unwrap_err();
    assert!(matches!(err, ClientError::Unsupported(_)), "{err:?}");
    client.shutdown();
}
