//! Gates against a fake edge that can't serve the sync endpoints: request
//! counts over two hours of virtual time stay bounded by the gate windows
//! instead of scaling with the ≤16 s socket reconnect cadence (~450 per
//! endpoint in two hours).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use tokio::sync::mpsc;

use super::*;
use crate::chat_client::{
    BinConnector, BinPipe, ChatClient, ChatDocSink, ChatTransport, ChatTuning, CheckpointFetcher,
    RowImportOutcome,
};
use crate::chat_frames::{decode, encode, frame_type};
use crate::registry::{RegistryClient, RegistryTransport, RegistryTuning, TextConnector, TextPipe};

const TWO_HOURS: Duration = Duration::from_secs(2 * 60 * 60);

/// What the real HTTP transports return for a non-success status.
fn http_error(what: &str, status: reqwest::StatusCode) -> SyncError {
    SyncError::Protocol(format!("{what} http {status}"))
}

fn state(checkpoint_seq: u64, checkpoint_size: u64) -> StateHeader {
    StateHeader {
        head_seq: checkpoint_seq,
        seq_floor: 0,
        checkpoint_seq,
        checkpoint_size,
        row_count: 0,
        row_bytes: 0,
    }
}

// ── classification and windows ──────────────────────────────────────────────

#[test]
fn only_missing_route_statuses_count_as_unsupported() {
    use reqwest::StatusCode;
    for status in [
        StatusCode::NOT_FOUND,
        StatusCode::METHOD_NOT_ALLOWED,
        StatusCode::NOT_IMPLEMENTED,
    ] {
        assert!(is_unsupported(&http_error("chat push", status)), "{status}");
        assert!(
            is_unsupported(&http_error("registry pull", status)),
            "{status}"
        );
    }
    for status in [
        StatusCode::FORBIDDEN,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::BAD_GATEWAY,
        StatusCode::SERVICE_UNAVAILABLE,
    ] {
        assert!(
            !is_unsupported(&http_error("chat push", status)),
            "{status}"
        );
    }
    assert!(!is_unsupported(&SyncError::WebSocket("http 404".into())));
    assert!(!is_unsupported(&SyncError::Protocol(
        "no checkpoint".into()
    )));
    assert!(!is_unsupported(&SyncError::Closed));
}

#[tokio::test(start_paused = true)]
async fn windows_double_to_the_cap_and_reset_on_success() {
    let gate = EndpointGate::new("test");
    let not_found = http_error("chat pull", reqwest::StatusCode::NOT_FOUND);
    gate.note(&SyncError::Closed);
    assert!(gate.open(), "transient errors never close a gate");
    let mut expected = BASE;
    for _ in 0..10 {
        gate.note(&not_found);
        assert!(!gate.open());
        tokio::time::advance(expected - Duration::from_millis(1)).await;
        assert!(!gate.open());
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(gate.open());
        expected = (expected * 2).min(CAP);
    }
    assert_eq!(expected, CAP);
    gate.reset();
    gate.note(&not_found);
    tokio::time::advance(BASE).await;
    assert!(
        gate.open(),
        "a success restarts the schedule at the base window"
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_checkpoint_is_skipped_only_while_unchanged() {
    let gate = CheckpointGate::default();
    let failed = state(10, 3_000_000);
    assert!(!gate.skip(&failed));
    gate.failed(&failed);
    assert!(gate.skip(&failed));
    assert!(
        !gate.skip(&state(11, 3_000_000)),
        "a new checkpoint is fetched at once"
    );
    assert!(!gate.skip(&state(10, 3_000_001)));
    tokio::time::advance(BASE).await;
    assert!(!gate.skip(&failed), "the window elapsed");
    gate.failed(&failed);
    tokio::time::advance(BASE).await;
    assert!(gate.skip(&failed), "the second failure doubles the window");
    gate.imported();
    assert!(!gate.skip(&failed));
}

#[test]
fn a_checkpoint_that_left_a_gap_is_not_fetched_again_but_a_newer_one_is() {
    let gate = CheckpointGate::default();
    let held = state(10, 3_000_000);
    assert!(!gate.is_futile(&held));
    gate.left_gap(&held);
    assert!(gate.is_futile(&held));
    assert!(!gate.is_futile(&state(11, 3_000_000)));
    assert!(!gate.is_futile(&state(10, 3_000_001)));
    // Importing it fine is not the same as it holding the history.
    gate.imported();
    assert!(gate.is_futile(&held));
}

// ── chat2 ───────────────────────────────────────────────────────────────────

/// Doc sink with one pending batch whose checkpoint imports can be made to fail.
#[derive(Default)]
struct Sink {
    reject_checkpoints: bool,
}

impl ChatDocSink for Sink {
    fn pending_updates(&self) -> Result<Vec<(String, Vec<u8>)>, String> {
        Ok(vec![("batch-1".into(), vec![1])])
    }
    fn apply_row(&self, _: &[u8], _: u64) -> RowImportOutcome {
        RowImportOutcome::Applied
    }
    fn apply_checkpoint(&self, _: &[u8], _: u64) -> Result<(), String> {
        if self.reject_checkpoints {
            Err("checkpoint is missing causal dependencies".into())
        } else {
            Ok(())
        }
    }
    fn contains_frontier(&self, _: &[u8]) -> bool {
        false
    }
    fn advance_cursor(&self, _: u64) {}
}

#[derive(Default)]
struct CountingFetcher(Arc<AtomicU64>);

impl CheckpointFetcher for CountingFetcher {
    fn fetch(&self) -> BoxFuture<'static, Result<Vec<u8>, SyncError>> {
        self.0.fetch_add(1, Relaxed);
        Box::pin(async { Ok(vec![0; 64]) })
    }
}

/// Socket dials that never connect.
struct RefusedBin;

impl BinConnector for RefusedBin {
    fn connect(&self) -> BoxFuture<'static, Result<BinPipe, SyncError>> {
        Box::pin(async { Err(SyncError::WebSocket("connection refused".into())) })
    }
}

fn frames_body(frames: Vec<Vec<u8>>) -> Vec<u8> {
    let mut body = Vec::new();
    for frame in frames {
        body.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        body.extend_from_slice(&frame);
    }
    body
}

fn state_frame(state: StateHeader) -> Vec<u8> {
    let header = serde_json::json!({
        "headSeq": state.head_seq, "seqFloor": state.seq_floor,
        "checkpointSeq": state.checkpoint_seq, "checkpointSize": state.checkpoint_size,
    });
    encode(frame_type::STATE, &header, b"frontier")
}

fn rows_done(head_seq: u64) -> Vec<u8> {
    encode(
        frame_type::ROWS_DONE,
        &serde_json::json!({ "headSeq": head_seq }),
        &[],
    )
}

/// The chat2 HTTP surface, answering every request with `status` (None = a
/// healthy, empty room).
struct ChatHttp {
    status: Option<reqwest::StatusCode>,
    state: StateHeader,
    pushes: AtomicU64,
    pulls: AtomicU64,
}

impl ChatHttp {
    fn new(status: Option<reqwest::StatusCode>, state: StateHeader) -> Arc<Self> {
        Arc::new(Self {
            status,
            state,
            pushes: AtomicU64::new(0),
            pulls: AtomicU64::new(0),
        })
    }
}

impl ChatTransport for ChatHttp {
    fn fetch_rows(&self, _after: u64) -> BoxFuture<'static, Result<Vec<u8>, SyncError>> {
        self.pulls.fetch_add(1, Relaxed);
        let result = match self.status {
            Some(status) => Err(http_error("chat pull", status)),
            None => Ok(frames_body(vec![
                state_frame(self.state),
                rows_done(self.state.head_seq),
            ])),
        };
        Box::pin(async move { result })
    }
    fn push(&self, batch_id: String, _: Vec<u8>) -> BoxFuture<'static, Result<String, SyncError>> {
        self.pushes.fetch_add(1, Relaxed);
        let result = match self.status {
            Some(status) => Err(http_error("chat push", status)),
            None => Ok(serde_json::json!({ "batchId": batch_id, "seq": 1 }).to_string()),
        };
        Box::pin(async move { result })
    }
}

async fn chat_over_http(http: Arc<ChatHttp>) -> Arc<ChatHttp> {
    let client = ChatClient::connect_with_transport(
        Arc::new(RefusedBin),
        Arc::new(Sink::default()),
        Arc::new(CountingFetcher::default()),
        "dev-a",
        0,
        ChatTuning::default(),
        Some(http.clone()),
    )
    .await
    .unwrap();
    tokio::time::sleep(TWO_HOURS).await;
    client.shutdown().await;
    http
}

#[tokio::test(start_paused = true)]
async fn chat_http_404s_back_off_instead_of_retrying_every_dial() {
    let http = chat_over_http(ChatHttp::new(
        Some(reqwest::StatusCode::NOT_FOUND),
        state(0, 0),
    ))
    .await;
    // Windows 30 s, 1, 2, 4, 8, 16, 30, 30 min: nine attempts fit in 2 h.
    let (pushes, pulls) = (http.pushes.load(Relaxed), http.pulls.load(Relaxed));
    assert!((5..=10).contains(&pushes), "pushes={pushes}");
    assert!((5..=10).contains(&pulls), "pulls={pulls}");
}

#[tokio::test(start_paused = true)]
async fn a_healthy_chat_edge_keeps_polling_every_dial() {
    let http = chat_over_http(ChatHttp::new(None, state(1, 0))).await;
    assert_eq!(http.pushes.load(Relaxed), 1, "the one batch pushes once");
    let pulls = http.pulls.load(Relaxed);
    assert!(pulls >= 300, "pulls={pulls}");
}

/// A chat2 socket that answers every hello with a state advertising
/// `state`'s checkpoint, and every rows request with rowsDone.
struct CheckpointEdge {
    state: StateHeader,
    dials: Arc<AtomicU64>,
}

impl BinConnector for CheckpointEdge {
    fn connect(&self) -> BoxFuture<'static, Result<BinPipe, SyncError>> {
        self.dials.fetch_add(1, Relaxed);
        let (c2s_tx, mut c2s_rx) = mpsc::channel::<Vec<u8>>(64);
        let (s2c_tx, s2c_rx) = mpsc::channel(64);
        let state = self.state;
        tokio::spawn(async move {
            while let Some(bytes) = c2s_rx.recv().await {
                let reply = match decode(&bytes).map(|frame| frame.kind) {
                    Some(frame_type::HELLO) => state_frame(state),
                    Some(frame_type::ROWS_REQ) => rows_done(state.head_seq),
                    _ => continue,
                };
                if s2c_tx.send(reply).await.is_err() {
                    return;
                }
            }
        });
        Box::pin(async move {
            Ok(BinPipe {
                tx: c2s_tx,
                rx: s2c_rx,
            })
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_checkpoint_that_fails_to_import_is_not_redownloaded_every_dial() {
    let advertised = state(10, 3_000_000);
    let dials = Arc::new(AtomicU64::new(0));
    let fetches = Arc::new(AtomicU64::new(0));
    // Both paths plan the same checkpoint: the socket's hello and the HTTP pull.
    let http = ChatHttp::new(None, advertised);
    let client = ChatClient::connect_with_transport(
        Arc::new(CheckpointEdge {
            state: advertised,
            dials: dials.clone(),
        }),
        Arc::new(Sink {
            reject_checkpoints: true,
        }),
        Arc::new(CountingFetcher(fetches.clone())),
        "dev-a",
        0,
        ChatTuning::default(),
        Some(http.clone()),
    )
    .await
    .unwrap();
    tokio::time::sleep(TWO_HOURS).await;
    client.shutdown().await;
    let (fetches, dials) = (fetches.load(Relaxed), dials.load(Relaxed));
    assert!((5..=11).contains(&fetches), "fetches={fetches}");
    assert!(dials <= 12, "dials={dials}");
}

/// A room whose rows depend on history it never received: the socket answers
/// every rows request with one row, then rowsDone.
struct GappedEdge {
    state: StateHeader,
}

impl BinConnector for GappedEdge {
    fn connect(&self) -> BoxFuture<'static, Result<BinPipe, SyncError>> {
        let (c2s_tx, mut c2s_rx) = mpsc::channel::<Vec<u8>>(64);
        let (s2c_tx, s2c_rx) = mpsc::channel(64);
        let state = self.state;
        tokio::spawn(async move {
            while let Some(bytes) = c2s_rx.recv().await {
                let replies = match decode(&bytes).map(|frame| frame.kind) {
                    Some(frame_type::HELLO) => vec![state_frame(state)],
                    Some(frame_type::ROWS_REQ) => vec![
                        encode(
                            frame_type::ROW,
                            &serde_json::json!({
                                "seq": state.head_seq + 1, "device": "host", "batchId": "b1",
                            }),
                            &[1],
                        ),
                        rows_done(state.head_seq + 1),
                    ],
                    _ => continue,
                };
                for reply in replies {
                    if s2c_tx.send(reply).await.is_err() {
                        return;
                    }
                }
            }
        });
        Box::pin(async move {
            Ok(BinPipe {
                tx: c2s_tx,
                rx: s2c_rx,
            })
        })
    }
}

/// Imports checkpoints fine, parks every row on missing history.
struct GappedSink;

impl ChatDocSink for GappedSink {
    fn apply_row(&self, _: &[u8], _: u64) -> RowImportOutcome {
        RowImportOutcome::PendingDependencies
    }
    fn apply_checkpoint(&self, _: &[u8], _: u64) -> Result<(), String> {
        Ok(())
    }
    fn contains_frontier(&self, _: &[u8]) -> bool {
        false
    }
    fn advance_cursor(&self, _: u64) {}
}

#[tokio::test(start_paused = true)]
async fn a_checkpoint_that_leaves_rows_parked_is_downloaded_once() {
    let advertised = state(10, 3_000_000);
    let fetches = Arc::new(AtomicU64::new(0));
    let client = ChatClient::connect_with_transport(
        Arc::new(GappedEdge { state: advertised }),
        Arc::new(GappedSink),
        Arc::new(CountingFetcher(fetches.clone())),
        "dev-a",
        0,
        ChatTuning::default(),
        None,
    )
    .await
    .unwrap();
    tokio::time::sleep(TWO_HOURS).await;
    client.shutdown().await;
    assert_eq!(fetches.load(Relaxed), 1);
}

// ── registry ────────────────────────────────────────────────────────────────

struct RefusedText;

impl TextConnector for RefusedText {
    fn connect(&self) -> BoxFuture<'static, Result<TextPipe, SyncError>> {
        Box::pin(async { Err(SyncError::WebSocket("connection refused".into())) })
    }
}

/// An older registry: push is a 404, pull answers 200 with a body missing
/// fields this client needs.
#[derive(Default)]
struct OldRegistryHttp {
    pushes: AtomicU64,
    pulls: AtomicU64,
}

impl RegistryTransport for OldRegistryHttp {
    fn fetch(&self, _since: u64) -> BoxFuture<'static, Result<String, SyncError>> {
        self.pulls.fetch_add(1, Relaxed);
        Box::pin(async { Ok(r#"{"seq":5,"rows":[]}"#.to_string()) })
    }
    fn push(&self, _body: String) -> BoxFuture<'static, Result<String, SyncError>> {
        self.pushes.fetch_add(1, Relaxed);
        Box::pin(async { Err(http_error("registry push", reqwest::StatusCode::NOT_FOUND)) })
    }
}

#[tokio::test(start_paused = true)]
async fn an_older_registry_is_not_pulled_or_pushed_every_dial() {
    let mut doc = zeron_doc::RegistryDoc::new("dev-a");
    doc.upsert_device(&zeron_proto::Device {
        id: "dev-a".into(),
        name: "dev-a".into(),
        platform: "macos".into(),
        last_seen_at: None,
        created_at: None,
        version: None,
        cursor_sdk_version: None,
        capabilities: Vec::new(),
    })
    .unwrap();
    let http = Arc::new(OldRegistryHttp::default());
    let client = RegistryClient::connect_with_transport(
        Arc::new(RefusedText),
        Arc::new(Mutex::new(doc)),
        "dev-a",
        RegistryTuning::default(),
        Some(http.clone()),
    )
    .await
    .unwrap();
    tokio::time::sleep(TWO_HOURS).await;
    client.shutdown().await;
    let (pushes, pulls) = (http.pushes.load(Relaxed), http.pulls.load(Relaxed));
    assert!((5..=10).contains(&pushes), "pushes={pushes}");
    assert!((5..=10).contains(&pulls), "pulls={pulls}");
}
