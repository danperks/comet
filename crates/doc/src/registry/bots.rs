//! Bot rows: Grok Bot sessions the edge mirrors from the person's Cursor
//! accounts (`edge/src/cursor-cloud/rows.ts` `botRow`).
//!
//! The edge's `CursorCloudAccount` is the only production writer (as
//! `cursor-cloud`): it upserts a row when a bot is created or its turn
//! changes state, and tombstones it when the bot or its account is removed.
//! Devices read. [`RegistryDoc::upsert_bot`] writes the same row shape for
//! the edge's stand-ins (tests, a mock edge); no app calls it.

use super::*;
use zeron_proto::Bot;

impl RegistryDoc {
    /// Write a bot row exactly as `botRow` in `rows.ts` does.
    pub fn upsert_bot(&mut self, bot: &Bot) {
        let set = fields([
            ("id", json!(bot.id)),
            ("name", json!(bot.name)),
            ("description", opt_str(bot.description.as_deref())),
            ("provider", json!(bot.provider)),
            ("deviceId", json!(bot.device_id)),
            ("accountSlot", json!(bot.account_slot)),
            ("accountEmail", opt_str(bot.account_email.as_deref())),
            ("botSessionId", json!(bot.bot_session_id)),
            ("status", json!(bot.status)),
            ("createdAt", json!(bot.created_at.timestamp_millis())),
            ("updatedAt", json!(bot.updated_at.timestamp_millis())),
        ]);
        self.write(KIND_BOTS, &bot.id.clone(), OpKind::Upsert, set);
    }

    /// Tombstone a bot row (the edge does this when a bot or its account goes).
    pub fn delete_bot(&mut self, id: &str) -> bool {
        let existed = self.row_exists(KIND_BOTS, id);
        self.delete_row_ops(&[(KIND_BOTS, id)]);
        existed
    }

    /// One bot, overlay applied (`None` when missing, deleted, or unreadable).
    pub fn bot(&self, id: &str) -> Option<Bot> {
        self.overlay_row(KIND_BOTS, id)
            .and_then(|row| row_to::<crate::workspace::RawBot>(&row))
            .map(Bot::from)
    }

    /// Every live bot, ordered by id.
    pub fn bots(&self) -> Vec<Bot> {
        let mut bots = self.read_cached::<crate::workspace::RawBot, Bot>(KIND_BOTS, Bot::from);
        bots.sort_by(|a, b| a.id.cmp(&b.id));
        bots
    }
}

#[cfg(test)]
mod tests {
    //! The rows `edge/src/cursor-cloud/rows.ts` pushes, as the registry holds
    //! them: JSON field for field what `projectSpaceRow`, `inboxSpaceRow`,
    //! `agentChatRow` and `botRow` produce (absent values are `null`).

    use serde_json::json;

    use super::*;

    const SLOT: &str = "k0123456789";

    fn row(kind: &str, id: &str, fields: Value) -> RegistryRow {
        let fields: BTreeMap<String, Value> = fields
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let clocks = fields
            .keys()
            .map(|k| (k.clone(), encode_hlc(10, 0, "cursor-cloud")))
            .collect();
        RegistryRow {
            kind: kind.into(),
            id: id.into(),
            seq: 1,
            deleted: false,
            del_hlc: None,
            fields,
            clocks,
        }
    }

    fn tombstone(kind: &str, id: &str) -> RegistryRow {
        RegistryRow {
            kind: kind.into(),
            id: id.into(),
            seq: 2,
            deleted: true,
            del_hlc: Some(encode_hlc(20, 0, "cursor-cloud")),
            fields: BTreeMap::new(),
            clocks: BTreeMap::new(),
        }
    }

    fn project_space() -> RegistryRow {
        let id = format!("cursor-proj:{SLOT}:proj_1");
        row(
            "spaces",
            &id,
            json!({
                "id": id,
                "deviceId": format!("cursor-cloud:{SLOT}"),
                "path": "cursor-cloud://project/proj_1",
                "name": "Billing rewrite",
                "gitDetected": false,
                "createdAt": 1_700_000_000_000_i64,
                "provider": "cursor-cloud",
                "cursorAccountSlot": SLOT,
                "cursorAccountEmail": "dev@example.com",
                "cursorProjectId": "proj_1",
                "cursorCoordinatorAgentId": "bc-coord",
                "cursorUrl": "https://cursor.com/agents/proj_1",
                "cursorStatus": "ACTIVE"
            }),
        )
    }

    fn inbox_space() -> RegistryRow {
        let id = format!("cursor-inbox:{SLOT}");
        row(
            "spaces",
            &id,
            json!({
                "id": id,
                "deviceId": format!("cursor-cloud:{SLOT}"),
                "path": format!("cursor-cloud://inbox/{SLOT}"),
                "name": "Cursor Cloud (dev@example.com)",
                "gitDetected": false,
                "createdAt": 1_700_000_000_000_i64,
                "provider": "cursor-cloud",
                "cursorAccountSlot": SLOT,
                "cursorAccountEmail": "dev@example.com"
            }),
        )
    }

    fn agent_chat(agent: &str, space: &str, role: Value, project: Value, archived: bool) -> RegistryRow {
        let id = format!("cursor-agent:{SLOT}:{agent}");
        row(
            "chats",
            &id,
            json!({
                "id": id,
                "deviceId": format!("cursor-cloud:{SLOT}"),
                "spaceId": space,
                "title": format!("Agent {agent}"),
                "archived": archived,
                "createdAt": 1_700_000_100_000_i64,
                "roomGen": 2,
                "provider": "cursor-cloud",
                "cursorAccountSlot": SLOT,
                "cursorAgentId": agent,
                "cursorProjectId": project,
                "cursorRole": role,
                "cursorStatus": if archived { "ARCHIVED" } else { "ACTIVE" },
                "cursorUrl": null
            }),
        )
    }

    fn bot_row() -> RegistryRow {
        let id = format!("cursor-bot:{SLOT}:1234567890123456789");
        row(
            "bots",
            &id,
            json!({
                "id": id,
                "kind": "bots",
                "name": "Triage bot",
                "description": null,
                "provider": "cursor-grokbot",
                "deviceId": format!("cursor-cloud:{SLOT}"),
                "accountSlot": SLOT,
                "accountEmail": "dev@example.com",
                "botSessionId": "1234567890123456789",
                "status": "running",
                "createdAt": 1_700_000_200_000_i64,
                "updatedAt": 1_700_000_300_000_i64
            }),
        )
    }

    fn everything() -> Vec<RegistryRow> {
        let project = format!("cursor-proj:{SLOT}:proj_1");
        vec![
            project_space(),
            inbox_space(),
            agent_chat("bc-coord", &project, json!("coordinator"), json!("proj_1"), false),
            agent_chat("bc-worker", &project, json!("worker"), json!("proj_1"), false),
            agent_chat("bc-solo", &format!("cursor-inbox:{SLOT}"), Value::Null, Value::Null, true),
            bot_row(),
        ]
    }

    fn loaded() -> RegistryDoc {
        let mut doc = RegistryDoc::new("ios-1");
        doc.apply_state(2, true, 0, everything());
        doc
    }

    #[test]
    fn project_and_inbox_spaces_decode_with_their_cursor_metadata() {
        let doc = loaded();
        let project = doc.space(&format!("cursor-proj:{SLOT}:proj_1")).unwrap().unwrap();
        assert_eq!(project.device_id, format!("cursor-cloud:{SLOT}"));
        assert_eq!(project.path, "cursor-cloud://project/proj_1");
        assert_eq!(project.display_name(), "Billing rewrite");
        assert!(!project.git_detected);
        assert_eq!(project.created_at.timestamp_millis(), 1_700_000_000_000);
        assert_eq!(project.provider.as_deref(), Some("cursor-cloud"));
        assert_eq!(project.cursor_account_slot.as_deref(), Some(SLOT));
        assert_eq!(project.cursor_account_email.as_deref(), Some("dev@example.com"));
        assert_eq!(project.cursor_project_id.as_deref(), Some("proj_1"));
        assert_eq!(project.cursor_coordinator_agent_id.as_deref(), Some("bc-coord"));
        assert_eq!(project.cursor_url.as_deref(), Some("https://cursor.com/agents/proj_1"));
        assert_eq!(project.cursor_status.as_deref(), Some("ACTIVE"));
        assert!(project.is_cursor_cloud());

        // An inbox has no project: the edge sends none of those fields.
        let inbox = doc.space(&format!("cursor-inbox:{SLOT}")).unwrap().unwrap();
        assert_eq!(inbox.path, format!("cursor-cloud://inbox/{SLOT}"));
        assert_eq!(inbox.cursor_project_id, None);
        assert_eq!(inbox.cursor_coordinator_agent_id, None);
        assert_eq!(inbox.cursor_status, None);
        assert!(inbox.is_cursor_cloud());
    }

    #[test]
    fn agent_chats_decode_as_chat2_chats_on_the_virtual_device() {
        let doc = loaded();
        let coordinator = doc.chat(&format!("cursor-agent:{SLOT}:bc-coord")).unwrap().unwrap();
        assert_eq!(coordinator.device_id, format!("cursor-cloud:{SLOT}"));
        assert_eq!(coordinator.space_id.as_deref(), Some(&*format!("cursor-proj:{SLOT}:proj_1")));
        assert_eq!(coordinator.room_gen, Some(2));
        assert_eq!(coordinator.provider.as_deref(), Some("cursor-cloud"));
        assert_eq!(coordinator.cursor_agent_id.as_deref(), Some("bc-coord"));
        assert_eq!(coordinator.cursor_project_id.as_deref(), Some("proj_1"));
        assert_eq!(coordinator.cursor_role.as_deref(), Some("coordinator"));
        assert_eq!(coordinator.cursor_status.as_deref(), Some("ACTIVE"));
        assert_eq!(coordinator.cursor_url, None);
        assert!(!coordinator.archived);
        assert!(coordinator.is_cursor_cloud());
        assert_eq!(
            coordinator.cursor_target(),
            Some(zeron_proto::cursor_cloud::CursorTarget::Agent {
                slot: SLOT.into(),
                agent_id: "bc-coord".into()
            })
        );

        // A standalone agent: null role and project, archived upstream.
        let solo = doc.chat(&format!("cursor-agent:{SLOT}:bc-solo")).unwrap().unwrap();
        assert_eq!(solo.cursor_role, None);
        assert_eq!(solo.cursor_project_id, None);
        assert_eq!(solo.space_id.as_deref(), Some(&*format!("cursor-inbox:{SLOT}")));
        assert!(solo.archived);
        assert_eq!(solo.cursor_status.as_deref(), Some("ARCHIVED"));

        assert_eq!(doc.read_chats().unwrap().len(), 3);
    }

    #[test]
    fn bot_rows_decode_into_bots() {
        let doc = loaded();
        let id = format!("cursor-bot:{SLOT}:1234567890123456789");
        let bot = doc.bot(&id).expect("the bot row decodes");
        assert_eq!(bot.id, id);
        assert_eq!(bot.name, "Triage bot");
        assert_eq!(bot.description, None);
        assert_eq!(bot.provider, "cursor-grokbot");
        assert_eq!(bot.device_id, format!("cursor-cloud:{SLOT}"));
        assert_eq!(bot.account_slot, SLOT);
        assert_eq!(bot.account_email.as_deref(), Some("dev@example.com"));
        // (Past 2^53: it stays text.)
        assert_eq!(bot.bot_session_id, "1234567890123456789");
        assert!(bot.is_running());
        assert_eq!(bot.created_at.timestamp_millis(), 1_700_000_200_000);
        assert_eq!(bot.updated_at.timestamp_millis(), 1_700_000_300_000);
        assert_eq!(doc.bots(), vec![bot.clone()]);
        assert_eq!(doc.read_all().unwrap().bots, vec![bot]);
        // A bot is not a chat or a space.
        assert!(doc.chat(&id).unwrap().is_none());
        assert!(doc.space(&id).unwrap().is_none());
    }

    #[test]
    fn a_written_bot_reads_back_and_leaves_with_its_tombstone() {
        let mut doc = RegistryDoc::new("cursor-cloud");
        let bot = Bot {
            id: format!("cursor-bot:{SLOT}:1234567890123456789"),
            name: "Release bot".into(),
            description: Some("ships".into()),
            provider: "cursor-grokbot".into(),
            device_id: format!("cursor-cloud:{SLOT}"),
            account_slot: SLOT.into(),
            account_email: None,
            bot_session_id: "1234567890123456789".into(),
            status: "running".into(),
            created_at: chrono::DateTime::from_timestamp_millis(1_700_000_000_000).unwrap(),
            updated_at: chrono::DateTime::from_timestamp_millis(1_700_000_050_000).unwrap(),
        };
        doc.upsert_bot(&bot);
        assert_eq!(doc.bot(&bot.id), Some(bot.clone()));
        assert_eq!(doc.read_all().unwrap().bots, vec![bot.clone()]);
        assert!(doc.delete_bot(&bot.id));
        assert!(doc.bot(&bot.id).is_none());
        assert!(doc.bots().is_empty());
    }

    #[test]
    fn tombstones_remove_rows_cleanly() {
        let mut doc = loaded();
        let bot = format!("cursor-bot:{SLOT}:1234567890123456789");
        let agent = format!("cursor-agent:{SLOT}:bc-worker");
        let project = format!("cursor-proj:{SLOT}:proj_1");
        let _ = doc.apply_rows(
            3,
            vec![tombstone("bots", &bot), tombstone("chats", &agent), tombstone("spaces", &project)],
        );
        assert!(doc.bots().is_empty());
        assert!(doc.bot(&bot).is_none());
        assert!(doc.chat(&agent).unwrap().is_none());
        assert!(doc.space(&project).unwrap().is_none());
        let state = doc.read_all().unwrap();
        assert!(state.bots.is_empty());
        assert_eq!(state.chats.len(), 2);
        assert_eq!(state.spaces.len(), 1);
    }

    #[test]
    fn an_incremental_refresh_follows_bot_rows() {
        let mut doc = RegistryDoc::new("ios-1");
        doc.apply_state(1, true, 0, vec![inbox_space()]);
        let mut state = doc.read_all().unwrap();
        assert!(state.bots.is_empty());
        doc.drain_changes();

        let _ = doc.apply_rows(2, vec![bot_row()]);
        let changes = doc.drain_changes();
        doc.refresh_state(&mut state, &changes).unwrap();
        assert_eq!(state, doc.read_all().unwrap());
        assert_eq!(state.bots.len(), 1);

        let id = format!("cursor-bot:{SLOT}:1234567890123456789");
        let _ = doc.apply_rows(3, vec![tombstone("bots", &id)]);
        let changes = doc.drain_changes();
        doc.refresh_state(&mut state, &changes).unwrap();
        assert!(state.bots.is_empty());
        assert_eq!(state, doc.read_all().unwrap());
    }

    #[test]
    fn a_bot_row_missing_what_its_id_spells_out_still_reads() {
        let id = format!("cursor-bot:{SLOT}:42");
        let mut doc = RegistryDoc::new("ios-1");
        doc.apply_state(1, true, 0, vec![row("bots", &id, json!({ "id": id, "name": "Old" }))]);
        let bot = doc.bot(&id).unwrap();
        assert_eq!(bot.account_slot, SLOT);
        assert_eq!(bot.bot_session_id, "42");
        assert_eq!(bot.device_id, format!("cursor-cloud:{SLOT}"));
        assert_eq!(bot.status, "idle");
    }

    #[test]
    fn ordinary_rows_gain_no_cursor_fields() {
        let mut doc = RegistryDoc::new("mac-1");
        doc.upsert_chat(&zeron_proto::Chat {
            id: "c1".into(),
            device_id: "mac-1".into(),
            ..Default::default()
        })
        .unwrap();
        doc.upsert_space(&zeron_proto::Space {
            id: "s1".into(),
            device_id: "mac-1".into(),
            path: "/p".into(),
            ..Default::default()
        })
        .unwrap();
        let pushed: Vec<RowOp> = doc.take_pushable().into_iter().flat_map(|b| b.ops).collect();
        assert_eq!(pushed.len(), 2);
        for op in pushed {
            let keys: Vec<&String> = op.set.as_ref().unwrap().keys().collect();
            assert!(
                keys.iter().all(|k| !k.starts_with("cursor") && *k != "provider"),
                "{keys:?}"
            );
        }
        let chat = doc.chat("c1").unwrap().unwrap();
        assert_eq!(chat.provider, None);
        assert!(!chat.is_cursor_cloud());
    }

    #[test]
    fn a_cursor_chat_written_back_keeps_its_stamps() {
        let mut doc = loaded();
        let chat = doc.chat(&format!("cursor-agent:{SLOT}:bc-coord")).unwrap().unwrap();
        doc.upsert_chat(&chat).unwrap();
        assert_eq!(doc.chat(&chat.id).unwrap().unwrap(), chat);
        let space = doc.space(&format!("cursor-proj:{SLOT}:proj_1")).unwrap().unwrap();
        doc.upsert_space(&space).unwrap();
        assert_eq!(doc.space(&space.id).unwrap().unwrap().cursor_project_id.as_deref(), Some("proj_1"));
    }
}
