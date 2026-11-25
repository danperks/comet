//! SearchChats RPC: the engine half of the `search_chats` MCP tool.
//!
//! The contract under test: a hit names the chat and, per matching message,
//! the `read_chat` offset that lands on it; titles match without a
//! transcript; the reply counts what it scanned so a miss can be told from a
//! skip; and the method follows `targetDeviceId` to the addressed device.

use std::sync::Arc;

use serde_json::json;
use zeron_doc::{MessagePart, MessageRole, MessageStatus, SessionMessageEntry};
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_proto::HarnessId;
use zeron_proto::chat_search::SearchChatsResult;
use zeron_rpc::methods;

fn assemble(dir: &std::path::Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    EngineCore::assemble(dir, Arc::new(HarnessRegistry::new()), HarnessId::Mock, None)
        .expect("engine core assembles")
}

/// A project on THIS device: the search only scans chats this engine hosts,
/// and a chat inherits its project's device.
async fn project(client: &zeron_rpc::RpcClient, device_id: &str) {
    client
        .call(
            methods::MUTATE,
            json!({ "op": "createSpace", "spaceId": "space-1", "deviceId": device_id, "path": "/tmp" }),
        )
        .await
        .expect("create space");
}

async fn chat(client: &zeron_rpc::RpcClient, id: &str, title: &str) {
    client
        .call(
            methods::MUTATE,
            json!({ "op": "createChat", "chatId": id, "spaceId": "space-1" }),
        )
        .await
        .expect("create chat");
    client
        .call(
            methods::MUTATE,
            json!({ "op": "renameChat", "chatId": id, "title": title }),
        )
        .await
        .expect("rename chat");
}

fn entry(id: &str, role: MessageRole, body: &str) -> SessionMessageEntry {
    SessionMessageEntry {
        id: id.into(),
        role,
        parts: vec![MessagePart::Text {
            id: format!("{id}-t"),
            text: body.into(),
        }],
        created_at: 1_755_000_000_000,
        device_id: "dev-a".into(),
        status: Some(MessageStatus::Complete),
        continuation_of: None,
        duration_ms: None,
    }
}

fn push(core: &EngineCore, chat_id: &str, entries: &[SessionMessageEntry]) {
    let handle = core.doc_host.open(chat_id).expect("open");
    for entry in entries {
        handle.doc().push_message(entry).expect("push");
    }
}

async fn search(client: &zeron_rpc::RpcClient, params: serde_json::Value) -> SearchChatsResult {
    let reply = client
        .call(methods::SEARCH_CHATS, params)
        .await
        .expect("SearchChats");
    serde_json::from_value(reply).expect("result shape")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_finds_messages_and_titles_with_read_chat_offsets() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());
    project(&client, &core.device_id).await;
    chat(&client, "chat-refund", "Refund bug").await;
    chat(&client, "chat-sidebar", "Sidebar polish").await;
    chat(&client, "chat-empty", "Refund follow-up").await;

    push(
        &core,
        "chat-refund",
        &[
            entry("u-1", MessageRole::User, "why do refunds double-charge?"),
            entry(
                "a-1",
                MessageRole::Assistant,
                "The retry path charges twice.",
            ),
            entry("u-2", MessageRole::User, "ok, fix it"),
        ],
    );
    push(
        &core,
        "chat-sidebar",
        &[entry("u-3", MessageRole::User, "tighten the sidebar rail")],
    );

    let result = search(&client, json!({ "query": "refund" })).await;
    assert_eq!(result.chats_searched, 3, "every hosted chat is scanned");
    assert!(!result.truncated);

    let ids: Vec<&str> = result.hits.iter().map(|h| h.chat_id.as_str()).collect();
    assert!(ids.contains(&"chat-refund"), "{ids:?}");
    assert!(
        ids.contains(&"chat-empty"),
        "a title match needs no transcript: {ids:?}"
    );
    assert!(!ids.contains(&"chat-sidebar"), "{ids:?}");

    let hit = result
        .hits
        .iter()
        .find(|h| h.chat_id == "chat-refund")
        .expect("refund hit");
    assert!(hit.title_match);
    assert_eq!(hit.device_id, core.device_id);
    assert_eq!(hit.total_messages, 3);
    assert_eq!(hit.total_matches, 1, "one message says refund");
    let found = &hit.matches[0];
    assert_eq!(found.message_id, "u-1");
    assert_eq!(found.role, "user");
    assert_eq!(found.text, "why do refunds double-charge?");
    // read_chat's window ends `offset` messages before the newest: two newer
    // messages (a-1, u-2) are skipped and u-1 is the newest one returned.
    assert_eq!(found.offset, 2);

    let empty = result
        .hits
        .iter()
        .find(|h| h.chat_id == "chat-empty")
        .expect("title-only hit");
    assert!(empty.title_match);
    assert!(empty.matches.is_empty());

    // After a restart nothing is open: the scan reads stored snapshots
    // without opening the chats.
    core.shutdown().await;
    drop((client, core));
    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());
    let reread = search(&client, json!({ "query": "retry path" })).await;
    assert_eq!(reread.hits.len(), 1, "{reread:?}");
    assert_eq!(reread.hits[0].chat_id, "chat-refund");
    assert_eq!(reread.hits[0].matches[0].message_id, "a-1");
    assert_eq!(reread.hits[0].matches[0].offset, 1);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_requires_every_term_honours_filters_and_routes_by_device() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());
    project(&client, &core.device_id).await;
    chat(&client, "chat-a", "Alpha").await;
    chat(&client, "chat-b", "Beta").await;
    push(
        &core,
        "chat-a",
        &[entry("u", MessageRole::User, "deploy the edge worker")],
    );
    push(
        &core,
        "chat-b",
        &[entry("u", MessageRole::User, "deploy the app")],
    );

    assert_eq!(
        search(&client, json!({ "query": "deploy" }))
            .await
            .hits
            .len(),
        2
    );
    let narrowed = search(&client, json!({ "query": "deploy edge" })).await;
    assert_eq!(narrowed.hits.len(), 1, "{narrowed:?}");
    assert_eq!(narrowed.hits[0].chat_id, "chat-a");
    let phrase = search(&client, json!({ "query": "\"the app\"" })).await;
    assert_eq!(phrase.hits.len(), 1);
    assert_eq!(phrase.hits[0].chat_id, "chat-b");
    let other_project = search(&client, json!({ "query": "deploy", "spaceId": "nope" })).await;
    assert!(other_project.hits.is_empty());
    assert_eq!(other_project.chats_searched, 0);

    client
        .call(
            methods::MUTATE,
            json!({ "op": "setChatArchived", "chatId": "chat-a", "archived": true }),
        )
        .await
        .expect("archive");
    let unarchived = search(&client, json!({ "query": "deploy" })).await;
    let ids: Vec<&str> = unarchived.hits.iter().map(|h| h.chat_id.as_str()).collect();
    assert_eq!(ids, vec!["chat-b"], "archived chats are skipped by default");
    let with_archived = search(
        &client,
        json!({ "query": "deploy", "includeArchived": true }),
    )
    .await;
    assert_eq!(with_archived.hits.len(), 2);

    for bad in [
        json!({ "query": "   " }),
        json!({ "query": "x".repeat(300) }),
    ] {
        assert!(
            client.call(methods::SEARCH_CHATS, bad).await.is_err(),
            "an empty or oversized query is a caller error, not an empty result"
        );
    }

    // Addressed to this device, it answers; addressed elsewhere, it forwards
    // (and with no relay configured, says so).
    let own = search(
        &client,
        json!({ "query": "deploy", "targetDeviceId": core.device_id }),
    )
    .await;
    assert_eq!(own.hits.len(), 1);
    let elsewhere = client
        .call(
            methods::SEARCH_CHATS,
            json!({ "query": "deploy", "targetDeviceId": "dev-elsewhere" }),
        )
        .await;
    assert!(
        elsewhere
            .as_ref()
            .is_err_and(|e| e.to_string().contains("dev-elsewhere")),
        "{elsewhere:?}"
    );

    core.shutdown().await;
}
