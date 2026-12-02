//! Agent rows (`zeron_proto::agents`). One row per Agent; every setting is its
//! own field, so two devices changing different settings never overwrite each
//! other (per-field LWW). Field names are the row's camelCase serde names.

use super::*;
use zeron_proto::agents::{AgentPatch, AgentRow, AgentState, cmp_agent_order};
use zeron_proto::{pin_order_key_between, valid_pin_order_key};

pub const KIND_AGENTS: &str = "agents";

/// An Agent and its coordinator chat archive and restore together, whichever
/// of the two the user did it from. The state `agent` should be in when its
/// coordinator chat is `archived`, or `None` when it already agrees. Paused
/// counts as live; a restore brings a Paused-then-archived Agent back Active
/// (the pause is not kept across an archive).
pub fn agent_state_for_coordinator(agent: &AgentRow, archived: bool) -> Option<AgentState> {
    if (agent.state == AgentState::Archived) == archived {
        return None;
    }
    Some(if archived {
        AgentState::Archived
    } else {
        AgentState::Active
    })
}

/// An Agent state [`RegistryDoc::reconcile_agent_states`] repaired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentStateRepair {
    pub agent_id: String,
    pub chat_id: String,
    pub from: AgentState,
    pub to: AgentState,
}

/// A coordinator chat [`RegistryDoc::reconcile_agent_names`] retitled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentNameRepair {
    pub agent_id: String,
    pub chat_id: String,
    pub name: String,
}

impl RegistryDoc {
    /// Rename `chat_id` and, when it is an Agent's coordinator, the Agent
    /// with it in one write: the two share one name, whichever the user
    /// renamed ([`Self::update_agent`] is the other direction). The caller
    /// bounds a coordinator's title as an Agent name
    /// (`zeron_proto::agents::validate_name`). `false` when there is no such
    /// chat.
    pub fn rename_chat_with_agent(&mut self, chat_id: &str, title: &str) -> Result<bool, DocError> {
        let Some(agent) = self.agents().into_iter().find(|a| a.chat_id == chat_id) else {
            return self.rename_chat(chat_id, title);
        };
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.update_agent(
            &agent.id,
            &AgentPatch {
                name: Some(title.to_owned()),
                ..Default::default()
            },
        )?;
        Ok(true)
    }

    /// Retitle the coordinator chats of the Agents `device_id` hosts whose
    /// title is not the Agent's name: a client or engine from before the two
    /// were renamed together wrote one of them alone. The name wins, since
    /// it is what every Agent row shows; only the chat's `title` is written.
    /// Archived Agents, and Agents whose coordinator chat this replica does
    /// not have, are left alone. Idempotent.
    pub fn reconcile_agent_names(
        &mut self,
        device_id: &str,
    ) -> Result<Vec<AgentNameRepair>, DocError> {
        let repairs: Vec<AgentNameRepair> = self
            .agents()
            .into_iter()
            .filter(|agent| agent.device_id == device_id && agent.state != AgentState::Archived)
            .filter_map(|agent| {
                let chat = self.overlay_row(KIND_CHATS, &agent.chat_id)?;
                let title = chat.fields.get("title").and_then(Value::as_str);
                (title != Some(agent.name.as_str())).then(|| AgentNameRepair {
                    agent_id: agent.id,
                    chat_id: agent.chat_id,
                    name: agent.name,
                })
            })
            .collect();
        for repair in &repairs {
            self.rename_chat(&repair.chat_id, &repair.name)?;
        }
        Ok(repairs)
    }

    /// Archive or restore `chat_id` and, when it is an Agent's coordinator,
    /// the Agent with it ([`agent_state_for_coordinator`]) in one write.
    /// `false` when there is no such chat.
    pub fn set_chat_archived_with_agent(
        &mut self,
        chat_id: &str,
        archived: bool,
    ) -> Result<bool, DocError> {
        if !self.set_chat_archived(chat_id, archived)? {
            return Ok(false);
        }
        let agents = self.agents();
        let changed = agents.iter().find_map(|agent| {
            (agent.chat_id == chat_id)
                .then(|| agent_state_for_coordinator(agent, archived))
                .flatten()
                .map(|state| (agent.id.clone(), state))
        });
        if let Some((id, state)) = changed {
            self.patch_agent(
                &id,
                &AgentPatch {
                    state: Some(state),
                    ..Default::default()
                },
            )?;
        }
        Ok(true)
    }

    /// Repair the Agents `device_id` hosts whose state disagrees with their
    /// coordinator chat's `archived` flag ([`agent_state_for_coordinator`]):
    /// an older client that wrote only the chat flag, or a write that landed
    /// half-way. Both rows are read here, from the doc, so a host calling
    /// this under the doc's lock never compares one write's Agent with an
    /// earlier write's chat. Only the Agent's `state` is written: the chat
    /// flag is the user's and keeps its stamp. Only the current coordinator
    /// counts (not the previous chat a refresh archived), and an Agent whose
    /// coordinator chat this replica does not have is left alone: a missing
    /// row says nothing about archiving. Idempotent.
    pub fn reconcile_agent_states(
        &mut self,
        device_id: &str,
    ) -> Result<Vec<AgentStateRepair>, DocError> {
        let repairs: Vec<AgentStateRepair> = self
            .agents()
            .into_iter()
            .filter(|agent| agent.device_id == device_id)
            .filter_map(|agent| {
                let chat = self.overlay_row(KIND_CHATS, &agent.chat_id)?;
                let archived = chat.fields.get("archived").and_then(Value::as_bool) == Some(true);
                let to = agent_state_for_coordinator(&agent, archived)?;
                Some(AgentStateRepair {
                    agent_id: agent.id,
                    chat_id: agent.chat_id,
                    from: agent.state,
                    to,
                })
            })
            .collect();
        for repair in &repairs {
            self.patch_agent(
                &repair.agent_id,
                &AgentPatch {
                    state: Some(repair.to),
                    ..Default::default()
                },
            )?;
        }
        Ok(repairs)
    }

    /// Live Agents in synced order (valid `orderKey` first, then oldest first).
    /// A row that does not parse (a newer client's shape this build cannot
    /// read) is skipped rather than failing the list.
    pub fn agents(&self) -> Vec<AgentRow> {
        let mut agents: Vec<AgentRow> = self
            .overlay_rows(KIND_AGENTS)
            .into_iter()
            .filter_map(|row| agent_from_row(&row))
            .collect();
        agents.sort_by(cmp_agent_order);
        agents
    }

    /// Reorder non-archived Agents by updating `orderKey` with `OpKind::Update`
    /// (never `OpKind::Upsert`, so deleted rows are never revived). Unknown,
    /// duplicate, and archived IDs are ignored, and any remaining non-archived
    /// Agents are appended in their existing order so concurrent creates are
    /// never dropped. Emits zero ops if the target order is already satisfied.
    pub fn reorder_agents(&mut self, ordered_ids: &[String]) -> Result<(), DocError> {
        let live: Vec<AgentRow> = self
            .agents()
            .into_iter()
            .filter(|a| a.state != AgentState::Archived)
            .collect();
        if live.len() <= 1 {
            return Ok(());
        }

        let by_id: HashMap<&str, usize> = live
            .iter()
            .enumerate()
            .map(|(i, a)| (a.id.as_str(), i))
            .collect();
        let mut target_indices: Vec<usize> = Vec::with_capacity(live.len());
        let mut seen: HashSet<usize> = HashSet::with_capacity(live.len());
        for id in ordered_ids {
            if let Some(&idx) = by_id.get(id.as_str())
                && seen.insert(idx)
            {
                target_indices.push(idx);
            }
        }
        for idx in 0..live.len() {
            if seen.insert(idx) {
                target_indices.push(idx);
            }
        }

        if target_indices
            .iter()
            .enumerate()
            .all(|(pos, &idx)| pos == idx)
        {
            return Ok(());
        }

        let target: Vec<(String, Option<String>)> = target_indices
            .into_iter()
            .map(|idx| {
                let row = &live[idx];
                let key = row
                    .order_key
                    .as_deref()
                    .filter(|k| valid_pin_order_key(k))
                    .map(str::to_owned);
                (row.id.clone(), key)
            })
            .collect();

        // Keep the longest strictly-increasing subsequence of already-keyed
        // rows to minimize CRDT writes.
        let n = target.len();
        let mut dp = vec![0usize; n];
        let mut prev = vec![None::<usize>; n];
        let mut best_end: Option<usize> = None;
        for i in 0..n {
            let Some(ki) = target[i].1.as_deref() else {
                continue;
            };
            dp[i] = 1;
            for j in 0..i {
                if let Some(kj) = target[j].1.as_deref()
                    && kj < ki
                    && dp[j] + 1 > dp[i]
                {
                    dp[i] = dp[j] + 1;
                    prev[i] = Some(j);
                }
            }
            if best_end.is_none_or(|b| dp[i] > dp[b]) {
                best_end = Some(i);
            }
        }
        let mut kept = vec![false; n];
        let mut cur = best_end;
        while let Some(i) = cur {
            kept[i] = true;
            cur = prev[i];
        }

        let ops = match self.plan_agent_order_ops(&target, &kept) {
            Ok(ops) => ops,
            Err(_) => {
                let all_rekey = vec![false; n];
                self.plan_agent_order_ops(&target, &all_rekey)
                    .map_err(|e| DocError::Schema(e.into()))?
            }
        };
        self.enqueue_ops(ops);
        Ok(())
    }

    fn plan_agent_order_ops(
        &mut self,
        target: &[(String, Option<String>)],
        kept: &[bool],
    ) -> Result<Vec<RowOp>, &'static str> {
        let n = target.len();
        let mut ops = Vec::new();
        let mut lower: Option<String> = None;
        let mut i = 0;
        while i < n {
            if kept[i] {
                lower = target[i].1.clone();
                i += 1;
                continue;
            }
            let next_kept = ((i + 1)..n).find(|&j| kept[j]);
            let upper = next_kept.and_then(|j| target[j].1.as_deref());
            let run_end = next_kept.unwrap_or(n);
            for (id, _) in &target[i..run_end] {
                self.observe_sidebar_row(KIND_AGENTS, id);
                let hlc = self.next_hlc();
                let key = pin_order_key_between(lower.as_deref(), upper, &hlc)?;
                ops.push(RowOp {
                    kind: KIND_AGENTS.into(),
                    id: id.clone(),
                    op: OpKind::Update,
                    set: Some(fields([("orderKey", json!(key))])),
                    hlc,
                    clocks: None,
                });
                lower = Some(key);
            }
            i = run_end;
        }
        Ok(ops)
    }

    pub fn agent(&self, id: &str) -> Option<AgentRow> {
        self.overlay_row(KIND_AGENTS, id)
            .and_then(|row| agent_from_row(&row))
    }

    /// Write every field of `agent` (creation).
    pub fn upsert_agent(&mut self, agent: &AgentRow) -> Result<(), DocError> {
        let Value::Object(mut map) =
            serde_json::to_value(agent).map_err(|e| DocError::Schema(e.to_string()))?
        else {
            return Err(DocError::Schema(
                "agent did not serialize to an object".into(),
            ));
        };
        map.remove("id");
        // Absent optionals are written as null so a re-created id clears them.
        for key in ["icon", "tint", "workerDefaults", "home"] {
            map.entry(key).or_insert(Value::Null);
        }
        self.write(
            KIND_AGENTS,
            &agent.id,
            OpKind::Upsert,
            map.into_iter().collect(),
        );
        Ok(())
    }

    /// Change the fields `patch` names. Never creates or revives a row. A
    /// `state` change archives or restores the coordinator chat in the same
    /// write (the chat and the Agent never disagree between two writes). The
    /// chat goes first, as in [`Self::set_chat_archived_with_agent`]: a
    /// replica that applies the ops one by one and reconciles in between
    /// ([`Self::reconcile_agent_states`]) then only ever agrees with the
    /// write in flight.
    ///
    /// A `name` change retitles the coordinator chat in the same write: an
    /// Agent and its coordinator chat share one name
    /// ([`Self::rename_chat_with_agent`] is the other direction). The name
    /// goes first, the order [`Self::reconcile_agent_names`] agrees with. A
    /// coordinator chat this replica does not have is left to its host.
    pub fn update_agent(&mut self, id: &str, patch: &AgentPatch) -> Result<(), DocError> {
        let agent = self.agent(id);
        if let Some(state) = patch.state
            && let Some(agent) = &agent
        {
            self.set_chat_archived(&agent.chat_id, state == AgentState::Archived)?;
        }
        let Some(name) = patch.name.as_deref().map(str::trim) else {
            return self.patch_agent(id, patch);
        };
        // The row keeps the name as `AgentPatch::apply` folds it: trimmed.
        let mut patch = patch.clone();
        patch.name = Some(name.to_owned());
        self.patch_agent(id, &patch)?;
        if let Some(agent) = agent {
            self.rename_chat(&agent.chat_id, name)?;
        }
        Ok(())
    }

    /// The row write behind [`Self::update_agent`], without the chat.
    fn patch_agent(&mut self, id: &str, patch: &AgentPatch) -> Result<(), DocError> {
        if self.overlay_row(KIND_AGENTS, id).is_none() {
            return Err(DocError::Schema(format!("no agent {id}")));
        }
        let Value::Object(map) =
            serde_json::to_value(patch).map_err(|e| DocError::Schema(e.to_string()))?
        else {
            return Err(DocError::Schema(
                "patch did not serialize to an object".into(),
            ));
        };
        let set: BTreeMap<String, Value> = map.into_iter().collect();
        if set.is_empty() {
            return Ok(());
        }
        self.write(KIND_AGENTS, id, OpKind::Update, set);
        Ok(())
    }

    /// Host-written coordinator chat (`chatId`), outside [`AgentPatch`].
    /// A full upsert would clobber settings another device is editing.
    pub fn set_agent_chat(&mut self, id: &str, chat_id: &str) {
        self.write(
            KIND_AGENTS,
            id,
            OpKind::Update,
            fields([("chatId", json!(chat_id))]),
        );
    }

    /// Remember a coordinator chat Refresh replaced (`previousChatIds`).
    pub fn note_retired_coordinator(&mut self, id: &str, previous_chat_id: &str) {
        let Some(mut agent) = self.agent(id) else {
            return;
        };
        if agent.previous_chat_ids.iter().any(|c| c == previous_chat_id) {
            return;
        }
        agent.previous_chat_ids.push(previous_chat_id.to_owned());
        self.write(
            KIND_AGENTS,
            id,
            OpKind::Update,
            fields([("previousChatIds", json!(agent.previous_chat_ids))]),
        );
    }

    /// Host-written fields (`home`), outside [`AgentPatch`].
    pub fn set_agent_home(&mut self, id: &str, home: &str) {
        self.write(
            KIND_AGENTS,
            id,
            OpKind::Update,
            fields([("home", json!(home))]),
        );
    }

    /// Host-written count of open questions (`AgentRow::open_questions`).
    pub fn set_agent_open_questions(&mut self, id: &str, count: u32) {
        if self.agent(id).is_some_and(|a| a.open_questions == count) {
            return;
        }
        self.write(
            KIND_AGENTS,
            id,
            OpKind::Update,
            fields([("openQuestions", json!(count))]),
        );
    }

    pub fn delete_agent(&mut self, id: &str) {
        self.delete_row_ops(&[(KIND_AGENTS, id)]);
    }
}

fn agent_from_row(row: &RegistryRow) -> Option<AgentRow> {
    let mut map: serde_json::Map<String, Value> = row
        .fields
        .iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    map.insert("id".into(), json!(row.id));
    match serde_json::from_value(Value::Object(map)) {
        Ok(agent) => Some(agent),
        Err(err) => {
            tracing::debug!(agent = %row.id, error = %err, "unreadable agent row skipped");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::agents::{AgentLimits, AgentState, Autonomy};
    use zeron_proto::{HarnessId, SandboxLevel};

    fn agent(id: &str) -> AgentRow {
        AgentRow {
            id: id.into(),
            name: "Zeron".into(),
            icon: Some("🤖".into()),
            tint: None,
            device_id: "dev-a".into(),
            space_ids: vec!["space-1".into()],
            chat_id: format!("chat-{id}"),
            coordinator: ChatConfig {
                harness: HarnessId::Mock,
                model: Some("m".into()),
                reasoning: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::WorkspaceWrite,
                access: Default::default(),
                plan: false,
            },
            worker_defaults: None,
            autonomy: Autonomy::Pragmatic,
            limits: AgentLimits::default(),
            connectors: vec!["linear".into()],
            state: AgentState::Active,
            open_questions: 0,
            home: None,
            order_key: None,
            previous_chat_ids: Vec::new(),
            created_at: chrono::DateTime::from_timestamp(1_790_000_000, 0).unwrap(),
        }
    }

    #[test]
    fn agents_round_trip_through_rows() {
        let mut doc = RegistryDoc::new("dev-a");
        let a = agent("a1");
        doc.upsert_agent(&a).unwrap();
        assert_eq!(doc.agent("a1"), Some(a.clone()));
        assert_eq!(doc.agents(), vec![a]);
    }

    #[test]
    fn a_patch_touches_only_its_fields_and_never_creates() {
        let mut doc = RegistryDoc::new("dev-a");
        doc.upsert_agent(&agent("a1")).unwrap();
        let patch: AgentPatch =
            serde_json::from_str(r#"{"name":"Ops","icon":null,"autonomy":"cautious"}"#).unwrap();
        doc.update_agent("a1", &patch).unwrap();
        let got = doc.agent("a1").unwrap();
        assert_eq!(got.name, "Ops");
        assert_eq!(got.icon, None);
        assert_eq!(got.autonomy, Autonomy::Cautious);
        assert_eq!(got.connectors, vec!["linear".to_owned()], "untouched");
        assert!(doc.update_agent("nope", &patch).is_err());
        assert!(doc.agent("nope").is_none());
    }

    #[test]
    fn deleted_agents_leave_the_list() {
        let mut doc = RegistryDoc::new("dev-a");
        doc.upsert_agent(&agent("a1")).unwrap();
        doc.upsert_agent(&agent("a2")).unwrap();
        doc.set_agent_home("a2", "/store/agents/a2");
        doc.set_agent_chat("a2", "chat-next");
        let moved = doc.agent("a2").unwrap();
        assert_eq!(moved.home.as_deref(), Some("/store/agents/a2"));
        assert_eq!(moved.chat_id, "chat-next");
        assert_eq!(moved.name, "Zeron", "chat id is the only other write");
        doc.delete_agent("a1");
        let ids: Vec<String> = doc.agents().into_iter().map(|a| a.id).collect();
        assert_eq!(ids, vec!["a2".to_owned()]);
    }

    fn chat(id: &str) -> Chat {
        Chat {
            id: id.into(),
            device_id: "dev-a".into(),
            title: Some("Zeron".into()),
            archived: false,
            cwd: None,
            branch: None,
            checkout_id: None,
            source_context: None,
            config: None,
            next_config: None,
            last_message_preview: None,
            last_message_author: None,
            last_message_at: None,
            created_at: chrono::DateTime::from_timestamp(1_790_000_000, 0).unwrap(),
            harness_session_id: None,
            harness_session_cwd: None,
            harness_session_harness: None,
            parent_chat_id: None,
            space_id: None,
            last_seen_at: None,
            room_gen: None,
            child_kind: None,
            sleep: None,
            ..Default::default()
        }
    }

    /// Archiving or restoring a coordinator chat carries its Agent along in
    /// the same write; other chats, and chats of no Agent, leave the Agents
    /// alone.
    #[test]
    fn a_coordinator_chat_and_its_agent_archive_and_restore_together() {
        let mut doc = RegistryDoc::new("dev-a");
        doc.upsert_chat(&chat("chat-a1")).unwrap();
        doc.upsert_chat(&chat("chat-plain")).unwrap();
        doc.upsert_agent(&agent("a1")).unwrap();

        assert!(doc.set_chat_archived_with_agent("chat-a1", true).unwrap());
        assert!(doc.chat("chat-a1").unwrap().unwrap().archived);
        assert_eq!(doc.agent("a1").unwrap().state, AgentState::Archived);

        assert!(doc.set_chat_archived_with_agent("chat-a1", false).unwrap());
        assert!(!doc.chat("chat-a1").unwrap().unwrap().archived);
        assert_eq!(doc.agent("a1").unwrap().state, AgentState::Active);

        // A Paused Agent archives like an Active one.
        doc.update_agent(
            "a1",
            &AgentPatch {
                state: Some(AgentState::Paused),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(doc.set_chat_archived_with_agent("chat-a1", true).unwrap());
        assert_eq!(doc.agent("a1").unwrap().state, AgentState::Archived);

        assert!(
            doc.set_chat_archived_with_agent("chat-plain", true)
                .unwrap()
        );
        assert_eq!(doc.agent("a1").unwrap().state, AgentState::Archived);
        assert!(!doc.set_chat_archived_with_agent("nope", true).unwrap());
    }

    /// The host repairs its own Agents both ways, reads only the current
    /// coordinator (a refresh's archived previous chat is not the Agent's),
    /// leaves other devices' Agents and matching pairs alone, and never
    /// rewrites the chat's flag.
    #[test]
    fn hosted_agents_are_reconciled_with_their_coordinator_chats() {
        let mut doc = RegistryDoc::new("dev-a");
        let mut seed = |id: &str, device: &str, state: AgentState, chat_archived: Option<bool>| {
            let mut row = agent(id);
            row.device_id = device.into();
            row.state = state;
            doc.upsert_agent(&row).unwrap();
            if let Some(archived) = chat_archived {
                let mut c = chat(&row.chat_id);
                c.archived = archived;
                doc.upsert_chat(&c).unwrap();
            }
        };
        // An older phone restored the chat without the Agent (BackofficeV!Bot).
        seed("restored", "dev-a", AgentState::Archived, Some(false));
        // The chat was archived alone.
        seed("archived", "dev-a", AgentState::Active, Some(true));
        seed("paused", "dev-a", AgentState::Paused, Some(true));
        seed("fine", "dev-a", AgentState::Active, Some(false));
        seed("gone", "dev-a", AgentState::Archived, Some(true));
        // Not synced here yet: nothing to say.
        seed("unknown", "dev-a", AgentState::Archived, None);
        seed("theirs", "dev-b", AgentState::Archived, Some(false));
        // Refreshed: the previous chat is archived, the current one is live.
        seed("refreshed", "dev-a", AgentState::Active, Some(true));
        doc.upsert_chat(&chat("chat-new")).unwrap();
        doc.set_agent_chat("refreshed", "chat-new");

        let chat_rows = |doc: &RegistryDoc| doc.overlay_rows(KIND_CHATS);
        let chats_before = chat_rows(&doc);
        use AgentState::{Active, Archived, Paused};
        let mut repairs: Vec<(String, AgentState, AgentState)> = doc
            .reconcile_agent_states("dev-a")
            .unwrap()
            .into_iter()
            .map(|r| {
                assert_eq!(r.chat_id, format!("chat-{}", r.agent_id));
                (r.agent_id, r.from, r.to)
            })
            .collect();
        repairs.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            repairs,
            [
                ("archived".to_owned(), Active, Archived),
                ("paused".to_owned(), Paused, Archived),
                ("restored".to_owned(), Archived, Active),
            ]
        );
        for (id, _, to) in &repairs {
            assert_eq!(doc.agent(id).unwrap().state, *to);
        }
        assert_eq!(doc.agent("theirs").unwrap().state, AgentState::Archived);
        assert_eq!(doc.agent("unknown").unwrap().state, AgentState::Archived);
        assert_eq!(doc.agent("refreshed").unwrap().state, AgentState::Active);
        let sorted = |mut rows: Vec<RegistryRow>| {
            rows.sort_by(|a, b| a.id.cmp(&b.id));
            rows
        };
        assert_eq!(
            sorted(chat_rows(&doc)),
            sorted(chats_before),
            "no chat row is written, so no `archived` flag is re-stamped"
        );

        // Applied, nothing is left to repair and nothing is written.
        let generation = doc.generation();
        assert!(doc.reconcile_agent_states("dev-a").unwrap().is_empty());
        assert_eq!(doc.generation(), generation);
    }

    /// Changing an Agent's state moves its coordinator chat with it.
    #[test]
    fn an_agent_state_change_archives_and_restores_its_chat() {
        let mut doc = RegistryDoc::new("dev-a");
        doc.upsert_chat(&chat("chat-a1")).unwrap();
        doc.upsert_agent(&agent("a1")).unwrap();
        let set = |state| AgentPatch {
            state: Some(state),
            ..Default::default()
        };
        doc.update_agent("a1", &set(AgentState::Archived)).unwrap();
        assert!(doc.chat("chat-a1").unwrap().unwrap().archived);
        doc.update_agent("a1", &set(AgentState::Paused)).unwrap();
        assert!(!doc.chat("chat-a1").unwrap().unwrap().archived);
        assert_eq!(doc.agent("a1").unwrap().state, AgentState::Paused);
    }

    /// An Agent and its coordinator chat share one name: renaming either
    /// renames both in the same write. Other chats are just chats, and a
    /// settings change that names nothing leaves the title alone.
    #[test]
    fn an_agent_and_its_coordinator_chat_rename_together() {
        let mut doc = RegistryDoc::new("dev-a");
        doc.upsert_chat(&chat("chat-a1")).unwrap();
        doc.upsert_chat(&chat("chat-plain")).unwrap();
        doc.upsert_agent(&agent("a1")).unwrap();
        let names = |doc: &RegistryDoc| {
            (
                doc.agent("a1").unwrap().name,
                doc.chat("chat-a1").unwrap().unwrap().title.unwrap(),
            )
        };
        let both = |name: &str| (name.to_owned(), name.to_owned());

        doc.update_agent(
            "a1",
            &AgentPatch {
                name: Some("  Release Train ".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(names(&doc), both("Release Train"), "stored trimmed");

        assert!(doc.rename_chat_with_agent("chat-a1", "Ops").unwrap());
        assert_eq!(names(&doc), both("Ops"));

        assert!(doc.rename_chat_with_agent("chat-plain", "Scratch").unwrap());
        assert_eq!(
            doc.chat("chat-plain").unwrap().unwrap().title.as_deref(),
            Some("Scratch")
        );
        assert_eq!(names(&doc), both("Ops"));
        assert!(!doc.rename_chat_with_agent("nope", "x").unwrap());

        let title_stamp = |doc: &RegistryDoc| {
            doc.overlay_row(KIND_CHATS, "chat-a1").unwrap().clocks["title"].clone()
        };
        let stamp = title_stamp(&doc);
        doc.update_agent(
            "a1",
            &AgentPatch {
                autonomy: Some(Autonomy::Cautious),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(title_stamp(&doc), stamp);
    }

    /// The host retitles the coordinator chats of its own live Agents to
    /// the Agent's name, writes nothing else, and leaves other devices'
    /// Agents, archived ones and chats it does not have alone.
    #[test]
    fn hosted_coordinator_chats_are_retitled_to_their_agents_name() {
        let mut doc = RegistryDoc::new("dev-a");
        let mut seed = |id: &str, device: &str, state: AgentState, title: Option<&str>| {
            let mut row = agent(id);
            row.device_id = device.into();
            row.state = state;
            doc.upsert_agent(&row).unwrap();
            if let Some(title) = title {
                let mut c = chat(&row.chat_id);
                c.title = Some(title.into());
                doc.upsert_chat(&c).unwrap();
            }
        };
        // An older phone renamed the chat alone.
        seed("stale", "dev-a", AgentState::Active, Some("Renamed chat"));
        seed("paused", "dev-a", AgentState::Paused, Some("Renamed chat"));
        seed("fine", "dev-a", AgentState::Active, Some("Zeron"));
        seed("archived", "dev-a", AgentState::Archived, Some("Renamed chat"));
        seed("unknown", "dev-a", AgentState::Active, None);
        seed("theirs", "dev-b", AgentState::Active, Some("Renamed chat"));

        let agents_before = doc.agents();
        let mut repairs = doc.reconcile_agent_names("dev-a").unwrap();
        repairs.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
        let repair = |id: &str| AgentNameRepair {
            agent_id: id.into(),
            chat_id: format!("chat-{id}"),
            name: "Zeron".into(),
        };
        assert_eq!(repairs, [repair("paused"), repair("stale")]);
        let title = |doc: &RegistryDoc, id: &str| {
            doc.chat(&format!("chat-{id}")).unwrap().unwrap().title.unwrap()
        };
        for id in ["stale", "paused", "fine"] {
            assert_eq!(title(&doc, id), "Zeron", "{id}");
        }
        for id in ["archived", "theirs"] {
            assert_eq!(title(&doc, id), "Renamed chat", "{id}");
        }
        assert_eq!(doc.agents(), agents_before, "the name is never written");

        let generation = doc.generation();
        assert!(doc.reconcile_agent_names("dev-a").unwrap().is_empty());
        assert_eq!(doc.generation(), generation);
    }

    #[test]
    fn the_state_for_a_coordinator_follows_the_chat() {
        let mut a = agent("a1");
        assert_eq!(agent_state_for_coordinator(&a, false), None);
        assert_eq!(
            agent_state_for_coordinator(&a, true),
            Some(AgentState::Archived)
        );
        a.state = AgentState::Paused;
        assert_eq!(agent_state_for_coordinator(&a, false), None);
        assert_eq!(
            agent_state_for_coordinator(&a, true),
            Some(AgentState::Archived)
        );
        a.state = AgentState::Archived;
        assert_eq!(agent_state_for_coordinator(&a, true), None);
        assert_eq!(
            agent_state_for_coordinator(&a, false),
            Some(AgentState::Active)
        );
    }

    /// Two devices editing different settings both keep their change.
    #[test]
    fn concurrent_edits_to_different_fields_merge() {
        let mut a = RegistryDoc::new("dev-a");
        a.set_local_only(true);
        a.upsert_agent(&agent("a1")).unwrap();
        a.update_agent(
            "a1",
            &AgentPatch {
                name: Some("Ops".into()),
                ..Default::default()
            },
        )
        .unwrap();
        a.update_agent(
            "a1",
            &AgentPatch {
                state: Some(AgentState::Paused),
                ..Default::default()
            },
        )
        .unwrap();
        let got = a.agent("a1").unwrap();
        assert_eq!((got.name.as_str(), got.state), ("Ops", AgentState::Paused));
    }

    fn agent_at(id: &str, secs: i64) -> AgentRow {
        let mut row = agent(id);
        row.created_at = chrono::DateTime::from_timestamp(1_790_000_000 + secs, 0).unwrap();
        row
    }

    fn ids_of(doc: &RegistryDoc) -> Vec<String> {
        doc.agents()
            .into_iter()
            .filter(|a| a.state != AgentState::Archived)
            .map(|a| a.id)
            .collect()
    }

    fn sync_docs(docs: &mut [&mut RegistryDoc], server: &mut HashMap<(String, String), RegistryRow>, seq: &mut u64) {
        let mut changed_rows = Vec::new();
        for doc in docs.iter_mut() {
            for batch in doc.take_pushable() {
                for op in &batch.ops {
                    let key = (op.kind.clone(), op.id.clone());
                    let (next, changed) = apply_op(server.get(&key), op);
                    if let Some(mut row) = next {
                        if changed {
                            *seq += 1;
                            row.seq = *seq;
                            changed_rows.push(row.clone());
                        }
                        server.insert(key, row);
                    }
                }
                doc.ack_batch(&batch.batch, *seq);
            }
        }
        if !changed_rows.is_empty() {
            for doc in docs.iter_mut() {
                let _ = doc.apply_rows(*seq, changed_rows.clone());
            }
        }
    }

    #[test]
    fn reorder_agents_sorts_minimizes_writes_and_handles_noop_and_bad_ids() {
        let mut doc = RegistryDoc::new("dev-a");
        doc.upsert_agent(&agent_at("a", 1)).unwrap();
        doc.upsert_agent(&agent_at("b", 2)).unwrap();
        doc.upsert_agent(&agent_at("c", 3)).unwrap();
        let mut archived = agent_at("z", 0);
        archived.state = AgentState::Archived;
        doc.upsert_agent(&archived).unwrap();

        // Drain initial upserts so we can inspect reorder ops alone.
        let _ = doc.take_pushable();
        let gen_before = doc.generation();

        // Already in order -> zero ops.
        doc.reorder_agents(&["a".into(), "b".into(), "c".into()])
            .unwrap();
        assert_eq!(doc.generation(), gen_before);
        assert!(doc.take_pushable().is_empty());

        // Move c to front, with duplicates, unknown IDs, and archived IDs.
        doc.reorder_agents(&[
            "unknown".into(),
            "z".into(),
            "c".into(),
            "c".into(),
            "a".into(),
        ])
        .unwrap();
        // b was omitted from ordered_ids -> appended after c, a.
        assert_eq!(ids_of(&doc), vec!["c", "a", "b"]);
        let batches = doc.take_pushable();
        let ops: Vec<&RowOp> = batches.iter().flat_map(|b| &b.ops).collect();
        assert_eq!(ops.len(), 3, "all three were keyless initially");
        assert!(ops.iter().all(|op| op.op == OpKind::Update), "never upsert");

        // Repeating the same order emits zero ops.
        let gen_same = doc.generation();
        doc.reorder_agents(&["c".into(), "a".into(), "b".into()])
            .unwrap();
        assert_eq!(doc.generation(), gen_same);
        assert!(doc.take_pushable().is_empty());

        // Move b to the front -> LIS keeps [c, a], so only 1 op is emitted!
        doc.reorder_agents(&["b".into(), "c".into(), "a".into()])
            .unwrap();
        assert_eq!(ids_of(&doc), vec!["b", "c", "a"]);
        let batches = doc.take_pushable();
        let ops: Vec<&RowOp> = batches.iter().flat_map(|b| &b.ops).collect();
        assert_eq!(ops.len(), 1, "LIS keeps c and a; only b rekeyed");
        assert_eq!(ops[0].id, "b");
        assert_eq!(ops[0].op, OpKind::Update);
    }

    #[test]
    fn new_keyless_agent_appends_after_ordered_agents() {
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_local_only(true);
        doc.upsert_agent(&agent_at("a", 1)).unwrap();
        doc.upsert_agent(&agent_at("b", 2)).unwrap();
        doc.reorder_agents(&["b".into(), "a".into()]).unwrap();
        assert_eq!(ids_of(&doc), vec!["b", "a"]);

        // A new agent created without an orderKey (even with older created_at)
        // appends after all keyed agents.
        doc.upsert_agent(&agent_at("c", 0)).unwrap();
        assert_eq!(ids_of(&doc), vec!["b", "a", "c"]);
    }

    #[test]
    fn two_replicas_converge_and_preserve_concurrent_field_edits_and_deletes() {
        let mut a = RegistryDoc::new("dev-a");
        let mut b = RegistryDoc::new("dev-b");
        let mut server = HashMap::new();
        let mut seq = 0;

        a.upsert_agent(&agent_at("a1", 1)).unwrap();
        a.upsert_agent(&agent_at("a2", 2)).unwrap();
        a.upsert_agent(&agent_at("a3", 3)).unwrap();
        sync_docs(&mut [&mut a, &mut b], &mut server, &mut seq);
        assert_eq!(ids_of(&a), vec!["a1", "a2", "a3"]);
        assert_eq!(ids_of(&b), vec!["a1", "a2", "a3"]);

        // Concurrent: dev-a reorders [a3, a1, a2]; dev-b renames a3 and pauses a1.
        a.reorder_agents(&["a3".into(), "a1".into(), "a2".into()])
            .unwrap();
        b.update_agent(
            "a3",
            &AgentPatch {
                name: Some("Renamed".into()),
                ..Default::default()
            },
        )
        .unwrap();
        b.update_agent(
            "a1",
            &AgentPatch {
                state: Some(AgentState::Paused),
                ..Default::default()
            },
        )
        .unwrap();
        sync_docs(&mut [&mut a, &mut b], &mut server, &mut seq);

        assert_eq!(ids_of(&a), vec!["a3", "a1", "a2"]);
        assert_eq!(ids_of(&b), vec!["a3", "a1", "a2"]);
        assert_eq!(a.agent("a3").unwrap().name, "Renamed");
        assert_eq!(b.agent("a3").unwrap().name, "Renamed");
        assert_eq!(a.agent("a1").unwrap().state, AgentState::Paused);
        assert_eq!(b.agent("a1").unwrap().state, AgentState::Paused);

        // Concurrent: dev-b deletes a2 while dev-a reorders [a2, a3, a1].
        // Because reorder uses OpKind::Update, a2 must NOT be revived.
        b.delete_agent("a2");
        a.reorder_agents(&["a2".into(), "a3".into(), "a1".into()])
            .unwrap();
        // Apply delete first on server, then reorder update.
        sync_docs(&mut [&mut b, &mut a], &mut server, &mut seq);
        assert_eq!(a.agent("a2"), None, "Update must never revive a deleted agent");
        assert_eq!(b.agent("a2"), None);
        assert_eq!(ids_of(&a), ids_of(&b));
    }
}
