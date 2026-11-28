//! In-process registry server speaking the same JSON WS protocol as
//! `edge/src/registry-room.ts`, built on the SAME merge fn the client uses
//! (`zeron_doc::apply_op`). Test infrastructure only (`mock-server` feature):
//! zeron-sync's client tests and zeron-engine's two-engine integration tests
//! run against this; TS↔Rust interop is proven separately against a real DO
//! by the `--ignored` live-edge tests and scripts/e2e-smoke.sh.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use zeron_doc::{RegistryRow, RowOp, apply_op};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One device's latest liveness beat (`live` frame).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveBeat {
    pub at: i64,
    pub chats: Vec<String>,
}

/// Inbound bytes per frame kind (`push`, `live`, `presence`, …) and the
/// size of the last frame of each kind — the assertion surface for "small
/// deltas" tests.
#[derive(Debug, Clone, Default)]
pub struct WireAccount {
    pub frames: HashMap<String, u64>,
    pub bytes: HashMap<String, u64>,
    pub last_bytes: HashMap<String, u64>,
}

#[derive(Default)]
struct Shared {
    rows: HashMap<(String, String), RegistryRow>,
    seq: u64,
    gc_floor: u64,
    presence: HashMap<String, i64>,
    /// device → latest liveness beat (memory-only, like the DO).
    live: HashMap<String, LiveBeat>,
    /// Pushes accepted per device (assertion surface for tests).
    pushes: HashMap<String, u64>,
    /// Inbound frames per device.
    account: HashMap<String, WireAccount>,
    /// An edge from before liveness beats: no `caps` in `state`, and a
    /// `live` frame is an unknown frame (error, not fatal).
    legacy: bool,
}

/// A running mock registry server on a local TCP port.
pub struct MockRegistryServer {
    addr: std::net::SocketAddr,
    state: Arc<Mutex<Shared>>,
    task: tokio::task::JoinHandle<()>,
    /// Bumped to cut every open socket at once (no close handshake).
    drop_all: tokio::sync::watch::Sender<u64>,
}

/// A broadcast frame and the connection it must skip (the DO never echoes
/// a presence beat back to the socket that sent it).
type Frame = (Option<u64>, String);

impl MockRegistryServer {
    pub async fn start() -> Self {
        Self::start_with(false).await
    }

    /// An edge that predates liveness beats (compatibility tests).
    pub async fn start_legacy() -> Self {
        Self::start_with(true).await
    }

    async fn start_with(legacy: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let state = Arc::new(Mutex::new(Shared {
            legacy,
            ..Shared::default()
        }));
        let (tx, _) = broadcast::channel::<Frame>(1024);
        let (drop_all, drop_rx) = tokio::sync::watch::channel(0u64);
        let accept_state = state.clone();
        let accept_tx = tx.clone();
        let task = tokio::spawn(async move {
            let mut next_conn = 0u64;
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                next_conn += 1;
                let conn = next_conn;
                let state = accept_state.clone();
                let bcast = accept_tx.clone();
                let mut cut = drop_rx.clone();
                cut.mark_unchanged();
                tokio::spawn(async move {
                    let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    tokio::select! {
                        () = serve(ws, state, bcast, conn) => {}
                        _ = cut.changed() => {}
                    }
                });
            }
        });
        Self {
            addr,
            state,
            task,
            drop_all,
        }
    }

    /// Cut every open socket at once without a close handshake, as an edge
    /// deploy or network reset does (2026-11-11 03:55 incident). Presence is
    /// memory-only on the DO and survives in this mock the same way.
    pub fn drop_all_connections(&self) {
        self.drop_all.send_modify(|n| *n += 1);
    }

    /// Latest presence beat the room holds for `device` (epoch ms).
    pub fn presence_of(&self, device: &str) -> Option<i64> {
        lock(&self.state).presence.get(device).copied()
    }

    pub fn url(&self) -> String {
        format!("ws://{}", self.addr)
    }

    pub fn seq(&self) -> u64 {
        lock(&self.state).seq
    }

    pub fn row(&self, kind: &str, id: &str) -> Option<RegistryRow> {
        lock(&self.state)
            .rows
            .get(&(kind.to_string(), id.to_string()))
            .cloned()
    }

    pub fn row_count(&self) -> usize {
        lock(&self.state).rows.len()
    }

    pub fn pushes(&self, device: &str) -> u64 {
        lock(&self.state).pushes.get(device).copied().unwrap_or(0)
    }

    /// The latest liveness beat `device` sent, if any.
    pub fn liveness(&self, device: &str) -> Option<LiveBeat> {
        lock(&self.state).live.get(device).cloned()
    }

    /// Inbound frame accounting for `device` (bytes per frame kind).
    pub fn wire(&self, device: &str) -> WireAccount {
        lock(&self.state)
            .account
            .get(device)
            .cloned()
            .unwrap_or_default()
    }

    /// Simulate an operator wipe (`POST /reset`): clients re-seed on rejoin.
    pub fn reset(&self) {
        let mut state = lock(&self.state);
        state.rows.clear();
        state.seq = 0;
        state.gc_floor = 0;
    }

    /// Simulate a tombstone-GC horizon jump: cursors below `floor` full-resync.
    pub fn set_gc_floor(&self, floor: u64) {
        lock(&self.state).gc_floor = floor;
    }
}

impl Drop for MockRegistryServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(
    ws: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    state: Arc<Mutex<Shared>>,
    bcast: broadcast::Sender<Frame>,
    conn: u64,
) {
    let (mut sink, mut stream) = ws.split();
    let mut rx = bcast.subscribe();
    let mut device = String::new();
    let mut ready = false;
    loop {
        tokio::select! {
            frame = stream.next() => {
                let text = match frame {
                    Some(Ok(WsMessage::Text(text))) => text.to_string(),
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => return,
                    Some(Ok(_)) => continue,
                };
                if text == "ping" {
                    if sink.send(WsMessage::Text("pong".into())).await.is_err() {
                        return;
                    }
                    continue;
                }
                let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                    return;
                };
                let kind = frame
                    .get("t")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string();
                if kind == "hello" {
                    device = frame
                        .get("device")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                }
                {
                    let mut state = lock(&state);
                    let account = state.account.entry(device.clone()).or_default();
                    *account.frames.entry(kind.clone()).or_default() += 1;
                    *account.bytes.entry(kind.clone()).or_default() += text.len() as u64;
                    account.last_bytes.insert(kind.clone(), text.len() as u64);
                }
                match kind.as_str() {
                    "hello" => {
                        let cursor = frame.get("cursor").and_then(Value::as_u64);
                        ready = true;
                        let reply = {
                            let state = lock(&state);
                            let full = match cursor {
                                None => true,
                                Some(c) => c < state.gc_floor || c > state.seq,
                            };
                            let rows: Vec<&RegistryRow> = state
                                .rows
                                .values()
                                .filter(|r| full || r.seq > cursor.unwrap_or(0))
                                .collect();
                            let mut reply = json!({
                                "t": "state",
                                "seq": state.seq,
                                "full": full,
                                "gcFloor": state.gc_floor,
                                "rows": rows,
                                "presence": state.presence,
                            });
                            if !state.legacy {
                                reply["caps"] = json!(["live"]);
                                reply["live"] = json!(state
                                    .live
                                    .iter()
                                    .map(|(d, b)| (d.clone(), json!({"at": b.at, "chats": b.chats})))
                                    .collect::<serde_json::Map<_, _>>());
                            }
                            reply.to_string()
                        };
                        if sink.send(WsMessage::Text(reply)).await.is_err() {
                            return;
                        }
                    }
                    "push" if ready => {
                        let batch = frame
                            .get("batch")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let Ok(ops) = serde_json::from_value::<Vec<RowOp>>(
                            frame.get("ops").cloned().unwrap_or(Value::Null),
                        ) else {
                            let _ = sink
                                .send(WsMessage::Text(
                                    json!({"t":"error","code":"invalid_op","message":"bad ops"})
                                        .to_string(),
                                ))
                                .await;
                            continue;
                        };
                        let (ack, rows_frame) = {
                            let mut state = lock(&state);
                            let next_seq = state.seq + 1;
                            let mut touched: Vec<RegistryRow> = Vec::new();
                            let mut applied = 0u64;
                            for op in &ops {
                                let key = (op.kind.clone(), op.id.clone());
                                let before = touched
                                    .iter()
                                    .find(|r| r.kind == op.kind && r.id == op.id)
                                    .or_else(|| state.rows.get(&key));
                                let (next, changed) = apply_op(before, op);
                                let Some(mut next) = next else { continue };
                                if !changed {
                                    continue;
                                }
                                applied += 1;
                                next.seq = next_seq;
                                touched.retain(|r| !(r.kind == next.kind && r.id == next.id));
                                touched.push(next);
                            }
                            if applied > 0 {
                                for row in &touched {
                                    state
                                        .rows
                                        .insert((row.kind.clone(), row.id.clone()), row.clone());
                                }
                                state.seq = next_seq;
                            }
                            *state.pushes.entry(device.clone()).or_default() += 1;
                            let seq = state.seq;
                            let ack =
                                json!({"t":"ack","batch":batch,"seq":seq,"applied":applied})
                                    .to_string();
                            let rows_frame = (applied > 0)
                                .then(|| json!({"t":"rows","seq":seq,"rows":touched}).to_string());
                            (ack, rows_frame)
                        };
                        // Same ordering as the DO: rows to everyone (this
                        // socket included, via the broadcast), then the ack.
                        if let Some(rows) = rows_frame {
                            let _ = bcast.send((None, rows));
                            // Drain our own broadcast copy first so ordering
                            // matches (rows before ack) on this socket too.
                            while let Ok((skip, text)) = rx.try_recv() {
                                if skip == Some(conn) {
                                    continue;
                                }
                                if sink.send(WsMessage::Text(text.into())).await.is_err() {
                                    return;
                                }
                            }
                        }
                        if sink.send(WsMessage::Text(ack)).await.is_err() {
                            return;
                        }
                    }
                    "presence" if ready => {
                        let at = frame.get("at").and_then(Value::as_i64).unwrap_or(0);
                        lock(&state).presence.insert(device.clone(), at);
                        // Every OTHER socket, as the DO's handlePresence.
                        let _ = bcast.send((
                            Some(conn),
                            json!({"t":"presence","device":device,"at":at}).to_string(),
                        ));
                    }
                    "live" if ready && !lock(&state).legacy => {
                        // Memory-only, relayed as a `beat` like the DO does.
                        // Every mock client declares `live`, so no legacy
                        // `rows` synthesis here.
                        let at = frame.get("at").and_then(Value::as_i64).unwrap_or(0);
                        let chats: Vec<String> = frame
                            .get("chats")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(|v| v.as_str().map(str::to_owned))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let beat = LiveBeat { at, chats };
                        let relay = json!({
                            "t": "beat",
                            "presence": {},
                            "live": { device.clone(): {"at": beat.at, "chats": beat.chats} },
                        })
                        .to_string();
                        lock(&state).live.insert(device.clone(), beat);
                        let _ = bcast.send((Some(conn), relay));
                    }
                    "probe" => {
                        let seq = lock(&state).seq;
                        if sink
                            .send(WsMessage::Text(
                                json!({"t":"probe-ok","seq":seq}).to_string(),
                            ))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    _ => {
                        let _ = sink
                            .send(WsMessage::Text(
                                json!({"t":"error","code":"bad_frame","message":"unknown"})
                                    .to_string(),
                            ))
                            .await;
                    }
                }
            }
            text = rx.recv() => {
                match text {
                    Ok((skip, text)) => {
                        if skip == Some(conn) {
                            continue;
                        }
                        if ready && sink.send(WsMessage::Text(text.into())).await.is_err() {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        }
    }
}
