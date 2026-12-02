//! Socket lifecycle and stale-only catch-up against the in-process edge
//! (tests/support/mock_edge.rs): rooms open on attach and close after the
//! linger, nothing is kept warm, the background closes every socket and the
//! foreground return reconnects exactly one, and chats that fell behind
//! their published head fetch only the missing tail.

#[path = "../../tests/support/mock_edge.rs"]
mod mock_edge;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use loro::{ExportMode, LoroDoc};
use mock_edge::MockEdge;
use zeron_doc::{
    MessagePart, MessageRole, MessageStatus, RegistryDoc, SessionDoc, SessionMessageEntry,
};
use zeron_proto::{Chat, ChatConfig, Device, HarnessId, SandboxLevel};
use zeron_sync::{DocsStore, RegistryClient};

use crate::events::NullListener;
use crate::{Client, ClientConfig, Credentials};

const HOST: &str = "dev-mac";
const PHONE: &str = "ios-live";

async fn wait_for(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// `f` must hold for the whole of `window`.
async fn hold_for(what: &str, window: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while start.elapsed() < window {
        assert!(f(), "{what} did not hold");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn chat(id: &str, archived: bool) -> Chat {
    let now = Utc::now();
    Chat {
        id: id.into(),
        device_id: HOST.into(),
        title: Some(format!("Chat {id}")),
        archived,
        cwd: Some("/Users/dev/live".into()),
        branch: None,
        checkout_id: None,
        source_context: None,
        config: Some(ChatConfig {
            harness: HarnessId::ClaudeCode,
            model: None,
            reasoning: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            access: Default::default(),
            plan: false,
        }),
        next_config: None,
        last_message_preview: None,
        last_message_author: None,
        last_message_at: Some(now),
        created_at: now,
        harness_session_id: None,
        harness_session_cwd: None,
        harness_session_harness: None,
        space_id: None,
        last_seen_at: Some(now),
        room_gen: Some(2),
        parent_chat_id: None,
        child_kind: None,
        sleep: None,
        ..Default::default()
    }
}

/// The "host engine" side of the registry.
struct HostRegistry {
    doc: Arc<Mutex<RegistryDoc>>,
    client: RegistryClient,
}

impl HostRegistry {
    async fn start(edge: &MockEdge, chats: &[Chat]) -> Self {
        let doc = Arc::new(Mutex::new(RegistryDoc::new(HOST)));
        {
            let mut doc = doc.lock().unwrap();
            doc.upsert_device(&Device {
                id: HOST.into(),
                name: "MacBook Pro".into(),
                platform: "macos".into(),
                last_seen_at: Some(Utc::now()),
                created_at: Some(Utc::now()),
                version: Some(env!("CARGO_PKG_VERSION").into()),
                cursor_sdk_version: None,
                capabilities: vec![],
            })
            .unwrap();
            for chat in chats {
                doc.upsert_chat(chat).unwrap();
            }
        }
        let client = RegistryClient::connect(&edge.registry.url(), doc.clone(), HOST)
            .await
            .unwrap();
        client.nudge();
        client.set_presence(crate::now_ms());
        Self { doc, client }
    }

    /// Publish `head` for `chat` (what the engine's watcher does).
    fn set_head(&self, chat: &str, head: u64) {
        self.doc.lock().unwrap().set_chat_head(chat, head).unwrap();
        self.client.nudge();
    }

    fn rename(&self, chat: &str, title: &str) {
        self.doc.lock().unwrap().rename_chat(chat, title).unwrap();
        self.client.nudge();
    }
}

/// A host-authored transcript the mock room holds row by row.
struct HostChat {
    id: String,
    doc: LoroDoc,
}

impl HostChat {
    fn new(id: &str) -> Self {
        Self {
            id: id.into(),
            doc: LoroDoc::new(),
        }
    }

    /// Append one assistant message as the next room row; returns its seq.
    fn say(&self, edge: &MockEdge, text: &str) -> u64 {
        let before = self.doc.oplog_vv();
        let n = SessionDoc::from_doc(self.doc.clone())
            .read_entries()
            .map(|e| e.len())
            .unwrap_or(0);
        SessionDoc::from_doc(self.doc.clone())
            .push_message(&SessionMessageEntry {
                id: format!("{}-m{}", self.id, n + 1),
                role: MessageRole::Assistant,
                parts: vec![MessagePart::Text {
                    id: "t0".into(),
                    text: text.into(),
                }],
                created_at: crate::now_ms(),
                device_id: HOST.into(),
                status: Some(MessageStatus::Complete),
                continuation_of: None,
                duration_ms: None,
            })
            .unwrap();
        self.doc.commit();
        let update = self.doc.export(ExportMode::updates(&before)).unwrap();
        edge.inject(&self.id, HOST, update)
    }

    /// Give the phone's store a verified local copy of this chat as it
    /// stands, at room cursor `cursor` (what a past visit would have left).
    fn seed_phone(&self, store: &DocsStore, cursor: u64) {
        let snapshot = SessionDoc::from_doc(self.doc.clone())
            .export_snapshot()
            .unwrap();
        store
            .save_verified_snapshot_with_cursor(
                &self.id,
                &snapshot,
                cursor,
                super::room::CHAT2_DOC_EPOCH,
            )
            .unwrap();
    }
}

fn phone(edge: &MockEdge, dir: &std::path::Path) -> Client {
    let mut config = ClientConfig::new(edge.edge_url(), dir);
    config.device_id = PHONE.into();
    config.device_name = "Live iPhone".into();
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

/// Tight pacing for tests (constants are tuned for a phone's battery).
fn fast(client: &Client) {
    crate::session::set_room_linger_ms(1_500);
    client
        .inner
        .live()
        .unwrap()
        .catchup
        .set_pacing(Duration::from_millis(200), Duration::from_millis(500));
}

async fn synced(client: &Client, chat: &str) {
    let client = client.clone();
    let chat = chat.to_owned();
    wait_for("registry sync", Duration::from_secs(10), || {
        let ws = client.workspace();
        ws.synced && ws.session(&chat).is_some() || ws.archived.iter().any(|r| r.id == chat)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rooms_open_on_attach_close_after_the_linger_and_nothing_is_kept_warm() {
    let edge = MockEdge::start().await;
    let host = HostRegistry::start(&edge, &[chat("chat-a", false), chat("chat-z", true)]).await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    fast(&client);
    synced(&client, "chat-a").await;
    wait_for("registry socket", Duration::from_secs(5), || {
        edge.registry_sockets() == 1
    })
    .await;

    // Preloading warms docs, not sockets.
    client.preload_sessions();
    let session = client.open_session("chat-a").unwrap();
    hold_for(
        "no room before a view attaches",
        Duration::from_secs(1),
        || edge.all_chat_sockets() == 0,
    )
    .await;
    assert!(client.open_session_ids().contains(&"chat-a".to_owned()));

    // On screen: one room.
    session.set_view_attached(true);
    wait_for("room opens on attach", Duration::from_secs(10), || {
        edge.chat_sockets("chat-a") == 1
    })
    .await;
    wait_for("hydrated", Duration::from_secs(10), || {
        session.snapshot().hydrated
    })
    .await;

    // Off screen: the room detaches from relays at once, lingers briefly,
    // then closes; the doc stays warm.
    let core = client.inner.session_core("chat-a").unwrap();
    assert!(core.room().unwrap().attached());
    session.set_view_attached(false);
    assert!(
        !core.room().unwrap().attached(),
        "detached the moment the view left"
    );
    hold_for("room lingers", Duration::from_millis(900), || {
        edge.chat_sockets("chat-a") == 1
    })
    .await;
    wait_for(
        "room closes after the linger",
        Duration::from_secs(5),
        || edge.all_chat_sockets() == 0,
    )
    .await;
    assert!(
        client.session("chat-a").is_some(),
        "the session itself stays warm"
    );

    // Archived chats are never dialed; registry churn opens nothing.
    client.open_session("chat-z").unwrap();
    host.rename("chat-z", "Still archived");
    host.rename("chat-a", "Still idle");
    let chat_pings = edge.pings("chat");
    hold_for(
        "idle: one registry socket, no rooms",
        Duration::from_secs(3),
        || edge.all_chat_sockets() == 0 && edge.registry_sockets() == 1,
    )
    .await;
    assert_eq!(
        edge.pings("chat"),
        chat_pings,
        "closed rooms send no keepalives"
    );

    // Back on screen: the room reopens from where it left off.
    session.set_view_attached(true);
    wait_for("room reopens", Duration::from_secs(10), || {
        edge.chat_sockets("chat-a") == 1
    })
    .await;
    client.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_from_an_unviewed_chat_is_journaled_first_and_opens_a_room_to_push_it() {
    let edge = MockEdge::start().await;
    let _host = HostRegistry::start(&edge, &[chat("chat-a", false)]).await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    fast(&client);
    synced(&client, "chat-a").await;
    let session = client.open_session("chat-a").unwrap();
    hold_for("no room while unviewed", Duration::from_millis(500), || {
        edge.all_chat_sockets() == 0
    })
    .await;

    // The write is durable before any socket exists, then a room opens for
    // it and attaches (sends in flight want every commit live).
    let store = DocsStore::open(dir.path()).unwrap();
    session
        .send(crate::SendRequest::text("from the list, no view"))
        .unwrap();
    assert!(
        store.has_pending_chat_updates("chat-a").unwrap(),
        "outbox first"
    );
    let core = client.inner.session_core("chat-a").unwrap();
    assert!(core.has_pending_sends());
    wait_for("room opens for the send", Duration::from_secs(10), || {
        edge.chat_sockets("chat-a") == 1
    })
    .await;
    assert!(core.room().unwrap().attached());
    wait_for("row pushed and acked", Duration::from_secs(10), || {
        !edge.rows("chat-a").is_empty() && !store.has_pending_chat_updates("chat-a").unwrap()
    })
    .await;
    client.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_chats_fetch_only_their_tail_and_fresh_ones_fetch_nothing() {
    let edge = MockEdge::start().await;
    let dir = tempfile::tempdir().unwrap();
    // The phone visited every chat once (verified copies at seq 1); since
    // then the hosts of the stale ones said one more thing.
    let stale_ids: Vec<String> = (0..10).map(|i| format!("chat-stale-{i}")).collect();
    let mut chats = vec![chat("chat-fresh", false), chat("chat-archived", true)];
    chats.extend(stale_ids.iter().map(|id| chat(id, false)));
    let mut rooms: Vec<HostChat> = Vec::new();
    {
        let store = DocsStore::open(dir.path()).unwrap();
        for c in &chats {
            let room = HostChat::new(&c.id);
            room.say(&edge, "first");
            room.seed_phone(&store, 1);
            if c.id != "chat-fresh" {
                room.say(&edge, "second");
            }
            rooms.push(room);
        }
    }
    let host = HostRegistry::start(&edge, &chats).await;
    for c in &chats {
        host.set_head(&c.id, if c.id == "chat-fresh" { 1 } else { 2 });
    }
    let client = phone(&edge, dir.path());
    fast(&client);
    synced(&client, "chat-fresh").await;

    // Every stale chat pulls its tail once (after = 1), in bounded passes;
    // the fresh and the archived ones are not touched; no room opens.
    wait_for("stale tails fetched", Duration::from_secs(15), || {
        stale_ids.iter().all(|id| edge.rows_pulls(id) == [1])
    })
    .await;
    assert!(edge.rows_pulls("chat-fresh").is_empty(), "fresh: nothing");
    assert!(
        edge.rows_pulls("chat-archived").is_empty(),
        "archived: never"
    );
    assert_eq!(edge.all_chat_sockets(), 0, "catch-up opens no room");
    let catchup = &client.inner.live().unwrap().catchup;
    assert!(
        catchup
            .stats
            .passes
            .load(std::sync::atomic::Ordering::Acquire)
            >= 2,
        "10 stale chats need more than one pass of {}",
        super::catchup::PASS_CHATS
    );
    assert_eq!(
        catchup
            .stats
            .rows
            .load(std::sync::atomic::Ordering::Acquire),
        10
    );

    // Opening a caught-up chat renders the tail from disk, no socket needed.
    let session = client.open_session("chat-stale-3").unwrap();
    assert!(
        session.snapshot().entry("chat-stale-3-m2").is_some(),
        "tail is on disk"
    );
    assert!(session.snapshot().hydrated);

    // Registry churn without a head change costs nothing.
    let pulls = edge.all_rows_pulls();
    host.rename("chat-fresh", "Renamed");
    hold_for(
        "no pull without a head change",
        Duration::from_secs(2),
        || edge.all_rows_pulls() == pulls,
    )
    .await;

    // A head that moves on an open-but-unviewed chat: only the new row,
    // straight into the warm doc.
    rooms
        .iter()
        .find(|r| r.id == "chat-stale-3")
        .unwrap()
        .say(&edge, "third");
    host.set_head("chat-stale-3", 3);
    wait_for(
        "tail after the warm doc's cursor",
        Duration::from_secs(10),
        || edge.rows_pulls("chat-stale-3") == [1, 2],
    )
    .await;
    wait_for(
        "third message in the warm doc",
        Duration::from_secs(5),
        || session.snapshot().entry("chat-stale-3-m3").is_some(),
    )
    .await;
    assert_eq!(edge.all_chat_sockets(), 0);
    client.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_closes_every_socket_and_foreground_reconnects_one_then_catches_up() {
    let edge = MockEdge::start().await;
    let dir = tempfile::tempdir().unwrap();
    let chats = [chat("chat-open", false), chat("chat-other", false)];
    let other = HostChat::new("chat-other");
    {
        let store = DocsStore::open(dir.path()).unwrap();
        other.say(&edge, "first");
        other.seed_phone(&store, 1);
    }
    let host = HostRegistry::start(&edge, &chats).await;
    host.set_head("chat-other", 1);
    let client = phone(&edge, dir.path());
    fast(&client);
    synced(&client, "chat-open").await;
    let session = client.open_session("chat-open").unwrap();
    session.set_view_attached(true);
    wait_for("room + registry up", Duration::from_secs(10), || {
        edge.chat_sockets("chat-open") == 1 && edge.registry_sockets() == 1
    })
    .await;

    // Background: nothing in flight, so everything closes at once.
    client.on_background();
    wait_for("all sockets closed", Duration::from_secs(5), || {
        edge.all_chat_sockets() == 0 && edge.registry_sockets() == 0
    })
    .await;
    let registry_pings = edge.pings("registry");
    let chat_pings = edge.pings("chat");
    hold_for(
        "stays closed in the background",
        Duration::from_secs(2),
        || edge.all_chat_sockets() == 0 && edge.registry_sockets() == 0,
    )
    .await;
    assert_eq!(
        edge.pings("registry") + edge.pings("chat"),
        registry_pings + chat_pings
    );

    // Meanwhile another chat moved on.
    other.say(&edge, "second");
    host.set_head("chat-other", 2);

    // Foreground: one registry socket, the viewed chat's room, and the
    // stale chat's tail — no storm of rooms.
    client.on_foreground();
    wait_for("one registry socket back", Duration::from_secs(10), || {
        edge.registry_sockets() == 1
    })
    .await;
    wait_for("viewed room back", Duration::from_secs(10), || {
        edge.chat_sockets("chat-open") == 1
    })
    .await;
    wait_for(
        "stale chat caught up by tail",
        Duration::from_secs(10),
        || edge.rows_pulls("chat-other") == [1],
    )
    .await;
    hold_for("only the viewed room", Duration::from_secs(1), || {
        edge.all_chat_sockets() == 1 && edge.registry_sockets() == 1
    })
    .await;
    let reopened = client.open_session("chat-other").unwrap();
    assert!(reopened.snapshot().entry("chat-other-m2").is_some());
    client.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreground_after_suspension_closes_relay_links_for_open_streams() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct SleepStreamHost;

    #[async_trait::async_trait]
    impl zeron_rpc::RpcService for SleepStreamHost {
        async fn handle(
            &self,
            method: &str,
            _params: serde_json::Value,
        ) -> std::result::Result<zeron_rpc::RpcReply, zeron_rpc::RpcError> {
            match method {
                zeron_rpc::methods::LIST_HARNESSES => {
                    Ok(zeron_rpc::RpcReply::Value(serde_json::json!([])))
                }
                "WatchSleeps" => {
                    let stream = futures::stream::once(async {
                        serde_json::json!({ "sleeps": [] })
                    })
                    .chain(futures::stream::pending());
                    Ok(zeron_rpc::RpcReply::Stream(Box::pin(stream)))
                }
                other => Err(zeron_rpc::RpcError::UnknownMethod(other.to_owned())),
            }
        }
    }

    use futures::StreamExt;

    let edge = MockEdge::start().await;
    let _relay = zeron_rpc::HostRelay::spawn(
        zeron_rpc::HostRelayConfig::new(
            edge.edge_url(),
            HOST,
            Arc::new(zeron_rpc::StaticToken("t".into())),
        ),
        Arc::new(SleepStreamHost),
        Arc::new(|_| true),
    );
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    wait_for("host relay", Duration::from_secs(10), || {
        edge.relay_host_connected(HOST)
    })
    .await;

    let got_first = Arc::new(AtomicBool::new(false));
    let ended = Arc::new(AtomicBool::new(false));
    let (item_flag, end_flag) = (got_first.clone(), ended.clone());
    let c = client.clone();
    let _watch = crate::runtime::run(async move {
        c.host_watch(
            HOST,
            "WatchSleeps",
            serde_json::json!({}),
            move |_| item_flag.store(true, Ordering::SeqCst),
            move || end_flag.store(true, Ordering::SeqCst),
        )
        .await
    })
    .await
    .unwrap();
    wait_for("first WatchSleeps frame", Duration::from_secs(5), || {
        got_first.load(Ordering::SeqCst)
    })
    .await;

    // A short background (< SUSPENSION_CUTS_SOCKETS) leaves the stream intact.
    client.on_background();
    client.on_foreground();
    hold_for("short away keeps stream open", Duration::from_millis(200), || {
        !ended.load(Ordering::SeqCst)
    })
    .await;

    // A suspension-length background closes the relay link immediately on return
    // so long-lived WatchSleeps streams reconnect right away.
    client.on_background();
    *crate::lock(&client.inner.backgrounded_at) = Some(Instant::now() - Duration::from_secs(15));
    client.on_foreground();
    wait_for("stream ended on foreground reset", Duration::from_secs(5), || {
        ended.load(Ordering::SeqCst)
    })
    .await;

    // Re-subscribing dials a fresh link and delivers frames immediately.
    let got_second = Arc::new(AtomicBool::new(false));
    let flag2 = got_second.clone();
    let c = client.clone();
    let _watch2 = crate::runtime::run(async move {
        c.host_watch(
            HOST,
            "WatchSleeps",
            serde_json::json!({}),
            move |_| flag2.store(true, Ordering::SeqCst),
            || {},
        )
        .await
    })
    .await
    .unwrap();
    wait_for("fresh WatchSleeps frame", Duration::from_secs(5), || {
        got_second.load(Ordering::SeqCst)
    })
    .await;

    client.shutdown();
}
