//! Forge: Zeron Agents (docs/agents.md) for the scripts. An Agent is a
//! long-lived coordinator chat with workers; the engine keeps the registry
//! and each Agent's host keeps its inbox (the `ask_human` prompts). This is
//! what the sidebar's Agents section, the `ask_human` card and the Refresh
//! button read (ui/account/forge_agents.luau).
//!
//! The registry (`WatchAgents`), followed for the app's life, is the shared
//! state `forge.agents`:
//!
//!   { ready, here?, agents = { { id, name, chat, device, remote, state,
//!     open_questions, created, glyph = { kind, value }, tint?, autonomy,
//!     width, attempts, home?, icon?, tint_key?, projects } } }
//!
//! Archived Agents are left out; the rest are oldest first (then by id), so
//! a row keeps its place. `remote`: its host is another device. `glyph` is
//! what its tile shows (`zeron_proto::agents::look::glyph`): "icon" (a name
//! in ui/assets/agent-icons), "text" (an emoji) or "initial"; `tint` the
//! tile's colour (`#rrggbb`), none for the neutral tile. The rest are its
//! settings, as the Agent pane shows them (`manage::settings_into`). `here`
//! is this device, once the engine said.
//!
//! `forge.agents.look` is what the icon and colour picker offers and the
//! limits' steppers stop at (`manage::look_value`); it never changes.
//!
//! An Agent's prompts are read from its host only while one of its cards
//! or its pane shows (`AgentDetail`, then `WatchAgentDetail`), as the shared
//! state `forge.agents.inbox`:
//!
//!   { [agent] = { read, reachable, items = { { id, question, created,
//!     state = "open" | "answered" | "closed", answer?, why? } } } }
//!
//! `read` is false until the host answered once; `reachable` false when it
//! could not be asked (its device is away). `why` says what closed a prompt
//! nobody answered: "message" (the user wrote in the chat instead) or
//! "question" (a newer prompt replaced it).
//!
//! The same reading's ledger and memory files are `forge.agents.detail`,
//! for the Agent pane's Board and Memory:
//!
//!   { [agent] = { read, reachable, board = { { column, tasks } },
//!     memory = { path } } }
//!
//! (`manage::board_value` says a column and a task's card.)
//!
//!   forge.agents.follow agent     a card of this Agent shows (counted)
//!   forge.agents.unfollow agent   it no longer does
//!   forge.agents.answer { agent, item, answer }   `AgentAnswer`
//!   forge.agents.refresh agent    `RefreshAgent`: { chat } (the new one)
//!   forge.agents.rename { agent, name }   the Agent and its chat, as one
//!   forge.agents.create form      `CreateAgent` on the form's host: { chat }
//!                                 (`manage::create_params` says the form)
//!   forge.agents.update { agent, … }   `UpdateAgent`: the look, autonomy,
//!                                 limits or state (`manage::patch_of`)
//!   forge.agents.cancel_task { agent, task }   `AgentLedger`: cancelled
//!   forge.agents.memory { agent, path }   `ReadAgentMemory`: { path, text }
//!   forge.agents.harnesses device?   what a coordinator there may run on
//!   forge.agents.models { device?, harness }   that harness's models
//!
//! What acts for the person is refused while a template is a preview
//! (plugins/preview.rs).
//!
//! Host-owned calls carry `targetDeviceId` when the host is another device.
//! Nothing here polls: a host that could not be reached is asked again when
//! the engine reconnects or the registry next says something about it.
//!
//! `block` is src/chat.rs's: the Zeron tool calls a transcript draws as a
//! block of their own rather than a tool row.

use serde_json::{Value as Json, json};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};
use zeron_proto::{
    agent_ledger::Task,
    agents::{AgentRow, AgentState, InboxItem, PromptState, Superseded, look},
};
use zgx_script::{ScriptHost, Shared, Value};

use crate::{
    auth::text,
    engine::{self, rpc::{Rpc, Watch}},
    plugins::preview,
};

mod manage;

#[derive(Default)]
struct Agents {
    /// Each window's copy of `forge.agents`, of `forge.agents.inbox` and of
    /// `forge.agents.detail`.
    shared: RefCell<Vec<Shared>>,
    inbox_shared: RefCell<Vec<Shared>>,
    detail_shared: RefCell<Vec<Shared>>,
    /// The registry's rows as last heard (archived ones too). Kept while
    /// the engine reconnects: coordinator chats would otherwise flash into
    /// the session list.
    rows: RefCell<Vec<AgentRow>>,
    ready: Cell<bool>,
    /// This device, once the engine said.
    here: RefCell<Option<String>>,
    watch: RefCell<Option<Watch>>,
    follows: RefCell<BTreeMap<String, Follow>>,
    /// Told apart: a follow's answer that arrives after it was replaced.
    epoch: Cell<u64>,
    listening: Cell<bool>,
}

/// An Agent whose host is followed: its inbox, ledger and memory files.
#[derive(Default)]
struct Follow {
    /// How many cards and panes asked for it.
    count: usize,
    epoch: u64,
    watch: Option<Watch>,
    /// `None` until its host answered.
    inbox: Option<Vec<InboxItem>>,
    /// The ledger's tasks; `None` until its host answered.
    tasks: Option<Vec<Task>>,
    memory: Vec<String>,
    unreachable: bool,
}

thread_local! {
    static AGENTS: Rc<Agents> = Rc::new(Agents::default());
}

/// Whether `chat` is an Agent's coordinator chat (one not archived), as the
/// registry last said (src/pr_watch_load.rs: such a chat is watched for a
/// pull request only while it's open).
pub(crate) fn coordinates(chat: &str) -> bool {
    AGENTS.with(|agents| zeron_proto::agents::agent_for_chat(&agents.rows.borrow(), chat).is_some())
}

pub fn install(host: &ScriptHost) {
    let a = AGENTS.with(Rc::clone);
    a.shared.borrow_mut().push(host.shared("forge.agents", a.agents_now()));
    a.inbox_shared.borrow_mut().push(host.shared("forge.agents.inbox", a.inbox_now()));
    a.detail_shared.borrow_mut().push(host.shared("forge.agents.detail", a.detail_now()));
    host.shared("forge.agents.look", json_value(manage::look_value()));
    if !a.listening.replace(true) {
        let weak = Rc::downgrade(&a);
        engine::get().on_connect(move |rpc| {
            let Some(a) = weak.upgrade() else { return };
            a.connected(rpc);
        });
    }
    let me = a.clone();
    host.action("forge.agents.follow", move |arg| me.follow(&text(&arg)));
    let me = a.clone();
    host.action("forge.agents.unfollow", move |arg| me.unfollow(&text(&arg)));
    let me = a.clone();
    host.async_action("forge.agents.answer", move |args| {
        let me = me.clone();
        let field = |key: &str| args.field(key).map(text).unwrap_or_default();
        let (agent, item, answer) = (field("agent"), field("item"), field("answer"));
        async move {
            preview::refuse("forge.agents.answer")?;
            let answer = answer.trim().to_owned();
            if agent.is_empty() || item.is_empty() || answer.is_empty() {
                return Err("empty".to_owned());
            }
            let params = me.addressed(&agent, json!({ "agentId": agent, "itemId": item, "answer": answer }));
            let answered = engine::get().call_soon("AgentAnswer", params).await?;
            // Shown at once; the host's next frame says the same.
            me.answered(&agent, answered);
            Ok(Value::Nil)
        }
    });
    let me = a.clone();
    host.async_action("forge.agents.refresh", move |arg| {
        let me = me.clone();
        let agent = text(&arg);
        async move {
            preview::refuse("forge.agents.refresh")?;
            let params = me.addressed(&agent, json!({ "agentId": agent }));
            let done = engine::get().call_soon("RefreshAgent", params).await?;
            let chat = done["chatId"].as_str().unwrap_or_default();
            Ok(Value::record([("chat", Value::from(chat))]))
        }
    });
    let me = a.clone();
    host.async_action("forge.agents.rename", move |args| {
        let me = me.clone();
        let field = |key: &str| args.field(key).map(text).unwrap_or_default();
        let (agent, name) = (field("agent"), field("name"));
        async move {
            preview::refuse("forge.agents.rename")?;
            let name = name.trim().to_owned();
            name_refused(&name).map_or(Ok(()), |why| Err(why.to_owned()))?;
            let Some(chat) = me.row(&agent).map(|row| row.chat_id) else {
                return Err("gone".to_owned());
            };
            // (The chat's rename renames its Agent with it, in one registry
            // write, from any device: docs/agents.md "Renaming".)
            let params = json!({ "op": "renameChat", "chatId": chat, "title": name });
            engine::get().call_soon("Mutate", params).await?;
            Ok(Value::Nil)
        }
    });
    let me = a.clone();
    host.async_action("forge.agents.create", move |form| {
        let me = me.clone();
        let form = json_of(&form);
        async move {
            preview::refuse("forge.agents.create")?;
            let params = manage::create_params(&form, me.here.borrow().as_deref())?;
            let made = engine::get().call_soon("CreateAgent", params).await?;
            // (Listed at once: the registry's next frame says the same.)
            me.wrote(&made);
            Ok(Value::record([("chat", Value::from(made["chatId"].as_str().unwrap_or_default()))]))
        }
    });
    let me = a.clone();
    host.async_action("forge.agents.update", move |change| {
        let me = me.clone();
        let change = json_of(&change);
        async move {
            preview::refuse("forge.agents.update")?;
            let agent = change["agent"].as_str().unwrap_or_default().to_owned();
            let Some(row) = me.row(&agent) else {
                return Err("gone".to_owned());
            };
            let patch = manage::patch_of(&change, &row)?;
            // (A registry write, from any device: never forwarded.)
            let params = json!({ "agentId": agent, "patch": patch });
            let now = engine::get().call_soon("UpdateAgent", params).await?;
            me.wrote(&now);
            Ok(Value::Nil)
        }
    });
    let me = a.clone();
    host.async_action("forge.agents.reorder", move |args| {
        let allowed = preview::refuse("forge.agents.reorder");
        let me = me.clone();
        let raw = json_of(&args);
        async move {
            allowed?;
            let ids: Vec<String> = raw["agentIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            let done = engine::get()
                .call_soon("ReorderAgents", json!({ "agentIds": ids }))
                .await?;
            me.replace_rows(&done);
            Ok(Value::Nil)
        }
    });
    let me = a.clone();
    host.async_action("forge.agents.cancel_task", move |args| {
        let me = me.clone();
        let field = |key: &str| args.field(key).map(text).unwrap_or_default();
        let (agent, task) = (field("agent"), field("task"));
        async move {
            preview::refuse("forge.agents.cancel_task")?;
            if agent.is_empty() || task.is_empty() {
                return Err("empty".to_owned());
            }
            let op = json!({ "op": "update", "id": task, "status": "cancelled" });
            let params = me.addressed(&agent, json!({ "agentId": agent, "op": op }));
            // (The host's next detail frame moves the card.)
            engine::get().call_soon("AgentLedger", params).await?;
            Ok(Value::Nil)
        }
    });
    let me = a.clone();
    host.async_action("forge.agents.memory", move |args| {
        let me = me.clone();
        let field = |key: &str| args.field(key).map(text).unwrap_or_default();
        let (agent, path) = (field("agent"), field("path"));
        async move {
            let params = me.addressed(&agent, json!({ "agentId": agent, "path": path }));
            let read = engine::get().call_soon("ReadAgentMemory", params).await?;
            Ok(Value::record([
                ("path", Value::from(read["path"].as_str().unwrap_or(&path))),
                ("text", Value::from(read["text"].as_str().unwrap_or_default())),
            ]))
        }
    });
    let me = a.clone();
    host.async_action("forge.agents.harnesses", move |device| {
        let me = me.clone();
        let device = text(&device);
        async move {
            let params = me.on_device(&device, json!({ "includeRegistry": true }));
            let list = engine::get().call_soon("ListHarnesses", params).await?;
            let mock = std::env::var("ZERON_ZGX_MOCK").is_ok_and(|v| v == "1");
            Ok(json_value(manage::harnesses_value(&list, mock)))
        }
    });
    let me = a.clone();
    host.async_action("forge.agents.models", move |args| {
        let me = me.clone();
        let field = |key: &str| args.field(key).map(text).unwrap_or_default();
        let (device, harness) = (field("device"), field("harness"));
        async move {
            let params = me.on_device(&device, json!({ "harness": harness }));
            let list = engine::get().call_soon("ListModels", params).await?;
            Ok(json_value(manage::models_value(&list)))
        }
    });
}

impl Agents {
    fn connected(self: &Rc<Self>, rpc: &Rpc) {
        let weak = Rc::downgrade(self);
        let watch = rpc.watch("WatchAgents", json!({}), move |item| {
            if let Some(a) = weak.upgrade() {
                a.heard(&item);
            }
        });
        *self.watch.borrow_mut() = Some(watch);
        // (Each follow's watch went with the connection that made it.)
        let followed: Vec<String> = self.follows.borrow().keys().cloned().collect();
        for follow in self.follows.borrow_mut().values_mut() {
            follow.watch = None;
        }
        let (me, rpc) = (self.clone(), rpc.clone());
        engine::get().spawn(async move {
            // (Which device is here says where a host's calls go: asked
            // before any follow starts.)
            if let Some(here) = engine::local_device(&rpc).await {
                *me.here.borrow_mut() = Some(here);
                me.publish();
            }
            for agent in followed {
                me.start(&agent);
            }
        });
    }

    /// The registry, as the engine has it now.
    fn heard(self: &Rc<Self>, item: &Json) {
        let rows: Vec<AgentRow> = item["agents"]
            .as_array()
            .into_iter()
            .flatten()
            // (A row this build can't read, a newer engine's: left out, the
            // others still listed.)
            .filter_map(|row| serde_json::from_value(row.clone()).ok())
            .collect();
        *self.rows.borrow_mut() = rows;
        self.ready.set(true);
        self.publish();
        // A host that couldn't be reached is asked again as its Agent's row
        // changes (its device coming back publishes it).
        let again: Vec<String> = self
            .follows
            .borrow()
            .iter()
            .filter(|(_, follow)| follow.unreachable && follow.watch.is_none())
            .map(|(agent, _)| agent.clone())
            .collect();
        for agent in again {
            self.start(&agent);
        }
    }

    fn row(&self, agent: &str) -> Option<AgentRow> {
        self.rows.borrow().iter().find(|row| row.id == agent).cloned()
    }

    /// `params` for a call `device` answers: named only when it's another
    /// than this one ("" is this one).
    fn on_device(&self, device: &str, params: Json) -> Json {
        let target = Some(device).filter(|d| !d.is_empty()).and_then(|d| host_target(d, self.here.borrow().as_deref()));
        with_target(params, target.as_deref())
    }

    /// A row the registry just wrote (`CreateAgent`'s, `UpdateAgent`'s), put
    /// in what's listed: shown at once, as the next frame will say.
    fn wrote(&self, row: &Json) {
        let Ok(row) = serde_json::from_value::<AgentRow>(row.clone()) else {
            return;
        };
        {
            let mut rows = self.rows.borrow_mut();
            match rows.iter_mut().find(|r| r.id == row.id) {
                Some(slot) => *slot = row,
                None => rows.push(row),
            }
        }
        self.publish();
    }

    /// Replace rows from a `ReorderAgents` reply (`{ agents: [...] }`), shown
    /// at once before the watch frame lands.
    fn replace_rows(&self, item: &Json) {
        let Some(arr) = item["agents"].as_array() else {
            return;
        };
        let rows: Vec<AgentRow> = arr
            .iter()
            .filter_map(|row| serde_json::from_value(row.clone()).ok())
            .collect();
        *self.rows.borrow_mut() = rows;
        self.publish();
    }

    /// `params` for a call the Agent's host answers.
    fn addressed(&self, agent: &str, params: Json) -> Json {
        let host = self.row(agent).map(|row| row.device_id);
        with_target(params, host.as_deref().and_then(|host| host_target(host, self.here.borrow().as_deref())).as_deref())
    }

    fn follow(self: &Rc<Self>, agent: &str) {
        if agent.is_empty() {
            return;
        }
        let first = {
            let mut follows = self.follows.borrow_mut();
            let follow = follows.entry(agent.to_owned()).or_default();
            follow.count += 1;
            follow.count == 1
        };
        if first {
            self.publish_followed();
            self.start(agent);
        }
    }

    fn unfollow(&self, agent: &str) {
        let gone = {
            let mut follows = self.follows.borrow_mut();
            let Some(follow) = follows.get_mut(agent) else { return };
            follow.count = follow.count.saturating_sub(1);
            if follow.count == 0 {
                follows.remove(agent);
                true
            } else {
                false
            }
        };
        if gone {
            self.publish_followed();
        }
    }

    /// Read `agent`'s inbox from its host, then follow it.
    fn start(self: &Rc<Self>, agent: &str) {
        // (Before this device is known, a local Agent would be asked for
        // through the relay: `connected` starts it once it is.)
        let Some(rpc) = engine::get().current().filter(|_| self.here.borrow().is_some()) else {
            return;
        };
        let epoch = self.epoch.get() + 1;
        self.epoch.set(epoch);
        {
            let mut follows = self.follows.borrow_mut();
            let Some(follow) = follows.get_mut(agent) else { return };
            follow.epoch = epoch;
            follow.watch = None;
        }
        let params = self.addressed(agent, json!({ "agentId": agent }));
        let (me, agent) = (self.clone(), agent.to_owned());
        engine::get().spawn(async move {
            let first = rpc.call("AgentDetail", params.clone()).await;
            let current = |me: &Agents| me.follows.borrow().get(&agent).is_some_and(|f| f.epoch == epoch);
            if !current(&me) {
                return;
            }
            let Ok(detail) = first else {
                me.set_detail(&agent, epoch, None);
                return;
            };
            me.set_detail(&agent, epoch, Some(&detail));
            let (heard, ended) = (Rc::downgrade(&me), Rc::downgrade(&me));
            let (watched, lost) = (agent.clone(), agent.clone());
            let watch = rpc.watch_ending(
                "WatchAgentDetail",
                params,
                move |detail| {
                    if let Some(me) = heard.upgrade() {
                        me.set_detail(&watched, epoch, Some(&detail));
                    }
                },
                // (Its host went away: what was read stays, said as out of
                // reach; `heard` and `connected` ask again.)
                move |_| {
                    if let Some(me) = ended.upgrade() {
                        me.set_detail(&lost, epoch, None);
                    }
                },
            );
            if let Some(follow) = me.follows.borrow_mut().get_mut(&agent).filter(|f| f.epoch == epoch) {
                follow.watch = Some(watch);
            }
        });
    }

    /// What `agent`'s host says now (`AgentDetail`); `None`: out of reach.
    fn set_detail(&self, agent: &str, epoch: u64, detail: Option<&Json>) {
        {
            let mut follows = self.follows.borrow_mut();
            let Some(follow) = follows.get_mut(agent).filter(|f| f.epoch == epoch) else {
                return;
            };
            match detail {
                Some(detail) => {
                    follow.inbox = Some(inbox_of(detail));
                    follow.tasks = Some(manage::tasks_of(detail));
                    follow.memory = manage::memory_of(detail);
                    follow.unreachable = false;
                }
                None => {
                    follow.unreachable = true;
                    follow.watch = None;
                }
            }
        }
        self.publish_followed();
    }

    /// An answer the host took (`AgentAnswer`'s item), put in what's shown.
    fn answered(&self, agent: &str, item: Json) {
        let Ok(item) = serde_json::from_value::<InboxItem>(item) else {
            return;
        };
        {
            let mut follows = self.follows.borrow_mut();
            let Some(inbox) = follows.get_mut(agent).and_then(|f| f.inbox.as_mut()) else {
                return;
            };
            let Some(slot) = inbox.iter_mut().find(|i| i.id == item.id) else {
                return;
            };
            *slot = item;
        }
        self.publish_inbox();
    }

    fn agents_now(&self) -> Value {
        json_value(agents_value(&self.rows.borrow(), self.here.borrow().as_deref(), self.ready.get()))
    }

    fn detail_now(&self) -> Value {
        let all: serde_json::Map<String, Json> = self
            .follows
            .borrow()
            .iter()
            .map(|(agent, follow)| (agent.clone(), manage::detail_value(follow.tasks.as_deref(), &follow.memory, follow.unreachable)))
            .collect();
        json_value(Json::Object(all))
    }

    fn inbox_now(&self) -> Value {
        let all: serde_json::Map<String, Json> = self
            .follows
            .borrow()
            .iter()
            .map(|(agent, follow)| (agent.clone(), inbox_value(follow.inbox.as_deref(), follow.unreachable)))
            .collect();
        json_value(Json::Object(all))
    }

    fn publish(&self) {
        let now = self.agents_now();
        for shared in self.shared.borrow().iter() {
            shared.set(now.clone());
        }
    }

    fn publish_inbox(&self) {
        let now = self.inbox_now();
        for shared in self.inbox_shared.borrow().iter() {
            shared.set(now.clone());
        }
    }

    /// What the followed hosts say: their prompts, and their Boards.
    fn publish_followed(&self) {
        self.publish_inbox();
        let now = self.detail_now();
        for shared in self.detail_shared.borrow().iter() {
            shared.set(now.clone());
        }
    }
}

fn json_value(json: Json) -> Value {
    Value::from_json(&json.to_string()).unwrap_or(Value::Nil)
}

/// What a script passed, as JSON (nothing readable: null).
fn json_of(value: &Value) -> Json {
    serde_json::from_str(&value.to_json()).unwrap_or(Json::Null)
}

/// `targetDeviceId` for a host-owned call: only when the host is another
/// device (the local engine answers its own Agents directly).
fn host_target(host: &str, here: Option<&str>) -> Option<String> {
    (here != Some(host)).then(|| host.to_owned())
}

fn with_target(mut params: Json, target: Option<&str>) -> Json {
    if let (Some(target), Some(object)) = (target, params.as_object_mut()) {
        object.insert("targetDeviceId".into(), target.into());
    }
    params
}

/// Why `name` (trimmed) can't be an Agent's: "empty", "long" (past
/// `MAX_AGENT_NAME_CHARS`) or "invalid"; `None` for one that can. The
/// engine holds a rename to the same rule (`validate_name`).
fn name_refused(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        return Some("empty");
    }
    if name.trim().chars().count() > zeron_proto::agents::MAX_AGENT_NAME_CHARS {
        return Some("long");
    }
    zeron_proto::agents::validate_name(name).err().map(|_| "invalid")
}

/// The registry's rows as the scripts read them (`forge.agents`).
fn agents_value(rows: &[AgentRow], here: Option<&str>, ready: bool) -> Json {
    let mut shown: Vec<&AgentRow> = rows.iter().filter(|row| row.state != AgentState::Archived).collect();
    shown.sort_by(|a, b| zeron_proto::agents::cmp_agent_order(a, b));
    let agents: Vec<Json> = shown
        .into_iter()
        .map(|row| {
            let (kind, value) = match look::glyph(row.icon.as_deref(), &row.name) {
                look::Glyph::Icon(name) => ("icon", name.to_owned()),
                look::Glyph::Text(text) => ("text", text),
                look::Glyph::Initial(initial) => ("initial", initial),
            };
            let mut said = json!({
                "id": row.id,
                "name": row.name,
                "chat": row.chat_id,
                "device": row.device_id,
                "remote": here.is_some_and(|here| here != row.device_id),
                "state": match row.state {
                    AgentState::Paused => "paused",
                    AgentState::Archived => "archived",
                    _ => "active",
                },
                "open_questions": row.open_questions,
                "created": row.created_at.timestamp(),
                "glyph": { "kind": kind, "value": value },
                "tint": look::tint(row.tint.as_deref()).map(|tint| format!("#{:06x}", tint.rgb)),
            });
            manage::settings_into(row, &mut said);
            said
        })
        .collect();
    json!({ "ready": ready, "here": here, "agents": agents })
}

/// The inbox in an `AgentDetail`; items this build can't read are left out.
fn inbox_of(detail: &Json) -> Vec<InboxItem> {
    detail["inbox"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| serde_json::from_value(item.clone()).ok())
        .collect()
}

/// An Agent's inbox as the scripts read it (an entry of
/// `forge.agents.inbox`): each prompt's state as its host has it.
fn inbox_value(inbox: Option<&[InboxItem]>, unreachable: bool) -> Json {
    let items: Vec<Json> = inbox
        .unwrap_or_default()
        .iter()
        .map(|item| {
            let (state, answer) = match item.state() {
                PromptState::Open => ("open", None),
                PromptState::Answered(answer) => ("answered", Some(answer)),
                PromptState::Superseded => ("closed", None),
            };
            let why = match item.superseded {
                Some(Superseded::Message) => Some("message"),
                Some(Superseded::Question) => Some("question"),
                _ => None,
            };
            json!({
                "id": item.id,
                "question": item.question,
                "created": item.created_at.timestamp_millis(),
                "state": state,
                "answer": answer,
                "why": why.filter(|_| state == "closed"),
            })
        })
        .collect();
    json!({ "read": inbox.is_some(), "reachable": !unreachable, "items": items })
}

/// The Zeron tools a transcript draws in a block of their own.
const BLOCK_TOOLS: &[&str] = &["ask_human", "start_worker", "create_chat", "create_chats", "use_tool"];

/// A tool part's call, if it may be one of `BLOCK_TOOLS` (cheaply: by its
/// name, before it's read whole).
fn block_call(part: &Json) -> Option<zeron_proto::ToolCall> {
    if part["kind"].as_str() != Some("tool") {
        return None;
    }
    let call = &part["call"];
    let name = call["tool"].as_str().or(call["name"].as_str())?;
    if !BLOCK_TOOLS.contains(&name) {
        return None;
    }
    serde_json::from_value(call.clone()).ok()
}

/// A decision an Agent's coordinator put to the user (`ask_human`), as
/// ds/transcript's `forge_ask` block: the question, its options, the
/// prompt's id on the host once the call returned it, and whether the call
/// is still running. `None` for any other part, and for a refused ask (not
/// a choice, or the host said no): that stays an ordinary failed tool.
pub(crate) fn ask_block(part: &Json) -> Option<Value> {
    if part["isError"].as_bool() == Some(true) {
        return None;
    }
    let call = block_call(part)?;
    let asked = zeron_proto::agent_messages::asked_human(&call, part["output"].as_str())?;
    Some(json_value(json!({
        "id": part["id"].as_str().unwrap_or_default(),
        "kind": "forge_ask",
        "question": asked.question,
        "options": asked.options,
        "item": asked.item_id,
        "pending": part["resolved"].as_bool() != Some(true),
    })))
}

/// The chats a Zeron call started (`start_worker`, `create_chat`,
/// `create_chats`), as ds/transcript's `forge_started` block: a line each,
/// naming the chat (its id once the call returned it, else what the call
/// called it). `None` for any other part.
fn started_block(part: &Json) -> Option<Value> {
    let call = block_call(part)?;
    let started = zeron_proto::agent_messages::started_chats(&call, part["output"].as_str())?;
    let chats: Vec<Json> = started
        .into_iter()
        // (No id yet, or none at all for one that didn't start: "".)
        .map(|chat| json!({ "chat": chat.chat_id.unwrap_or_default(), "label": chat.label, "worker": chat.worker }))
        .collect();
    Some(json_value(json!({
        "id": part["id"].as_str().unwrap_or_default(),
        "kind": "forge_started",
        "chats": chats,
        "pending": part["resolved"].as_bool() != Some(true),
        "failed": part["isError"].as_bool() == Some(true),
    })))
}

/// A part drawn as a block of its own, out of the tool groups: an ask's
/// card, or the chats a call started. `None` for any other part.
pub(crate) fn block(part: &Json) -> Option<Value> {
    ask_block(part).or_else(|| started_block(part))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A registry row as the engine sends it, `fields` over its defaults.
    fn row(id: &str, created: &str, fields: Json) -> Json {
        let coordinator = zeron_proto::ChatConfig {
            harness: zeron_proto::HarnessId::Mock,
            model: None,
            reasoning: None,
            model_options: Default::default(),
            sandbox: zeron_proto::SandboxLevel::WorkspaceWrite,
            access: Default::default(),
            plan: false,
        };
        let mut row = json!({
            "id": id,
            "name": id,
            "deviceId": "mac",
            "chatId": format!("chat-{id}"),
            "coordinator": coordinator,
            "createdAt": created,
        });
        for (key, value) in fields.as_object().unwrap() {
            row[key] = value.clone();
        }
        row
    }

    fn rows(list: Vec<Json>) -> Vec<AgentRow> {
        list.into_iter().map(|row| serde_json::from_value(row).expect("an AgentRow")).collect()
    }

    #[test]
    fn the_registry_lists_agents_oldest_first_without_archived_ones() {
        let initial = rows(vec![
            row("b", "2026-11-02T00:00:00Z", json!({})),
            row("z", "2026-11-01T00:00:00Z", json!({ "state": "archived" })),
            row("a", "2026-11-02T00:00:00Z", json!({ "state": "paused", "openQuestions": 1 })),
            row("c", "2026-11-01T00:00:00Z", json!({ "deviceId": "box" })),
        ]);
        let v = agents_value(&initial, Some("mac"), true);
        let ids: Vec<&str> = v["agents"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap()).collect();
        // (Oldest first, then by id: a row keeps its place as others change.)
        assert_eq!(ids, ["c", "a", "b"]);
        assert_eq!(v["ready"], true);
        assert_eq!(v["agents"][0]["remote"], true);
        assert_eq!(v["agents"][1]["remote"], false);
        assert_eq!(v["agents"][1]["state"], "paused");
        assert_eq!(v["agents"][1]["open_questions"], 1);
        assert_eq!(v["agents"][1]["chat"], "chat-a");
        assert_eq!(v["agents"][2]["state"], "active");

        // Valid orderKeys sort first lexicographically, before keyless rows.
        let ordered = rows(vec![
            row("a", "2026-11-01T00:00:00Z", json!({})),
            row("b", "2026-11-02T00:00:00Z", json!({ "orderKey": "9" })),
            row("c", "2026-11-03T00:00:00Z", json!({ "orderKey": "4" })),
        ]);
        let v = agents_value(&ordered, Some("mac"), true);
        let ids: Vec<&str> = v["agents"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["c", "b", "a"]);
    }

    #[test]
    fn a_tile_is_an_icon_an_emoji_or_the_initial_on_its_tint() {
        let rows = rows(vec![
            row("a", "2026-11-01T00:00:00Z", json!({ "name": "ops", "icon": "rocket", "tint": "teal" })),
            row("b", "2026-11-02T00:00:00Z", json!({ "name": "ops", "icon": "🤖", "tint": "chartreuse" })),
            row("c", "2026-11-03T00:00:00Z", json!({ "name": "ops", "icon": "new-icon-2" })),
        ]);
        let v = agents_value(&rows, None, true);
        assert_eq!(v["agents"][0]["glyph"], json!({ "kind": "icon", "value": "rocket" }));
        assert_eq!(v["agents"][0]["tint"], "#12a594");
        assert_eq!(v["agents"][1]["glyph"], json!({ "kind": "text", "value": "🤖" }));
        // (A tint this build doesn't have: the neutral tile.)
        assert_eq!(v["agents"][1]["tint"], Json::Null);
        // (An icon name this build doesn't have: the initial.)
        assert_eq!(v["agents"][2]["glyph"], json!({ "kind": "initial", "value": "O" }));
        // (Before this device is known, no Agent is said to be elsewhere.)
        assert_eq!(v["agents"][0]["remote"], false);
    }

    #[test]
    fn every_bundled_icon_is_one_the_registry_may_name() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/assets/agent-icons");
        for name in look::ICONS {
            let file = dir.join(format!("{name}.svg"));
            let svg = std::fs::read_to_string(&file).unwrap_or_else(|_| panic!("{} is missing", file.display()));
            // (Drawn in the tile's ink: `tint = "currentColor"`.)
            assert!(svg.contains("currentColor"), "{name}.svg isn't drawn in currentColor");
        }
        let bundled = std::fs::read_dir(&dir).unwrap().filter(|f| f.as_ref().unwrap().path().extension().is_some_and(|e| e == "svg")).count();
        assert_eq!(bundled, look::ICONS.len());
    }

    #[test]
    fn a_host_owned_call_names_its_device_only_when_it_is_another() {
        let params = json!({ "agentId": "a" });
        assert_eq!(with_target(params.clone(), host_target("mac", Some("mac")).as_deref()), params);
        assert_eq!(
            with_target(params.clone(), host_target("box", Some("mac")).as_deref()),
            json!({ "agentId": "a", "targetDeviceId": "box" })
        );
    }

    #[test]
    fn an_inbox_says_each_prompt_as_its_host_has_it() {
        let detail = json!({ "inbox": [
            { "id": "p1", "question": "Ship?", "options": ["Yes", "No"], "createdAt": "2026-11-01T00:00:00Z",
              "answeredAt": "2026-11-01T00:01:00Z", "answer": "Yes" },
            { "id": "p2", "question": "Again?", "options": ["Yes", "No"], "createdAt": "2026-11-01T00:02:00Z",
              "answeredAt": "2026-11-01T00:03:00Z", "superseded": "message" },
            { "id": "p3", "question": "Now?", "options": ["Yes", "No"], "createdAt": "2026-11-01T00:04:00Z",
              "answeredAt": "2026-11-01T00:05:00Z", "superseded": "refreshed" },
            { "id": "p4", "question": "Last?", "options": ["Yes", "No"], "createdAt": "2026-11-01T00:06:00Z" },
        ] });
        let v = inbox_value(Some(&inbox_of(&detail)), false);
        assert_eq!(v["read"], true);
        assert_eq!(v["reachable"], true);
        let items = v["items"].as_array().unwrap();
        assert_eq!(items[0]["state"], "answered");
        assert_eq!(items[0]["answer"], "Yes");
        assert_eq!(items[1]["state"], "closed");
        assert_eq!(items[1]["why"], "message");
        assert_eq!(items[2]["state"], "closed");
        assert_eq!(items[2]["why"], Json::Null);
        assert_eq!(items[3]["state"], "open");
        // Not read yet, and a host out of reach.
        let unread = inbox_value(None, true);
        assert_eq!(unread["read"], false);
        assert_eq!(unread["reachable"], false);
        assert_eq!(unread["items"], json!([]));
    }

    #[test]
    fn a_name_is_held_to_the_agents_rule() {
        assert_eq!(name_refused("Ops"), None);
        assert_eq!(name_refused("   "), Some("empty"));
        assert_eq!(name_refused(&"x".repeat(60)), None);
        assert_eq!(name_refused(&"x".repeat(61)), Some("long"));
        assert_eq!(name_refused("a\u{7}b"), Some("invalid"));
    }

    fn tool(id: &str, name: &str, input: Json, output: Option<&str>, resolved: bool, error: bool) -> Json {
        json!({ "kind": "tool", "id": id, "resolved": resolved, "isError": error, "output": output,
            "call": { "kind": "mcp", "server": "zeron", "tool": name, "input": input } })
    }

    fn field(block: &Value, key: &str) -> String {
        block.field(key).map(text).unwrap_or_default()
    }

    #[test]
    fn an_ask_is_a_card_with_its_prompt_once_the_call_returns() {
        let input = json!({ "question": "Merge it?", "options": ["Merge", "Wait"] });
        let asked = zeron_proto::agent_messages::asked_reply("p-1");
        let done = block(&tool("t1", "ask_human", input.clone(), Some(&asked), true, false)).expect("a card");
        assert_eq!(field(&done, "kind"), "forge_ask");
        assert_eq!(field(&done, "id"), "t1");
        assert_eq!(field(&done, "question"), "Merge it?");
        assert_eq!(field(&done, "item"), "p-1");
        assert!(!done.field("pending").unwrap().truthy());
        let Some(Value::List(options)) = done.field("options") else { panic!("options") };
        assert_eq!(options.iter().map(text).collect::<Vec<_>>(), ["Merge", "Wait"]);
        // Still running: a card with nothing to press yet.
        let pending = block(&tool("t1", "ask_human", input.clone(), None, false, false)).expect("a card");
        assert!(pending.field("pending").unwrap().truthy());
        assert!(pending.field("item").is_none_or(|item| matches!(item, Value::Nil)));
        // Refused (not a choice, or the host said no): an ordinary failed tool.
        assert!(block(&tool("t1", "ask_human", input, Some("no"), true, true)).is_none());
        let one = json!({ "question": "Merge it?", "options": ["Merge"] });
        assert!(block(&tool("t1", "ask_human", one, None, true, false)).is_none());
    }

    #[test]
    fn a_started_chat_is_a_line_naming_it() {
        let worker = block(&tool("t2", "start_worker", json!({ "taskId": "t-7" }), Some(r#"{"chatId":"w1"}"#), true, false))
            .expect("a line");
        assert_eq!(field(&worker, "kind"), "forge_started");
        let Some(Value::List(chats)) = worker.field("chats") else { panic!("chats") };
        assert_eq!(chats.len(), 1);
        assert_eq!(field(&chats[0], "chat"), "w1");
        assert_eq!(field(&chats[0], "label"), "task t-7");
        assert!(chats[0].field("worker").unwrap().truthy());
        // Several at once, one line each; failed, said so.
        let many = json!({ "requests": [{ "title": "One" }, { "title": "Two" }] });
        let failed = block(&tool("t3", "create_chats", many, Some("refused"), true, true)).expect("lines");
        let Some(Value::List(chats)) = failed.field("chats") else { panic!("chats") };
        assert_eq!(chats.iter().map(|c| field(c, "label")).collect::<Vec<_>>(), ["One", "Two"]);
        assert!(failed.field("failed").unwrap().truthy());
        assert!(!chats[0].field("worker").unwrap().truthy());
        // Any other tool, Zeron's or not: no block.
        assert!(block(&tool("t4", "send_message", json!({ "chat": "c", "text": "hi" }), None, true, false)).is_none());
        let exec = json!({ "kind": "tool", "id": "t5", "resolved": true, "call": { "kind": "exec", "command": "ls" } });
        assert!(block(&exec).is_none());
    }

    #[test]
    fn grok_s_wrapped_zeron_calls_read_the_same() {
        let part = json!({ "kind": "tool", "id": "t6", "resolved": true, "isError": false, "output": r#"{"chatId":"c9"}"#,
            "call": { "kind": "unknown", "name": "use_tool",
                "input": { "tool_name": "zeron__create_chat", "tool_input": { "title": "Probe" } } } });
        let started = block(&part).expect("a line");
        let Some(Value::List(chats)) = started.field("chats") else { panic!("chats") };
        assert_eq!(field(&chats[0], "chat"), "c9");
        assert_eq!(field(&chats[0], "label"), "Probe");
    }
}
