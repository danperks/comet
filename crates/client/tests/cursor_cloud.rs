//! Cursor Cloud through the edge (`/cursor-cloud/{org}/…`): the account
//! calls, a Cursor agent chat (`cursor-agent:*`, hosted by `cursor-cloud:*`)
//! and a Grok Bot (`cursor-bot:*`) opened as ordinary sessions. The edge's
//! HTTP and SSE routes are scripted ([`CursorMock`]); its rows reach the
//! client over the registry as the real edge pushes them.

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::{Value, json};
use support::mock_edge::cursor_mock::Reply;
use support::mock_edge::MockEdge;
use zeron_client::events::NullListener;
use zeron_client::{
    Client, ClientConfig, ClientError, Credentials, MessagePart, MessageRole, MessageStatus,
    SendOutcome, SendRequest, SessionHandle,
};
use zeron_doc::RegistryDoc;
use zeron_proto::cursor_cloud::{self, CursorCloudCreateBot};
use zeron_proto::{Bot, Chat, Space};
use zeron_sync::RegistryClient;

const SLOT: &str = "k0123456789";
const AGENT: &str = "bc-agent-1";
const BOT: &str = "1234567890123456789";

fn chat_id() -> String {
    cursor_cloud::agent_chat_id(SLOT, AGENT)
}

fn bot_id() -> String {
    cursor_cloud::bot_row_id(SLOT, BOT)
}

fn agent_path(action: &str) -> String {
    format!("agents/{SLOT}/{AGENT}/{action}")
}

fn bot_path(action: &str) -> String {
    format!("bots/{SLOT}/{BOT}/{action}")
}

fn inbox() -> Space {
    Space {
        id: format!("cursor-inbox:{SLOT}"),
        device_id: cursor_cloud::device_id(SLOT),
        path: format!("cursor-cloud://{SLOT}/inbox"),
        name: Some("Cursor inbox".into()),
        created_at: Utc::now(),
        provider: Some(cursor_cloud::PROVIDER.into()),
        cursor_account_slot: Some(SLOT.into()),
        ..Default::default()
    }
}

/// The row `agentChatRow` pushes.
fn agent_chat() -> Chat {
    let now = Utc::now();
    Chat {
        id: chat_id(),
        device_id: cursor_cloud::device_id(SLOT),
        title: Some("Fix the build".into()),
        space_id: Some(inbox().id),
        created_at: now - chrono::Duration::hours(1),
        room_gen: Some(2),
        provider: Some(cursor_cloud::PROVIDER.into()),
        cursor_account_slot: Some(SLOT.into()),
        cursor_agent_id: Some(AGENT.into()),
        cursor_status: Some("ACTIVE".into()),
        ..Default::default()
    }
}

/// The row `botRow` pushes.
fn bot() -> Bot {
    let now = Utc::now();
    Bot {
        id: bot_id(),
        name: "Release bot".into(),
        description: None,
        provider: cursor_cloud::BOT_PROVIDER.into(),
        device_id: cursor_cloud::device_id(SLOT),
        account_slot: SLOT.into(),
        account_email: Some("dev@example.com".into()),
        bot_session_id: BOT.into(),
        status: "idle".into(),
        created_at: now,
        updated_at: now,
    }
}

/// The edge, pushing its rows (it writes as `cursor-cloud`).
async fn edge_rows(edge: &MockEdge) -> (Arc<Mutex<RegistryDoc>>, RegistryClient) {
    let doc = Arc::new(Mutex::new(RegistryDoc::new("cursor-cloud")));
    {
        let mut doc = doc.lock().unwrap();
        doc.upsert_space(&inbox()).unwrap();
        doc.upsert_chat(&agent_chat()).unwrap();
        doc.upsert_bot(&bot());
    }
    let client = RegistryClient::connect(&edge.registry.url(), doc.clone(), "cursor-cloud")
        .await
        .unwrap();
    client.nudge();
    client.set_presence(Utc::now().timestamp_millis());
    (doc, client)
}

fn phone(edge: &MockEdge, dir: &std::path::Path) -> Client {
    let mut config = ClientConfig::new(edge.edge_url(), dir);
    config.device_id = "ios-live".into();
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

async fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `(role, text)` of every transcript entry: its text parts, joined.
fn transcript(session: &SessionHandle) -> Vec<(MessageRole, String)> {
    session
        .snapshot()
        .transcript()
        .iter()
        .map(|entry| {
            let text: String = entry
                .parts()
                .iter()
                .filter_map(|part| match part {
                    MessagePart::Text { text, .. } => Some(text.as_str()),
                    MessagePart::Error { message, .. } => Some(message.as_str()),
                    _ => None,
                })
                .collect();
            (entry.role(), text)
        })
        .collect()
}

fn texts(session: &SessionHandle) -> Vec<String> {
    transcript(session).into_iter().map(|(_, t)| t).collect()
}

fn send_text(session: &SessionHandle, text: &str) -> SendOutcome {
    session.send(SendRequest::text(text)).unwrap()
}

fn run(status: &str, active: bool) -> Value {
    json!({ "id": "run-1", "status": status, "active": active })
}

async fn open_agent(client: &Client) -> SessionHandle {
    wait_for("the agent chat row", || {
        client.workspace().session(&chat_id()).is_some()
    })
    .await;
    let session = client.open_session(&chat_id()).unwrap();
    session.set_view_attached(true);
    wait_for("the transcript", || session.snapshot().hydrated).await;
    session
}

async fn open_bot(client: &Client) -> SessionHandle {
    wait_for("the bot row", || {
        client.workspace().bots.iter().any(|b| b.id == bot_id())
    })
    .await;
    let session = client.open_session(&bot_id()).unwrap();
    session.set_view_attached(true);
    wait_for("the bot's entries", || session.snapshot().hydrated).await;
    session
}

// ── accounts ────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn accounts_add_list_remove_and_sync() {
    let edge = MockEdge::start().await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    let account = json!({
        "slotId": SLOT, "label": "Work", "email": "dev@example.com", "apiKeyName": "zeron",
        "createdAt": 1_700_000_000_000i64, "lastSyncAt": 1_700_000_100_000i64, "lastError": null,
        "keyStorage": "encrypted", "synced": { "projects": 2, "agents": 5, "bots": 1 }
    });
    let cursor = &edge.cursor;
    cursor.on("GET", "accounts", Reply::Json(200, json!({ "maxAccounts": 16, "accounts": [account] })));
    cursor.on(
        "POST",
        "accounts",
        Reply::Json(
            201,
            json!({
                "account": account, "deduplicated": false,
                "sync": { "slotId": SLOT, "projects": 2, "agents": 5, "bots": 1, "upserted": 8, "deleted": 0, "error": null }
            }),
        ),
    );
    cursor.on(
        "POST",
        "sync",
        Reply::Json(
            200,
            json!({ "results": [{ "slotId": SLOT, "projects": 2, "agents": 6, "bots": 1, "upserted": 1, "deleted": 0, "error": null }] }),
        ),
    );
    cursor.on(
        "DELETE",
        &format!("accounts/{SLOT}"),
        Reply::Json(200, json!({ "removed": true, "tombstonesPending": 0 })),
    );

    let list = client.cursor_cloud_accounts().await.unwrap();
    assert_eq!(list.max_accounts, 16);
    assert_eq!(list.accounts[0].slot_id, SLOT);
    assert_eq!(list.accounts[0].display_name(), "Work");
    assert_eq!(list.accounts[0].synced.agents, 5);

    let added = client
        .cursor_cloud_add_account("  key_secret  ", Some("Work"))
        .await
        .unwrap();
    assert!(!added.deduplicated);
    assert_eq!(added.sync.unwrap().upserted, 8);

    let synced = client.cursor_cloud_sync(Some(SLOT), true).await.unwrap();
    assert_eq!(synced.results[0].agents, 6);

    let removed = client.cursor_cloud_remove_account(SLOT).await.unwrap();
    assert!(removed.removed);

    let sent = |method: &str, path: &str| edge.cursor.calls(method, path).remove(0);
    assert_eq!(sent("POST", "accounts").body, json!({ "apiKey": "key_secret", "label": "Work" }));
    assert_eq!(sent("POST", "sync").body, json!({ "slotId": SLOT, "force": true }));
    for request in edge.cursor.requests() {
        assert!(
            request.authorization.as_deref().is_some_and(|a| a.starts_with("Bearer ")),
            "{} {} carries the user's bearer",
            request.method,
            request.path
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn edge_errors_come_back_as_their_message() {
    let edge = MockEdge::start().await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    edge.cursor.on(
        "POST",
        "accounts",
        Reply::Json(
            400,
            json!({ "error": "invalid_api_key", "message": "Cursor rejected that API key." }),
        ),
    );
    let err = client.cursor_cloud_add_account("nope", None).await.unwrap_err();
    assert_eq!(err, ClientError::HostError("Cursor rejected that API key.".into()));
    assert!(matches!(
        client.cursor_cloud_add_account("  ", None).await,
        Err(ClientError::InvalidArgument(_))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn bots_are_created_listed_and_deleted_through_the_edge() {
    let edge = MockEdge::start().await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    let view = json!({
        "id": bot_id(), "slotId": SLOT, "botId": BOT, "name": "Release bot", "description": null,
        "provider": "cursor-grokbot", "status": "idle", "accountEmail": "dev@example.com",
        "createdAt": 1, "updatedAt": 2
    });
    edge.cursor.on("GET", "bots", Reply::Json(200, json!({ "bots": [view] })));
    edge.cursor.on(
        "POST",
        "bots",
        Reply::Json(201, json!({ "bot": view, "created": true, "synced": true })),
    );
    edge.cursor.on(
        "DELETE",
        &format!("bots/{SLOT}/{BOT}"),
        Reply::Json(200, json!({ "removed": true, "remote": true, "tombstonePending": false })),
    );

    assert_eq!(client.cursor_cloud_bots().await.unwrap().bots[0].bot_id, BOT);
    let created = client
        .cursor_cloud_create_bot(&CursorCloudCreateBot {
            slot_id: Some(SLOT.into()),
            name: "Release bot".into(),
            description: None,
        })
        .await
        .unwrap();
    assert!(created.created);
    assert!(client.cursor_cloud_delete_bot(SLOT, BOT, true).await.unwrap().remote);
    assert_eq!(edge.cursor.calls("DELETE", &format!("bots/{SLOT}/{BOT}"))[0].query, "remote=1");
    assert_eq!(
        edge.cursor.calls("POST", "bots")[0].body,
        json!({ "slotId": SLOT, "name": "Release bot" })
    );
}

// ── a Cursor agent chat ─────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_chat_loads_its_transcript_without_a_room_then_streams_a_send() {
    let edge = MockEdge::start().await;
    let (_doc, _host) = edge_rows(&edge).await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    edge.cursor.on(
        "GET",
        &agent_path("transcript"),
        Reply::Json(
            200,
            json!({
                "slotId": SLOT, "agentId": AGENT, "chatId": chat_id(), "status": "ACTIVE",
                "messages": [
                    { "id": "m1", "role": "user", "text": "fix the build" },
                    { "id": "m2", "role": "assistant", "text": "Fixed." }
                ],
                "runs": [run("FINISHED", false)]
            }),
        ),
    );
    edge.cursor.on(
        "POST",
        &agent_path("send"),
        Reply::Json(201, json!({ "slotId": SLOT, "agentId": AGENT, "run": run("RUNNING", true) })),
    );
    edge.cursor.on(
        "GET",
        &agent_path("stream"),
        Reply::Sse(vec![
            json!({ "type": "status", "status": "RUNNING", "state": "running", "cursor": "c1" }),
            json!({ "type": "thinking", "text": "Looking", "cursor": "c2" }),
            json!({ "type": "assistant", "text": "Work", "cursor": "c3" }),
            json!({ "type": "tool", "callId": "t1", "name": "shell", "status": "running", "args": { "command": "cargo test" }, "cursor": "c4" }),
            json!({ "type": "tool", "callId": "t1", "name": "shell", "status": "completed", "result": "ok", "cursor": "c5" }),
            json!({ "type": "assistant", "text": "ing", "cursor": "c6" }),
            json!({ "type": "result", "runId": "run-1", "status": "finished", "text": "Working", "cursor": "c7" }),
            json!({ "type": "done", "cursor": "c8" }),
        ]),
    );

    let session = open_agent(&client).await;
    assert_eq!(
        transcript(&session),
        [
            (MessageRole::User, "fix the build".into()),
            (MessageRole::Assistant, "Fixed.".into())
        ]
    );
    // No chat2 room, no device room: the edge's Cursor routes are the transport.
    assert_eq!(edge.chat_sockets(&chat_id()), 0);
    assert!(edge.rows(&chat_id()).is_empty());
    assert!(edge.cursor.calls("GET", &agent_path("stream")).is_empty(), "idle: nothing to follow");
    let composer = session.composer();
    assert!(composer.host.online, "the edge hosts it");
    assert_eq!(composer.host.device_id, cursor_cloud::device_id(SLOT));
    assert!(!composer.live.turn_running);

    let SendOutcome::Started { .. } = send_text(&session, "now the lints") else {
        panic!("an idle agent starts a run");
    };
    assert_eq!(
        transcript(&session)[2],
        (MessageRole::User, "now the lints".into()),
        "the send shows at once"
    );
    wait_for("the run to finish", || {
        let snapshot = session.snapshot();
        snapshot.transcript().len() == 4
            && snapshot.transcript()[3].message.status == Some(MessageStatus::Complete)
            && !session.composer().live.turn_running
    })
    .await;

    let reply = session.snapshot().transcript()[3].clone();
    assert_eq!(texts(&session)[3], "Working");
    assert!(
        matches!(reply.parts()[0], MessagePart::Reasoning { ref text, .. } if text == "Looking"),
        "thinking first: {:?}",
        reply.parts()
    );
    assert!(
        reply.parts().iter().any(|p| matches!(
            p,
            MessagePart::Tool { resolved: true, is_error: false, .. }
        )),
        "the shell call ran: {:?}",
        reply.parts()
    );
    assert_eq!(
        edge.cursor.calls("POST", &agent_path("send"))[0].body,
        json!({ "prompt": "now the lints" })
    );
    assert!(edge.cursor.calls("GET", &agent_path("stream"))[0].query.is_empty());
    assert_eq!(edge.chat_sockets(&chat_id()), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_live_run_is_followed_steered_and_cancelled() {
    let edge = MockEdge::start().await;
    let (_doc, _host) = edge_rows(&edge).await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    edge.cursor.on(
        "GET",
        &agent_path("transcript"),
        Reply::Json(
            200,
            json!({
                "slotId": SLOT, "agentId": AGENT, "chatId": chat_id(), "status": "ACTIVE",
                // The unfinished reply is in the conversation; the stream
                // replays it, so it is not shown twice.
                "messages": [
                    { "id": "m1", "role": "user", "text": "refactor" },
                    { "id": "m2", "role": "assistant", "text": "Starting" }
                ],
                "runs": [run("RUNNING", true)]
            }),
        ),
    );
    edge.cursor.on(
        "GET",
        &agent_path("stream"),
        Reply::SseHold(vec![
            json!({ "type": "status", "status": "RUNNING", "state": "running", "cursor": "c1" }),
            json!({ "type": "assistant", "text": "Starting", "cursor": "c2" }),
        ]),
    );
    edge.cursor.on(
        "POST",
        &agent_path("steer"),
        Reply::Json(200, json!({ "slotId": SLOT, "agentId": AGENT, "runId": "run-1", "delivery": "steered" })),
    );
    edge.cursor.on(
        "POST",
        &agent_path("cancel"),
        Reply::Json(200, json!({ "slotId": SLOT, "agentId": AGENT, "runId": "run-1", "cancelled": true })),
    );

    let session = open_agent(&client).await;
    wait_for("the replayed reply", || {
        texts(&session) == ["refactor", "Starting"] && session.composer().live.turn_running
    })
    .await;
    assert!(session.snapshot().working);
    assert!(session.composer().live.can_interrupt);

    let SendOutcome::Steered { .. } = send_text(&session, "only the parser") else {
        panic!("a live run is steered");
    };
    wait_for("the steer", || !edge.cursor.calls("POST", &agent_path("steer")).is_empty()).await;
    assert_eq!(
        edge.cursor.calls("POST", &agent_path("steer"))[0].body,
        json!({ "prompt": "only the parser" })
    );
    assert!(edge.cursor.calls("POST", &agent_path("send")).is_empty(), "no second run");
    assert_eq!(texts(&session), ["refactor", "Starting", "only the parser"]);
    assert_eq!(
        session.snapshot().transcript()[1].message.status,
        Some(MessageStatus::Complete),
        "what follows the steer is a new entry below it"
    );

    session.interrupt().unwrap();
    wait_for("the cancel", || !edge.cursor.calls("POST", &agent_path("cancel")).is_empty()).await;
    wait_for("the run to stop", || !session.composer().live.turn_running).await;
    assert!(!session.snapshot().working);
    assert_eq!(edge.cursor.calls("POST", &agent_path("cancel"))[0].body, json!({}));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_stream_resumes_after_its_last_frame() {
    let edge = MockEdge::start().await;
    let (_doc, _host) = edge_rows(&edge).await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    edge.cursor.on(
        "GET",
        &agent_path("transcript"),
        Reply::Json(
            200,
            json!({ "messages": [{ "id": "m1", "role": "user", "text": "go" }], "runs": [run("RUNNING", true)] }),
        ),
    );
    edge.cursor.on_seq(
        "GET",
        &agent_path("stream"),
        vec![
            // Closes with the run unfinished.
            Reply::Sse(vec![
                json!({ "type": "assistant", "text": "one ", "cursor": "c1" }),
                json!({ "type": "assistant", "text": "two ", "cursor": "c2" }),
            ]),
            Reply::Sse(vec![
                json!({ "type": "assistant", "text": "three", "cursor": "c3" }),
                json!({ "type": "done", "cursor": "c4" }),
            ]),
        ],
    );

    let session = open_agent(&client).await;
    wait_for("the whole reply", || texts(&session) == ["go", "one two three"]).await;
    wait_for("it to end", || !session.composer().live.turn_running).await;
    let streams = edge.cursor.calls("GET", &agent_path("stream"));
    assert_eq!(streams.len(), 2);
    assert!(streams[0].query.is_empty());
    assert_eq!(streams[1].query, "cursor=c2");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_send_says_so_in_the_transcript() {
    let edge = MockEdge::start().await;
    let (_doc, _host) = edge_rows(&edge).await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    edge.cursor.on(
        "GET",
        &agent_path("transcript"),
        Reply::Json(200, json!({ "messages": [], "runs": [] })),
    );
    edge.cursor.on(
        "POST",
        &agent_path("send"),
        Reply::Json(502, json!({ "error": "upstream", "message": "Cursor didn't answer." })),
    );

    let session = open_agent(&client).await;
    send_text(&session, "hello?");
    wait_for("the failure", || {
        texts(&session).iter().any(|t| t.contains("Cursor didn't answer."))
    })
    .await;
    assert_eq!(texts(&session)[0], "hello?");
    assert!(!session.composer().live.turn_running, "nothing is running");
}

// ── a Grok Bot ──────────────────────────────────────────────────────────────

fn bot_entry(seq: u64, updated: u64, role: &str, text: &str) -> Value {
    json!({
        "seq": seq.to_string(), "updatedSeq": updated.to_string(), "kind": "message",
        "role": role, "text": text, "createdAt": 1_700_000_000_000i64 + seq as i64
    })
}

fn bot_turn(state: &str) -> Value {
    json!({
        "idle": state == "idle", "inFlight": state == "running",
        "queued": 0, "state": state
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bot_loads_entries_then_polls_a_send_until_its_turn_ends() {
    let edge = MockEdge::start().await;
    let (_doc, _host) = edge_rows(&edge).await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    edge.cursor.on_seq(
        "GET",
        &bot_path("entries"),
        vec![
            Reply::Json(
                200,
                json!({
                    "slotId": SLOT, "botId": BOT, "cursor": "2", "turn": bot_turn("idle"),
                    "entries": [bot_entry(1, 1, "user", "status?"), bot_entry(2, 2, "assistant", "All green.")]
                }),
            ),
            // A view coming on screen reads again; nothing changed.
            Reply::Json(
                200,
                json!({ "slotId": SLOT, "botId": BOT, "cursor": "2", "turn": bot_turn("idle"), "entries": [] }),
            ),
            Reply::Json(
                200,
                json!({
                    "slotId": SLOT, "botId": BOT, "cursor": "4", "turn": bot_turn("running"),
                    "entries": [bot_entry(3, 3, "user", "and tomorrow?"), bot_entry(4, 4, "assistant", "Checking")]
                }),
            ),
            Reply::Json(
                200,
                json!({
                    "slotId": SLOT, "botId": BOT, "cursor": "5", "turn": bot_turn("idle"),
                    "entries": [bot_entry(4, 5, "assistant", "Checking the calendar")]
                }),
            ),
        ],
    );
    edge.cursor.on(
        "POST",
        &bot_path("send"),
        Reply::Json(202, json!({ "slotId": SLOT, "botId": BOT, "messageId": "m", "delivery": "queued" })),
    );

    let session = open_bot(&client).await;
    assert_eq!(
        transcript(&session),
        [
            (MessageRole::User, "status?".into()),
            (MessageRole::Assistant, "All green.".into())
        ]
    );
    let composer = session.composer();
    assert_eq!(composer.title, "Release bot");
    assert!(composer.host.online);
    assert_eq!(composer.host.name.as_deref(), Some("dev@example.com"));
    assert!(!composer.live.turn_running);
    assert_eq!(edge.chat_sockets(&bot_id()), 0);

    let SendOutcome::Started { message_id } = send_text(&session, "and tomorrow?") else {
        panic!("an idle bot starts a turn");
    };
    assert_eq!(texts(&session)[2], "and tomorrow?", "the send shows at once");
    wait_for("the turn to end", || {
        texts(&session).last().is_some_and(|t| t == "Checking the calendar")
            && !session.composer().live.turn_running
    })
    .await;
    assert_eq!(
        texts(&session),
        ["status?", "All green.", "and tomorrow?", "Checking the calendar"],
        "the bot's own copy of the send is not shown twice"
    );
    assert_eq!(
        session.snapshot().transcript()[3].message.status,
        Some(MessageStatus::Complete)
    );
    assert_eq!(
        edge.cursor.calls("POST", &bot_path("send"))[0].body,
        json!({ "text": "and tomorrow?", "messageId": message_id })
    );
    let reads = edge.cursor.calls("GET", &bot_path("entries"));
    assert!(reads[0].query.is_empty(), "the first read is everything");
    assert_eq!(reads[1].query, "afterUpdatedSeq=2");
    assert_eq!(reads[2].query, "afterUpdatedSeq=2");
    assert_eq!(reads[3].query, "afterUpdatedSeq=4");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_bot_can_be_interrupted() {
    let edge = MockEdge::start().await;
    let (_doc, _host) = edge_rows(&edge).await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    edge.cursor.on_seq(
        "GET",
        &bot_path("entries"),
        vec![
            Reply::Json(
                200,
                json!({
                    "slotId": SLOT, "botId": BOT, "cursor": "2", "turn": bot_turn("running"),
                    "entries": [bot_entry(1, 1, "user", "long job"), bot_entry(2, 2, "assistant", "On it")]
                }),
            ),
            Reply::Json(
                200,
                json!({ "slotId": SLOT, "botId": BOT, "cursor": "2", "turn": bot_turn("running"), "entries": [] }),
            ),
            Reply::Json(
                200,
                json!({ "slotId": SLOT, "botId": BOT, "cursor": "2", "turn": bot_turn("running"), "entries": [] }),
            ),
            Reply::Json(
                200,
                json!({
                    "slotId": SLOT, "botId": BOT, "cursor": "3", "turn": bot_turn("idle"),
                    "entries": [bot_entry(2, 3, "assistant", "On it. Stopped.")]
                }),
            ),
        ],
    );
    edge.cursor.on(
        "POST",
        &bot_path("interrupt"),
        Reply::Json(200, json!({ "slotId": SLOT, "botId": BOT, "interrupted": true })),
    );

    let session = open_bot(&client).await;
    assert!(session.composer().live.turn_running);
    assert!(session.composer().live.can_interrupt);
    assert_eq!(
        session.snapshot().transcript()[1].message.status,
        Some(MessageStatus::Streaming),
        "the newest reply is still being written"
    );

    session.interrupt().unwrap();
    wait_for("the interrupt", || !edge.cursor.calls("POST", &bot_path("interrupt")).is_empty()).await;
    wait_for("the turn to end", || !session.composer().live.turn_running).await;
    assert_eq!(texts(&session), ["long job", "On it. Stopped."]);
    assert_eq!(
        session.snapshot().transcript()[1].message.status,
        Some(MessageStatus::Complete)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn bots_reach_the_workspace_and_leave_with_their_tombstone() {
    let edge = MockEdge::start().await;
    let (doc, host) = edge_rows(&edge).await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());

    wait_for("the bot row", || client.workspace().bots.len() == 1).await;
    let seen = client.workspace().bots[0].clone();
    assert_eq!(seen.name, "Release bot");
    assert_eq!(seen.bot_session_id, BOT, "ids past 2^53 stay whole");
    assert_eq!(seen.account_email.as_deref(), Some("dev@example.com"));
    // A bot is not a chat.
    assert!(client.workspace().session(&bot_id()).is_none());
    // An agent chat the edge hosts is online without ever checking in.
    let row = client.workspace().session(&chat_id()).unwrap().clone();
    assert!(row.device_online);

    assert!(matches!(
        client.open_session(&cursor_cloud::bot_row_id(SLOT, "9")),
        Err(ClientError::NotFound(_))
    ));

    doc.lock().unwrap().delete_bot(&bot_id());
    host.nudge();
    wait_for("the tombstone", || client.workspace().bots.is_empty()).await;
}
