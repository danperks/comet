//! Old Comet engines stored `planPending` (a written plan waiting for Build)
//! as a session status. Those rows must still decode — as a settled `idle`
//! run, the transcript's plan-awaiting-Build answer carries the rest — and a
//! rewrite must never put `planPending` back.

use loro::{LoroMap, ToJson};
use serde_json::json;
use zeron_doc::{RegistryDoc, RegistryRow, WorkspaceDoc, encode_hlc};
use zeron_proto::SessionStatus;

/// A `sessions` row exactly as an old engine pushed it to the registry.
fn old_engine_row() -> RegistryRow {
    let hlc = encode_hlc(1_790_000_000_000, 0, "dev-mac");
    serde_json::from_value(json!({
        "kind": "sessions",
        "id": "chat-plan",
        "seq": 812,
        "deleted": false,
        "fields": {
            "chatId": "chat-plan",
            "deviceId": "dev-mac",
            "status": "planPending",
            "startedAt": 1_789_999_990_000_i64,
            "updatedAt": 1_790_000_000_000_i64,
            "waitingForSubagents": 0,
            "sleepingUntilMs": null,
            "sleepReason": null
        },
        "clocks": {
            "chatId": hlc,
            "deviceId": hlc,
            "status": hlc,
            "startedAt": hlc,
            "updatedAt": hlc,
            "waitingForSubagents": hlc,
            "sleepingUntilMs": hlc,
            "sleepReason": hlc
        }
    }))
    .expect("old engine row shape")
}

#[test]
fn registry_reads_plan_pending_as_idle_and_never_writes_it_back() {
    let mut registry = RegistryDoc::new("dev-phone");
    registry.apply_state(812, true, 0, vec![old_engine_row()]);

    let sessions = registry.read_all().unwrap().sessions;
    assert_eq!(sessions.len(), 1, "the row is not skipped");
    assert_eq!(sessions[0].chat_id, "chat-plan");
    assert_eq!(sessions[0].status, SessionStatus::Idle);

    registry.upsert_session(&sessions[0]).unwrap();
    let batch = registry.take_pushable().pop().expect("pending batch");
    let set = batch.ops[0].set.as_ref().expect("upsert fields");
    assert_eq!(set["status"], json!("idle"));
}

#[test]
fn workspace_doc_reads_plan_pending_as_idle_and_never_writes_it_back() {
    let ws = WorkspaceDoc::new();
    let row = ws
        .doc()
        .get_map("sessions")
        .insert_container("chat-plan", LoroMap::new())
        .unwrap();
    row.insert("chatId", "chat-plan").unwrap();
    row.insert("deviceId", "dev-mac").unwrap();
    row.insert("status", "planPending").unwrap();
    row.insert("startedAt", 1_789_999_990_000_i64).unwrap();
    row.insert("updatedAt", 1_790_000_000_000_i64).unwrap();
    row.insert("waitingForSubagents", 0_i64).unwrap();
    ws.doc().commit();

    let sessions = ws.read_sessions().unwrap();
    assert_eq!(sessions.len(), 1, "the row is not skipped");
    assert_eq!(sessions[0].status, SessionStatus::Idle);

    ws.upsert_session(&sessions[0]).unwrap();
    let status = ws
        .doc()
        .get_map("sessions")
        .get_deep_value()
        .to_json_value()["chat-plan"]["status"]
        .clone();
    assert_eq!(status, json!("idle"));
}
