use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use zeron_rpc::{RpcError, RpcReply, RpcService, memory_client, methods};

use crate::jsonrpc::handle_request;
use crate::tools::Tools;
use crate::zeron::{Origin, Zeron};

/// Engine stub: answers the few methods these tools call and records the rest.
#[derive(Default)]
pub(super) struct Engine {
    pub calls: Mutex<Vec<(String, Value)>>,
    pub replies: Mutex<Vec<(&'static str, Value)>>,
    /// Methods that fail, and with what.
    pub failures: Mutex<Vec<(&'static str, String)>>,
}

impl Engine {
    pub fn reply(&self, method: &'static str, value: Value) {
        self.replies.lock().unwrap().push((method, value));
    }

    pub fn fail(&self, method: &'static str, message: &str) {
        self.failures.lock().unwrap().push((method, message.to_owned()));
    }
}

#[async_trait]
impl RpcService for Engine {
    async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_owned(), params.clone()));
        if method == methods::LOCAL_DEVICE {
            return Ok(RpcReply::Value(json!({ "deviceId": "dev-local" })));
        }
        let failed = self
            .failures
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| *m == method)
            .map(|(_, message)| message.clone());
        if let Some(message) = failed {
            return Err(RpcError::Failed(message));
        }
        let canned = self
            .replies
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| *m == method)
            .map(|(_, v)| v.clone());
        match canned {
            Some(value) if method.starts_with("Watch") => {
                use futures::StreamExt;
                Ok(RpcReply::Stream(futures::stream::iter([value]).boxed()))
            }
            Some(value) => Ok(RpcReply::Value(value)),
            None => Err(RpcError::UnknownMethod(method.into())),
        }
    }
}

pub(super) fn tools_with(engine: Arc<Engine>, origin: Origin) -> Tools {
    Tools::new(Arc::new(Zeron::with_client(memory_client(engine), origin)))
}

pub(super) fn listed(tools: &Tools) -> Vec<&'static str> {
    tools.list().iter().map(|t| t.name).collect()
}

pub(super) async fn call(tools: &Tools, name: &str, arguments: Value) -> Value {
    handle_request(
        tools,
        json!(1),
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    )
    .await["result"]
        .clone()
}

/// Every engine method our tools call, beyond upstream's. The server dials
/// the engine with the agent-scoped IPC token, which reaches only what
/// `zeron_rpc::agent_allowed` lists: a method missing there is refused and
/// its tool breaks (or, for the probes at server start, silently vanishes).
/// Add a tool's methods here and to `zeron_rpc::methods::AGENT_TOOL_METHODS`;
/// the test below holds the two together, and `Zeron`'s calls assert the
/// same of every method a test reaches.
const ENGINE_METHODS: &[&str] = &[
    methods::OPEN_URL,
    methods::GET_AGENT_TOOL_POLICY,
    methods::MCP_CONNECTED,
    methods::NOTIFY_USER,
    methods::SEARCH_CHATS,
    methods::SLEEP,
    methods::SECURE_INPUT,
    methods::SET_CHAT_WORKSPACE,
    methods::COMPUTER_USE_STATUS,
    methods::COMPUTER_UNLOCK,
    methods::COMPUTER_WAIT,
    methods::COMPUTER_RELEASE,
    methods::COMPUTER_SCREENSHOT,
    methods::COMPUTER_ACT,
    methods::COMPUTER_APPS,
    methods::EXPECT_REPLY,
    methods::AGENT_FOR_CHAT,
    methods::AGENT_DETAIL,
    methods::AGENT_LEDGER,
    methods::AGENT_VERIFY,
    methods::AGENT_ASK,
];

/// The regression this guards: upstream scoped the MCP server's IPC token to
/// an allow-list, our tools' methods were not on it, and the Agent tools,
/// the tool policy and computer use all went missing at once.
#[test]
fn every_engine_method_our_tools_call_is_open_to_agents() {
    for method in ENGINE_METHODS {
        assert!(
            zeron_rpc::agent_allowed(method),
            "{method} is not in zeron_rpc::agent_allowed: the agent-scoped token can't call it"
        );
    }
}

#[tokio::test]
async fn extra_tools_list_and_dispatch_next_to_upstream() {
    let engine = Arc::new(Engine::default());
    let tools = tools_with(engine.clone(), Origin::default());
    let names = listed(&tools);
    assert!(names.contains(&"whoami"), "upstream stays: {names:?}");
    assert!(names.contains(&super::probe::NAME), "{names:?}");
    assert!(tools.has(super::probe::NAME));

    let result = call(&tools, super::probe::NAME, json!({ "x": 1 })).await;
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["structuredContent"]["device"], "dev-local");
    assert_eq!(result["structuredContent"]["args"], json!({ "x": 1 }));
}

#[tokio::test]
async fn a_locked_tool_stays_listed_and_is_refused_by_name() {
    let engine = Arc::new(Engine::default());
    let tools = tools_with(engine.clone(), Origin::default());
    tools
        .agent
        .lock(super::probe::NAME, "Probe is locked until approved");
    assert!(listed(&tools).contains(&super::probe::NAME));
    let refused = call(&tools, super::probe::NAME, json!({})).await;
    assert_eq!(refused["isError"], true);
    assert_eq!(
        refused["content"][0]["text"],
        "Probe is locked until approved"
    );
    assert!(
        engine.calls.lock().unwrap().is_empty(),
        "a refused call never reaches the engine"
    );

    tools.agent.unlock(super::probe::NAME);
    let result = call(&tools, super::probe::NAME, json!({})).await;
    assert_eq!(result["isError"], false, "{result}");
}

#[tokio::test]
async fn a_hand_run_server_is_not_injected() {
    let tools = tools_with(Arc::new(Engine::default()), Origin::default());
    super::init(&tools).await;
    assert!(!tools.agent.injected());
}

#[tokio::test]
async fn a_server_speaking_for_a_chat_is_injected() {
    let origin = Origin {
        chat_id: Some("chat-1".into()),
        device_id: Some("dev-local".into()),
        side_chats_only: false,
        waits_on_background: false,
        delegation: Default::default(),
    };
    let tools = tools_with(Arc::new(Engine::default()), origin);
    super::init(&tools).await;
    assert!(tools.agent.injected());
}

#[test]
fn images_lift_into_content_blocks() {
    let response = json!({
        "content": [{ "type": "text", "text": "huge base64 dump" }],
        "structuredContent": {
            "width": 10,
            "images": [
                { "data": "iVBORw0KGgo=", "mimeType": "image/png" },
                { "data": "/9j/4AAQ" , "mimeType": "image/jpeg" },
                { "nope": true },
            ],
        },
        "isError": false,
    });
    let lifted = super::lift_images(response);
    assert_eq!(lifted["structuredContent"], json!({ "width": 10 }));
    assert_eq!(lifted["isError"], false);
    let content = lifted["content"].as_array().unwrap();
    assert_eq!(content.len(), 3);
    assert_eq!(content[0]["type"], "text");
    assert!(!content[0]["text"].as_str().unwrap().contains("iVBOR"));
    assert_eq!(
        content[1],
        json!({ "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png" })
    );
    assert_eq!(content[2]["mimeType"], "image/jpeg");

    let plain = json!({ "content": [], "structuredContent": { "images": "not a list" } });
    assert_eq!(super::lift_images(plain.clone()), plain);
}

#[tokio::test]
async fn open_url_forwards_to_the_engine_as_the_origin_chat() {
    let engine = Arc::new(Engine::default());
    engine.reply(
        methods::OPEN_URL,
        json!({ "generation": 1, "url": "https://example.com/docs" }),
    );
    let tools = tools_with(
        engine.clone(),
        Origin {
            chat_id: Some("chat-9".into()),
            device_id: Some("dev-local".into()),
            side_chats_only: false,
            waits_on_background: false,
            delegation: Default::default(),
        },
    );
    assert!(listed(&tools).contains(&"open_url"));

    let result = call(
        &tools,
        "open_url",
        json!({ "url": "https://example.com/docs" }),
    )
    .await;
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(
        result["structuredContent"]["opened"],
        "https://example.com/docs"
    );
    assert_eq!(result["structuredContent"]["target"], "user default");
    {
        let calls = engine.calls.lock().unwrap();
        let (method, params) = calls.last().unwrap();
        assert_eq!(method, methods::OPEN_URL);
        assert_eq!(
            params,
            &json!({ "url": "https://example.com/docs", "chatId": "chat-9" })
        );
    }

    call(
        &tools,
        "open_url",
        json!({ "url": "https://a.dev", "where": "external" }),
    )
    .await;
    assert_eq!(
        engine.calls.lock().unwrap().last().unwrap().1["target"],
        "external"
    );

    let before = engine.calls.lock().unwrap().len();
    for bad in [
        json!({ "url": "javascript:alert(1)" }),
        json!({ "url": "https://a.dev", "target": "popup" }),
        json!({}),
    ] {
        let refused = call(&tools, "open_url", bad.clone()).await;
        assert_eq!(refused["isError"], true, "{bad}");
    }
    assert_eq!(
        engine.calls.lock().unwrap().len(),
        before,
        "invalid calls never reach the engine"
    );
}

const CHAT_CONTROL: [&str; 8] = [
    "create_chat",
    "create_chats",
    "send_message",
    "send_messages",
    "wait_for_turn",
    "interrupt_chat",
    "respond_to_input",
    "archive_chat",
];
const CHAT_HISTORY: [&str; 4] = ["list_chats", "get_chat", "read_chat", "search_chats"];

async fn instructions(tools: &Tools) -> String {
    handle_request(tools, json!(0), "initialize", json!({}))
        .await
        .pointer("/result/instructions")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn an_injected_server_follows_the_default_policy() {
    let engine = Arc::new(Engine::default());
    engine.reply(methods::GET_AGENT_TOOL_POLICY, json!({}));
    let tools = tools_with(engine.clone(), Origin::default());
    super::init_with(&tools, true).await;
    assert!(tools.agent.injected());

    let names = listed(&tools);
    for tool in CHAT_CONTROL
        .into_iter()
        .chain(CHAT_HISTORY)
        .chain(["whoami", "open_url"])
    {
        assert!(names.contains(&tool), "{tool} is on by default: {names:?}");
    }

    let text = instructions(&tools).await;
    assert!(
        text.contains("create_chats"),
        "chat control keeps upstream's text: {text}"
    );
    assert!(text.contains("chat history is available"), "{text}");
    assert!(
        text.contains("zeron-chat:"),
        "agents are told how to link a chat: {text}"
    );
}

#[tokio::test]
async fn an_injected_server_applies_the_saved_policy() {
    let engine = Arc::new(Engine::default());
    engine.reply(
        methods::GET_AGENT_TOOL_POLICY,
        json!({ "chatHistory": false, "chatControl": false }),
    );
    let tools = tools_with(engine, Origin::default());
    super::init_with(&tools, true).await;
    let names = listed(&tools);
    for tool in CHAT_HISTORY.into_iter().chain(CHAT_CONTROL) {
        assert!(!names.contains(&tool), "{tool}: {names:?}");
    }
    assert!(names.contains(&"whoami"), "{names:?}");
    for (tool, args, switch) in [
        ("read_chat", json!({ "chat": "x" }), "chatHistory"),
        (
            "send_message",
            json!({ "chat": "x", "text": "hi" }),
            "chatControl",
        ),
        ("create_chats", json!({ "requests": [{}] }), "chatControl"),
    ] {
        let refused = call(&tools, tool, args).await;
        assert_eq!(refused["isError"], true);
        assert!(
            refused["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(switch),
            "{refused}"
        );
    }
    let text = instructions(&tools).await;
    assert!(!text.contains("send_message"), "{text}");
    assert!(text.contains("whoami"), "{text}");
    assert!(!text.contains("chat history is available"), "{text}");
    assert!(
        text.contains("zeron-chat:"),
        "the link format stays available when history tools are off: {text}"
    );
}

#[tokio::test]
async fn tools_that_return_a_chat_id_say_how_to_link_it() {
    let tools = tools_with(Arc::new(Engine::default()), Origin::default());
    let clause = super::policy::CHAT_LINK_TOOL.trim();
    for name in [
        "list_chats",
        "get_chat",
        "read_chat",
        "create_chat",
        "search_chats",
    ] {
        let tool = tools
            .list()
            .into_iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("{name} missing"));
        assert!(
            tool.description.contains(clause),
            "{name}: {}",
            tool.description
        );
    }
}

#[tokio::test]
async fn an_unreachable_policy_means_the_defaults() {
    // The stub has no GetAgentToolPolicy reply: the call fails.
    let tools = tools_with(Arc::new(Engine::default()), Origin::default());
    super::init_with(&tools, true).await;
    assert!(tools.agent.injected());
    assert!(listed(&tools).contains(&"create_chat"));
    assert!(listed(&tools).contains(&"list_chats"));
}

#[tokio::test]
async fn a_hand_run_server_lists_every_upstream_tool() {
    let engine = Arc::new(Engine::default());
    engine.reply(
        methods::GET_AGENT_TOOL_POLICY,
        json!({ "chatHistory": false }),
    );
    let tools = tools_with(engine.clone(), Origin::default());
    super::init_with(&tools, false).await;
    let names = listed(&tools);
    for tool in CHAT_CONTROL.into_iter().chain(CHAT_HISTORY) {
        assert!(names.contains(&tool), "{tool}: {names:?}");
    }
    assert!(instructions(&tools).await.contains("send_message"));
    assert!(
        engine.calls.lock().unwrap().is_empty(),
        "a hand-run server never reads the policy"
    );
}

#[tokio::test]
async fn every_upstream_tool_is_grouped_or_deliberately_ungrouped() {
    let tools = tools_with(Arc::new(Engine::default()), Origin::default());
    let ungrouped = [
        "whoami",
        "list_devices",
        "device_stats",
        "list_projects",
        "list_harnesses",
        "list_models",
        // Upstream's app-customisation tools (plugins, templates, themes):
        // always on, as upstream ships them.
        "create_plugin",
        "export_plugin",
        "list_plugins",
        "describe_elements",
        "plugin_status",
        "install_plugin",
        "update_plugin",
        "list_templates",
        "create_template",
        "use_template",
        "template_status",
        "delete_template",
        "describe_app",
        "export_template",
        "import_template",
        "list_themes",
        "get_theme",
        "create_theme",
        "update_theme",
        "delete_theme",
        "use_theme",
        // Upstream's shell commands on the person's devices. The engine
        // allows them only from a chat with full access (rpc/agent_gate.rs).
        "run_command",
        "command_output",
        "stop_command",
        "list_commands",
        // Upstream's Managed MCP Servers tools (#1589): listing is read-only
        // and changes go through user consent.
        "list_mcp_servers",
        "request_mcp_change",
    ];
    let unplaced: Vec<&str> = tools
        .list()
        .into_iter()
        .map(|def| def.name)
        .filter(|name| !super::handles(name) && !ungrouped.contains(name))
        .filter(|name| super::policy::group_of(name).is_none())
        .collect();
    assert!(
        unplaced.is_empty(),
        "upstream tools that need a policy group (or an explicit always-on entry): {unplaced:?}"
    );
}

#[tokio::test]
async fn notify_user_defaults_to_the_origin_chat_and_validates_locally() {
    let engine = Arc::new(Engine::default());
    engine.reply(
        methods::NOTIFY_USER,
        json!({
            "generation": 1,
            "host": { "delivered": true },
            "relay": { "delivered": true }
        }),
    );
    let tools = tools_with(
        engine.clone(),
        Origin {
            chat_id: Some("chat-9".into()),
            device_id: Some("dev-local".into()),
            side_chats_only: false,
            waits_on_background: false,
            delegation: Default::default(),
        },
    );
    assert!(listed(&tools).contains(&"notify_user"));

    let result = call(
        &tools,
        "notify_user",
        json!({ "title": " Blocked ", "message": "VPN down", "urgency": "urgent" }),
    )
    .await;
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["structuredContent"]["sent"], true);
    assert_eq!(
        engine.calls.lock().unwrap().last().unwrap(),
        &(
            methods::NOTIFY_USER.to_owned(),
            json!({
                "title": "Blocked",
                "body": "VPN down",
                "urgency": "high",
                "sessionId": "chat-9"
            })
        )
    );

    call(
        &tools,
        "notify_user",
        json!({ "title": "t", "body": "b", "chatId": "chat-other" }),
    )
    .await;
    assert_eq!(
        engine.calls.lock().unwrap().last().unwrap().1["sessionId"],
        "chat-other"
    );

    let before = engine.calls.lock().unwrap().len();
    for bad in [
        json!({ "body": "no title" }),
        json!({ "title": "no body" }),
        json!({ "title": "a\nb", "body": "c" }),
        json!({ "title": "t", "body": "b", "urgency": "loud" }),
    ] {
        let refused = call(&tools, "notify_user", bad.clone()).await;
        assert_eq!(refused["isError"], true, "{bad}");
    }
    assert_eq!(engine.calls.lock().unwrap().len(), before);
}

/// Three devices: this one answers, a remote one answers over the relay, an
/// offline one fails.
struct SearchWorld {
    calls: Mutex<Vec<Value>>,
}

#[async_trait]
impl RpcService for SearchWorld {
    async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
        use futures::StreamExt;
        match method {
            methods::LOCAL_DEVICE => Ok(RpcReply::Value(json!({ "deviceId": "dev-local" }))),
            methods::WATCH_CHATS => Ok(RpcReply::Stream(
                futures::stream::iter(vec![json!([
                    { "id": "chat-l", "deviceId": "dev-local", "title": "Local refund",
                      "archived": false, "createdAt": "2026-09-01T00:00:00Z" },
                    { "id": "chat-r", "deviceId": "dev-remote", "title": "Remote",
                      "archived": false, "createdAt": "2026-09-03T00:00:00Z" },
                    { "id": "chat-o", "deviceId": "dev-offline", "title": "Refund offline",
                      "archived": false, "createdAt": "2026-09-02T00:00:00Z" },
                    { "id": "chat-o2", "deviceId": "dev-offline", "title": "Unrelated",
                      "archived": false, "createdAt": "2026-09-02T00:00:00Z" },
                    { "id": "chat-x", "deviceId": "dev-archived", "title": "Refund old",
                      "archived": true, "createdAt": "2026-09-02T00:00:00Z" }
                ])])
                .boxed(),
            )),
            methods::SEARCH_CHATS => {
                self.calls.lock().unwrap().push(params.clone());
                let hit = |chat: &str, device: &str, at: &str| {
                    json!({ "chatId": chat, "deviceId": device, "updatedAt": at,
                            "matches": [{ "offset": 0, "messageId": "m", "role": "user", "text": "refund" }],
                            "totalMatches": 1, "totalMessages": 4 })
                };
                match params.get("targetDeviceId").and_then(Value::as_str) {
                    None => Ok(RpcReply::Value(json!({
                        "hits": [hit("chat-l", "dev-local", "2026-09-01T00:00:00Z")],
                        "chatsSearched": 1
                    }))),
                    Some("dev-remote") => Ok(RpcReply::Value(json!({
                        "hits": [hit("chat-r", "dev-remote", "2026-09-03T00:00:00Z")],
                        "chatsSearched": 2,
                        "truncated": true
                    }))),
                    Some(other) => Err(RpcError::Failed(format!("cannot reach device {other}"))),
                }
            }
            other => Err(RpcError::UnknownMethod(other.into())),
        }
    }
}

#[tokio::test]
async fn search_chats_fans_out_per_host_device_and_merges() {
    let world = Arc::new(SearchWorld {
        calls: Mutex::new(Vec::new()),
    });
    let tools = Tools::new(Arc::new(Zeron::with_client(
        memory_client(world.clone()),
        Origin::default(),
    )));
    let result = call(
        &tools,
        "search_chats",
        json!({ "query": "refund", "hits_per_chat": 3 }),
    )
    .await;
    assert_eq!(result["isError"], false, "{result}");
    let merged = &result["structuredContent"];
    let ids: Vec<&str> = merged["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["chatId"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec!["chat-r", "chat-o", "chat-l"],
        "newest first; the offline device's title match survives"
    );
    assert_eq!(merged["hits"][1]["transcriptUnavailable"], true);
    assert_eq!(merged["chatsSearched"], 3);
    assert_eq!(merged["truncated"], true);
    assert_eq!(merged["unreachableDevices"], json!(["dev-offline"]));

    let calls = world.calls.lock().unwrap();
    let mut targets: Vec<Option<&str>> = calls
        .iter()
        .map(|p| p.get("targetDeviceId").and_then(Value::as_str))
        .collect();
    targets.sort();
    assert_eq!(
        targets,
        vec![None, Some("dev-offline"), Some("dev-remote")],
        "the local engine once, each other host device once, archived-only devices never"
    );
    assert!(
        calls
            .iter()
            .all(|p| p["query"] == "refund" && p["hitsPerChat"] == 3)
    );
    drop(calls);

    let refused = call(&tools, "search_chats", json!({ "query": "  " })).await;
    assert_eq!(refused["isError"], true);
}

/// The description is the mechanism: a model's default for "wait an hour" is
/// a shell sleep, and only naming and refusing that changes it. It also has to
/// say that a user reply drops the wake.
#[test]
fn sleep_schema_refuses_the_shell_sleep_and_says_a_reply_cancels_it() {
    let def = super::sleep::def();
    let text = def.description;
    assert!(text.contains("shell sleep"), "{text}");
    assert!(text.contains("polling loop"), "{text}");
    assert!(text.contains("END YOUR TURN"), "{text}");
    assert!(text.contains("notify_user"), "{text}");
    assert!(
        text.contains("A reply from the user also drops it"),
        "{text}"
    );
    assert!(text.contains("call this again"), "{text}");
    // Nothing is required: `cancel` alone is a complete call.
    assert!(def.input_schema.get("required").is_none());
}

#[test]
fn sleep_args_resolve_the_grammar_but_not_the_clock() {
    let params = super::sleep::params(
        &json!({
            "duration": "2h",
            "reason": " the deploy to finish ",
            "note": "re-run the smoke tests"
        }),
        "chat-1",
        Vec::new(),
    )
    .expect("duration form");
    assert_eq!(
        params,
        json!({
            "chatId": "chat-1",
            "durationMs": 7_200_000,
            "reason": "the deploy to finish",
            "wakePrompt": "re-run the smoke tests",
        })
    );

    let at = super::sleep::params(
        &json!({ "until": "2026-08-16T18:30:00Z" }),
        "chat-1",
        Vec::new(),
    )
    .expect("until form");
    assert_eq!(at["untilMs"], 1_786_905_000_000i64);

    let cancel =
        super::sleep::params(&json!({ "cancel": true }), "chat-1", Vec::new()).expect("cancel");
    assert_eq!(cancel, json!({ "chatId": "chat-1", "cancel": true }));

    assert!(super::sleep::params(&json!({}), "chat-1", Vec::new()).is_err());
    assert!(super::sleep::params(&json!({ "duration": "a while" }), "chat-1", Vec::new()).is_err());

    // A chat wait needs no duration: the engine sets the backstop.
    let worker = zeron_proto::chat_wait::ChatWait {
        chat_id: "chat-2".into(),
        title: Some("Worker".into()),
        baseline: None,
        never_ran: true,
    };
    let on_chat = super::sleep::params(&json!({}), "chat-1", vec![worker]).expect("chat wait");
    assert_eq!(
        on_chat,
        json!({
            "chatId": "chat-1",
            "reason": "Worker (chat-2) to finish",
            "untilChats": [{ "chatId": "chat-2", "title": "Worker", "neverRan": true }],
        })
    );
    assert_eq!(
        super::sleep::chat_refs(&json!({ "untilChats": ["a", " ", "b"] })),
        vec!["a".to_owned(), "b".to_owned()]
    );
    assert_eq!(
        super::sleep::chat_refs(&json!({ "chats": "a" })),
        vec!["a".to_owned()]
    );
}

#[tokio::test]
async fn sleep_is_listed_forwarded_and_tells_the_agent_to_stop() {
    let engine = Arc::new(Engine::default());
    let now = chrono::Utc::now().timestamp_millis();
    engine.reply(
        methods::SLEEP,
        json!({
            "scheduled": {
                "id": "sleep-1",
                "chatId": "chat-9",
                "wakeAtMs": now + 2_700_000,
                "sleptAtMs": now,
                "reason": "CI to go green",
            }
        }),
    );
    let tools = tools_with(
        engine.clone(),
        Origin {
            chat_id: Some("chat-9".into()),
            device_id: Some("dev-local".into()),
            side_chats_only: false,
            waits_on_background: false,
            delegation: Default::default(),
        },
    );
    assert!(listed(&tools).contains(&"sleep"));
    let result = call(
        &tools,
        "sleep",
        json!({ "duration": "45m", "reason": "CI to go green" }),
    )
    .await;
    assert_eq!(result["isError"], false, "{result}");
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("45 minutes"), "{text}");
    assert!(text.contains("END YOUR TURN NOW"), "{text}");
    assert_eq!(
        engine.calls.lock().unwrap().last().unwrap(),
        &(
            methods::SLEEP.to_owned(),
            json!({ "chatId": "chat-9", "durationMs": 2_700_000, "reason": "CI to go green" })
        )
    );

    let hand_run = tools_with(engine, Origin::default());
    let refused = call(&hand_run, "sleep", json!({ "duration": "5m" })).await;
    assert_eq!(refused["isError"], true);
}

#[tokio::test]
async fn secure_input_sends_metadata_for_the_origin_chat_only() {
    let engine = Arc::new(Engine::default());
    engine.reply(
        methods::SECURE_INPUT,
        json!({ "envFile": "/repo/.env.local", "command": { "exitCode": 0 } }),
    );
    let tools = tools_with(
        engine.clone(),
        Origin {
            chat_id: Some("chat-9".into()),
            device_id: Some("dev-local".into()),
            side_chats_only: false,
            waits_on_background: false,
            delegation: Default::default(),
        },
    );
    assert!(listed(&tools).contains(&"secure_input"));
    let def = super::secure_input::def();
    assert!(def.input_schema["properties"].get("secret").is_none());
    assert!(def.input_schema["properties"].get("value").is_none());

    let result = call(
        &tools,
        "secure_input",
        json!({
            "label": " GitHub token ",
            "prompt": "Authenticate the release.",
            "envVar": "GITHUB_TOKEN",
            "envFile": ".env.local",
            // The origin chat wins over anything the model names.
            "chatId": "someone-elses-chat",
        }),
    )
    .await;
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["structuredContent"]["envFile"], "/repo/.env.local");
    assert_eq!(result["structuredContent"]["command"]["exitCode"], 0);
    assert_eq!(
        engine.calls.lock().unwrap().last().unwrap(),
        &(
            methods::SECURE_INPUT.to_owned(),
            json!({
                "chatId": "chat-9",
                "label": "GitHub token",
                "prompt": "Authenticate the release.",
                "envVar": "GITHUB_TOKEN",
                "envFile": ".env.local",
            })
        )
    );

    let before = engine.calls.lock().unwrap().len();
    for bad in [
        json!({ "label": "x", "prompt": "y", "envVar": "BAD-NAME", "envFile": ".env" }),
        json!({ "label": "x", "prompt": "y", "envVar": "OK" }),
    ] {
        let refused = call(&tools, "secure_input", bad.clone()).await;
        assert_eq!(refused["isError"], true, "{bad}");
    }
    assert_eq!(engine.calls.lock().unwrap().len(), before);

    let hand_run = tools_with(engine, Origin::default());
    let refused = call(
        &hand_run,
        "secure_input",
        json!({ "label": "x", "prompt": "y", "envVar": "OK", "envFile": ".env" }),
    )
    .await;
    assert_eq!(refused["isError"], true);
}

#[tokio::test]
async fn set_workspace_resolves_the_project_and_moves_the_origin_chat() {
    let engine = Arc::new(Engine::default());
    engine.reply(
        methods::WATCH_SPACES,
        json!([{ "id": "space-1", "deviceId": "dev-local", "path": "/repo/comet",
                 "createdAt": "2026-09-01T00:00:00Z" }]),
    );
    engine.reply(
        methods::SET_CHAT_WORKSPACE,
        json!({ "chatId": "chat-9", "spaceId": "space-1", "cwd": "/repo/comet/crates",
                "created": false, "name": "comet" }),
    );
    let tools = tools_with(
        engine.clone(),
        Origin {
            chat_id: Some("chat-9".into()),
            device_id: Some("dev-local".into()),
            side_chats_only: false,
            waits_on_background: false,
            delegation: Default::default(),
        },
    );
    assert!(listed(&tools).contains(&"set_workspace"));
    let result = call(
        &tools,
        "set_workspace",
        json!({ "project": "comet", "path": "/repo/comet/crates" }),
    )
    .await;
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["structuredContent"]["projectId"], "space-1");
    assert_eq!(result["structuredContent"]["cwd"], "/repo/comet/crates");
    let note = result["structuredContent"]["note"].as_str().unwrap();
    assert!(note.contains("fresh agent session"), "{note}");
    assert_eq!(
        engine.calls.lock().unwrap().last().unwrap(),
        &(
            methods::SET_CHAT_WORKSPACE.to_owned(),
            json!({ "chatId": "chat-9", "spaceId": "space-1", "path": "/repo/comet/crates" })
        )
    );

    let refused = call(&tools, "set_workspace", json!({})).await;
    assert_eq!(refused["isError"], true);
    let unknown = call(&tools, "set_workspace", json!({ "project": "nope" })).await;
    assert_eq!(unknown["isError"], true);
    let hand_run = tools_with(engine, Origin::default());
    let refused = call(&hand_run, "set_workspace", json!({ "path": "/tmp" })).await;
    assert_eq!(refused["isError"], true);
}

fn chat_origin() -> Origin {
    Origin {
        chat_id: Some("chat-9".into()),
        device_id: Some("dev-local".into()),
        side_chats_only: false,
        waits_on_background: false,
        delegation: Default::default(),
    }
}

fn replace_reply(engine: &Engine, method: &'static str, value: Value) {
    engine.replies.lock().unwrap().retain(|(m, _)| *m != method);
    engine.reply(method, value);
}

fn calls_to(engine: &Engine, method: &str) -> Vec<Value> {
    engine
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m == method)
        .map(|(_, params)| params.clone())
        .collect()
}

fn text(result: &Value) -> String {
    result["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

const COMPUTER: [&str; 5] = [
    super::computer::UNLOCK,
    super::computer::SCREENSHOT,
    super::computer::ACT,
    super::computer::APPS,
    super::computer::WAIT,
];

#[tokio::test]
async fn computer_tools_are_listed_but_refused_until_the_user_approves() {
    let engine = Arc::new(Engine::default());
    engine.reply(methods::GET_AGENT_TOOL_POLICY, json!({}));
    engine.reply(methods::COMPUTER_USE_STATUS, json!({ "approved": false }));
    let tools = tools_with(engine.clone(), chat_origin());
    super::init_with(&tools, true).await;
    assert_eq!(
        calls_to(&engine, methods::COMPUTER_USE_STATUS),
        vec![json!({ "chatId": "chat-9" })]
    );

    let names = listed(&tools);
    for tool in COMPUTER {
        assert!(names.contains(&tool), "{tool} is always listed: {names:?}");
    }
    for tool in super::computer::GATED {
        let refused = call(
            &tools,
            tool,
            json!({ "actions": [{ "action": "screenshot" }] }),
        )
        .await;
        assert_eq!(refused["isError"], true, "{tool}: {refused}");
        assert!(text(&refused).contains("unlock_computer_use"), "{refused}");
    }
    assert!(
        calls_to(&engine, methods::COMPUTER_SCREENSHOT).is_empty()
            && calls_to(&engine, methods::COMPUTER_ACT).is_empty(),
        "a locked tool never reaches the engine"
    );

    // Asking needs a reason, checked before anything is sent.
    let no_reason = call(&tools, super::computer::UNLOCK, json!({})).await;
    assert_eq!(no_reason["isError"], true);
    assert!(calls_to(&engine, methods::COMPUTER_UNLOCK).is_empty());

    // The user denies: still locked, and the agent is told not to re-ask.
    engine.reply(
        methods::COMPUTER_UNLOCK,
        json!({ "granted": false, "reason": "the user denied computer use for this chat" }),
    );
    let denied = call(
        &tools,
        super::computer::UNLOCK,
        json!({ "reason": "Only a native drag reproduces it.", "chatId": "someone-else" }),
    )
    .await;
    assert_eq!(denied["isError"], true);
    assert!(text(&denied).contains("denied"), "{denied}");
    assert!(text(&denied).contains("Do not ask again"), "{denied}");
    let sent = calls_to(&engine, methods::COMPUTER_UNLOCK);
    assert_eq!(
        sent[0]["chatId"], "chat-9",
        "a chatId the model names is ignored"
    );
    assert_eq!(sent[0]["reason"], "Only a native drag reproduces it.");
    assert!(sent[0]["holderId"].as_str().unwrap().starts_with("mcp-"));
    let still = call(&tools, super::computer::SCREENSHOT, json!({})).await;
    assert_eq!(still["isError"], true);

    // Approved: the manual comes back and the tools open.
    replace_reply(
        &engine,
        methods::COMPUTER_UNLOCK,
        json!({ "granted": true }),
    );
    let approved = call(
        &tools,
        super::computer::UNLOCK,
        json!({ "reason": "Only a native drag reproduces it." }),
    )
    .await;
    assert_eq!(approved["isError"], false, "{approved}");
    assert_eq!(approved["structuredContent"]["approved"], true);
    let manual = approved["structuredContent"]["instructions"]
        .as_str()
        .unwrap();
    for tool in super::computer::GATED {
        assert!(manual.contains(tool), "names {tool}");
    }

    engine.reply(
        methods::COMPUTER_SCREENSHOT,
        json!({
            "displayId": 1,
            "path": "/tmp/zeron-computer-use/screen-1.png",
            "width": 1024,
            "height": 640,
            "cursorX": 10,
            "cursorY": 20,
            "frontApp": "Safari — Example",
            "pngBase64": "iVBORw0KGgo=",
        }),
    );
    let shot = call(
        &tools,
        super::computer::SCREENSHOT,
        json!({ "displayId": 1 }),
    )
    .await;
    assert_eq!(shot["isError"], false, "{shot}");
    assert_eq!(
        calls_to(&engine, methods::COMPUTER_SCREENSHOT),
        vec![json!({ "chatId": "chat-9", "displayId": 1 })]
    );
    let content = shot["content"].as_array().unwrap();
    assert_eq!(
        content[1],
        json!({ "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png" })
    );
    assert!(!content[0]["text"].as_str().unwrap().contains("iVBOR"));
    assert!(shot["structuredContent"].get("pngBase64").is_none());
    assert!(shot["structuredContent"].get("images").is_none());
    let note = shot["structuredContent"]["note"].as_str().unwrap();
    assert!(
        note.contains("ruler printed along the top and left"),
        "{note}"
    );
    assert!(note.contains("Safari"), "{note}");
}

#[tokio::test]
async fn an_approved_chat_opens_at_start_and_act_carries_its_identity() {
    let engine = Arc::new(Engine::default());
    engine.reply(methods::GET_AGENT_TOOL_POLICY, json!({}));
    engine.reply(methods::COMPUTER_USE_STATUS, json!({ "approved": true }));
    engine.reply(
        methods::COMPUTER_ACT,
        json!({
            "performed": ["left click x1 at 10,20"],
            "shot": { "displayId": 1, "path": "/tmp/s.png", "width": 8, "height": 8, "pngBase64": "AAAA" },
            "warning": "The pointer was sent to 10,20 but ended up at 40,60",
        }),
    );
    engine.reply(methods::COMPUTER_RELEASE, json!({}));
    let tools = tools_with(engine.clone(), chat_origin());
    super::init_with(&tools, true).await;

    // A malformed batch is refused here, before it reaches the engine.
    let bad = call(&tools, super::computer::ACT, json!({ "actions": [] })).await;
    assert_eq!(bad["isError"], true);
    assert!(calls_to(&engine, methods::COMPUTER_ACT).is_empty());

    let acted = call(
        &tools,
        super::computer::ACT,
        json!({ "actions": [{ "action": "click", "x": 10, "y": 20 }] }),
    )
    .await;
    assert_eq!(acted["isError"], false, "{acted}");
    let sent = &calls_to(&engine, methods::COMPUTER_ACT)[0];
    assert_eq!(sent["chatId"], "chat-9");
    let holder = sent["holderId"].as_str().unwrap().to_owned();
    assert!(holder.starts_with("mcp-"));
    assert_eq!(acted["content"][1]["type"], "image");
    let note = acted["structuredContent"]["note"].as_str().unwrap();
    assert!(note.starts_with("Did: left click"), "{note}");
    assert!(note.contains("ended up at 40,60"), "{note}");

    // Stdin closed: the lease this server took is handed back.
    super::finish(&tools).await;
    assert_eq!(
        calls_to(&engine, methods::COMPUTER_RELEASE),
        vec![json!({ "holderId": holder })]
    );
}

#[tokio::test]
async fn computer_use_policy_off_hides_and_refuses_all_five() {
    let engine = Arc::new(Engine::default());
    engine.reply(
        methods::GET_AGENT_TOOL_POLICY,
        json!({ "computerUse": false }),
    );
    let tools = tools_with(engine.clone(), chat_origin());
    super::init_with(&tools, true).await;
    let names = listed(&tools);
    for tool in COMPUTER {
        assert!(!names.contains(&tool), "{tool}: {names:?}");
    }
    let refused = call(&tools, super::computer::UNLOCK, json!({ "reason": "x" })).await;
    assert_eq!(refused["isError"], true);
    assert!(text(&refused).contains("computerUse"), "{refused}");
    assert!(calls_to(&engine, methods::COMPUTER_USE_STATUS).is_empty());
    assert!(calls_to(&engine, methods::COMPUTER_UNLOCK).is_empty());
    assert!(!instructions(&tools).await.contains("unlock_computer_use"));
}

#[tokio::test]
async fn computer_use_needs_a_chat_and_is_hinted_when_on() {
    let engine = Arc::new(Engine::default());
    engine.reply(methods::GET_AGENT_TOOL_POLICY, json!({}));
    let hand_run = tools_with(engine.clone(), Origin::default());
    super::init_with(&hand_run, false).await;
    let refused = call(&hand_run, super::computer::UNLOCK, json!({ "reason": "x" })).await;
    assert_eq!(refused["isError"], true);
    assert!(text(&refused).contains("ZERON_CHAT_ID"), "{refused}");
    let locked = call(&hand_run, super::computer::APPS, json!({})).await;
    assert_eq!(locked["isError"], true);
    assert!(engine.calls.lock().unwrap().is_empty());

    let injected = tools_with(engine, chat_origin());
    super::init_with(&injected, true).await;
    assert!(
        instructions(&injected)
            .await
            .contains("unlock_computer_use blocks until they approve")
    );
}

#[test]
fn computer_tool_schemas_are_well_formed_and_complete() {
    for def in super::computer::defs() {
        assert!(def.description.len() > 40, "{}", def.name);
        assert_eq!(def.input_schema["type"], "object", "{}", def.name);
    }
    let unlock = super::computer::defs()
        .into_iter()
        .find(|d| d.name == super::computer::UNLOCK)
        .unwrap();
    assert_eq!(unlock.input_schema["required"], json!(["reason"]));
    for route in [
        "tests",
        "scripts",
        "API",
        "temporary",
        "headless",
        "Approve/Deny",
    ] {
        assert!(unlock.description.contains(route), "missing {route}");
    }
    let act = super::computer::defs()
        .into_iter()
        .find(|d| d.name == super::computer::ACT)
        .unwrap();
    let actions: Vec<&str> =
        act.input_schema["properties"]["actions"]["items"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
    for action in [
        "screenshot",
        "move",
        "click",
        "drag",
        "scroll",
        "type",
        "key",
        "wait",
        "launch",
        "open",
    ] {
        assert!(actions.contains(&action), "missing {action}");
    }
}

#[test]
fn the_computer_manual_covers_what_a_model_gets_wrong() {
    let text = super::computer::instructions();
    for needle in [
        "subagent",
        "Code first",
        "temporary debug or test hook",
        "0,0",
        "twice",
        "irreversible",
        "printed along the top and left",
        "region",
        "holding focus",
        "`open` action",
        "one pointer",
        "lease",
        "osascript",
        "watch your window",
    ] {
        assert!(text.contains(needle), "missing {needle:?}");
    }
    for tool in super::computer::GATED {
        assert!(text.contains(tool), "names {tool}");
    }
    let refusal = super::computer::locked_message(super::computer::ACT);
    assert!(refusal.contains("unlock_computer_use") && refusal.contains("temporary test hook"));
    let notice = super::computer::busy_notice(&zeron_proto::computer_use::ComputerHolder {
        holder_id: "mcp-1".into(),
        chat_id: Some("chat-7".into()),
        held_for_ms: 30_000,
        idle_for_ms: 4_000,
    });
    assert!(
        notice.contains("chat-7") && notice.contains("30s") && notice.contains("computer_wait")
    );
}

/// One run's tools as the engine serves them itself (`crate::http`): the
/// endpoint, and the run's grant.
async fn served(
    engine: Arc<Engine>,
    origin: Origin,
) -> (crate::http::McpHttpServer, crate::http::Grant) {
    let factory: crate::http::ToolsFactory = Arc::new(move |origin: &Origin| {
        let chat = origin.chat_id.clone().unwrap_or_default();
        Arc::new(Tools::new(Arc::new(Zeron::with_client(
            memory_client(zeron_rpc::agent_service(engine.clone(), chat)),
            origin.clone(),
        ))))
    });
    let server = crate::http::McpHttpServer::bind(factory).await.unwrap();
    let grant = server.grant(origin).unwrap();
    (server, grant)
}

/// One message on the run's token: the HTTP response's head and body.
async fn send(
    server: &crate::http::McpHttpServer,
    grant: &crate::http::Grant,
    message: Value,
) -> (String, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let body = message.to_string();
    let port = server.port();
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\n\
         Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        grant.token(),
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).await.unwrap();
    let (head, answer) = raw.split_once("\r\n\r\n").expect("an HTTP response");
    (head.to_owned(), answer.to_owned())
}

/// One request on the run's token; the JSON-RPC result.
async fn post(
    server: &crate::http::McpHttpServer,
    grant: &crate::http::Grant,
    method: &str,
    params: Value,
) -> Value {
    let (head, answer) = send(
        server,
        grant,
        json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }),
    )
    .await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}\n{answer}");
    // (A call's answer is chunked: take the one JSON object in it.)
    let json = &answer[answer.find('{').unwrap()..=answer.rfind('}').unwrap()];
    serde_json::from_str::<Value>(json).unwrap()["result"].clone()
}

/// One notification on the run's token.
async fn notify(server: &crate::http::McpHttpServer, grant: &crate::http::Grant, method: &str) {
    let (head, _) = send(server, grant, json!({ "jsonrpc": "2.0", "method": method })).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
}

async fn served_names(server: &crate::http::McpHttpServer, grant: &crate::http::Grant) -> Vec<String> {
    post(server, grant, "tools/list", json!({})).await["tools"]
        .as_array()
        .expect("a tool list")
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

/// The regression this guards: upstream moved agents' tools from a `zeron
/// mcp` process per run into the engine, the gate was only ever decided as
/// that process started, and every run was served as a hand-run server: no
/// policy, nothing locked.
#[tokio::test]
async fn tools_the_engine_serves_follow_the_policy_like_an_injected_server() {
    let engine = Arc::new(Engine::default());
    engine.reply(
        methods::GET_AGENT_TOOL_POLICY,
        json!({ "chatHistory": false }),
    );
    engine.reply(methods::COMPUTER_USE_STATUS, json!({ "approved": false }));
    let (server, grant) = served(engine.clone(), chat_origin()).await;

    let names = served_names(&server, &grant).await;
    for tool in CHAT_HISTORY {
        assert!(!names.iter().any(|name| name == tool), "{tool}: {names:?}");
    }
    assert!(names.iter().any(|name| name == "whoami"), "{names:?}");
    assert!(
        names.iter().any(|name| name == super::computer::SCREENSHOT),
        "{names:?}"
    );

    let refused = post(
        &server,
        &grant,
        "tools/call",
        json!({ "name": "read_chat", "arguments": { "chat": "x" } }),
    )
    .await;
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(text(&refused).contains("chatHistory"), "{refused}");
    let locked = post(
        &server,
        &grant,
        "tools/call",
        json!({ "name": super::computer::SCREENSHOT, "arguments": {} }),
    )
    .await;
    assert_eq!(locked["isError"], true, "{locked}");
    assert!(text(&locked).contains("unlock_computer_use"), "{locked}");

    assert_eq!(
        calls_to(&engine, methods::GET_AGENT_TOOL_POLICY).len(),
        1,
        "decided once for the run, not per request"
    );
    assert_eq!(
        calls_to(&engine, methods::COMPUTER_USE_STATUS),
        vec![json!({ "chatId": "chat-9" })]
    );
}

/// An Agent's registry row as the engine sends it, coordinated by `chat-9`.
fn agent_row() -> Value {
    json!({
        "id": "agent-1",
        "name": "Release Train",
        "deviceId": "dev-local",
        "spaceIds": ["space-1"],
        "chatId": "chat-9",
        "coordinator": { "harness": "claude-code", "sandbox": "workspace-write" },
        "createdAt": "2026-10-24T00:00:00Z",
    })
}

fn agent_tools_listed(names: &[String]) -> Vec<&'static str> {
    super::agent::NAMES
        .into_iter()
        .filter(|tool| names.iter().any(|name| name == tool))
        .collect()
}

/// The regression this guards: an Agent's coordinator lost every coordinator
/// tool (2026-11-22, chat 63b2534a). The engine serves a run's tools itself
/// now, and nothing on that path asked which Agent the run's chat
/// coordinates, so the tools were hidden and refused, with nothing logged.
#[tokio::test]
async fn the_engine_serves_a_coordinator_its_agents_tools() {
    let engine = Arc::new(Engine::default());
    engine.reply(methods::AGENT_FOR_CHAT, json!({ "agent": agent_row() }));
    engine.reply(
        methods::AGENT_DETAIL,
        json!({ "agent": agent_row(), "ledger": { "tasks": [] }, "inbox": [] }),
    );
    let (server, grant) = served(engine.clone(), chat_origin()).await;
    let names = served_names(&server, &grant).await;
    assert_eq!(
        agent_tools_listed(&names),
        super::agent::NAMES,
        "the coordinator's tools: {names:?}"
    );
    assert_eq!(
        calls_to(&engine, methods::AGENT_FOR_CHAT)[0],
        json!({ "chatId": "chat-9" })
    );
    let status = post(
        &server,
        &grant,
        "tools/call",
        json!({ "name": super::agent::AGENT_STATUS, "arguments": {} }),
    )
    .await;
    assert_eq!(status["isError"], false, "{status}");
    assert_eq!(status["structuredContent"]["agent"]["name"], "Release Train");

    // Any other chat's run, on the same endpoint.
    let ordinary = Arc::new(Engine::default());
    ordinary.reply(methods::AGENT_FOR_CHAT, json!({ "agent": null }));
    let (server, grant) = served(ordinary, chat_origin()).await;
    let names = served_names(&server, &grant).await;
    assert!(agent_tools_listed(&names).is_empty(), "{names:?}");
    assert!(names.iter().any(|name| name == "whoami"), "{names:?}");
    let refused = post(
        &server,
        &grant,
        "tools/call",
        json!({ "name": super::agent::AGENT_STATUS, "arguments": {} }),
    )
    .await;
    assert_eq!(refused["isError"], true);
    assert!(text(&refused).contains("this chat is not one"), "{refused}");
}

/// The WARN and ERROR events logged on this thread while the guard lives,
/// each as its fields (`message=… reason=…`).
fn warnings() -> (Arc<Mutex<Vec<String>>>, tracing::subscriber::DefaultGuard) {
    use tracing::span;

    struct Warnings(Arc<Mutex<Vec<String>>>);
    struct Fields(String);
    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            use std::fmt::Write;
            let _ = write!(self.0, "{}={value:?} ", field.name());
        }
    }
    impl tracing::Subscriber for Warnings {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }
        fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }
        fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
        fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            self.0.lock().unwrap().push(fields.0);
        }
        fn enter(&self, _: &span::Id) {}
        fn exit(&self, _: &span::Id) {}
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    let guard = tracing::subscriber::set_default(Warnings(seen.clone()));
    (seen, guard)
}

/// The coordinator's tools going missing is never silent: a row this build
/// can't read, an engine that fails or says nothing useful, and a chat that
/// used to be a coordinator each log why, and the agent is told too.
#[tokio::test]
async fn a_coordinator_left_without_its_tools_is_logged_with_the_reason() {
    let (seen, _guard) = warnings();
    let logged = |needles: &[&str]| {
        let seen = seen.lock().unwrap();
        let found = seen
            .iter()
            .any(|line| needles.iter().all(|needle| line.contains(needle)));
        assert!(found, "no warning with {needles:?}: {seen:?}");
    };

    // A row of a shape this build can't read (another build wrote it).
    let engine = Arc::new(Engine::default());
    engine.reply(methods::GET_AGENT_TOOL_POLICY, json!({}));
    engine.reply(
        methods::AGENT_FOR_CHAT,
        json!({ "agent": { "id": "agent-1", "name": "Release Train" } }),
    );
    let tools = tools_with(engine.clone(), chat_origin());
    super::init_with(&tools, true).await;
    assert!(!listed(&tools).contains(&super::agent::AGENT_STATUS));
    logged(&["chat-9", "agent-1", "can't be read", "missing field"]);
    let refused = call(&tools, super::agent::AGENT_STATUS, json!({})).await;
    assert_eq!(refused["isError"], true);
    assert!(text(&refused).contains("could not tell"), "{refused}");
    assert!(text(&refused).contains("agent-1"), "{refused}");

    // The engine fails, then answers nothing useful: asked again each time.
    for (broken, needles) in [
        (None, ["did not say", "registry is not ready"]),
        (Some(json!({})), ["names no `agent`", "{}"]),
    ] {
        seen.lock().unwrap().clear();
        engine.replies.lock().unwrap().retain(|(m, _)| *m != methods::AGENT_FOR_CHAT);
        engine.failures.lock().unwrap().clear();
        match broken {
            Some(reply) => engine.reply(methods::AGENT_FOR_CHAT, reply),
            None => engine.fail(methods::AGENT_FOR_CHAT, "registry is not ready"),
        }
        let before = calls_to(&engine, methods::AGENT_FOR_CHAT).len();
        handle_request(&tools, json!(1), "tools/list", json!({})).await;
        assert_eq!(calls_to(&engine, methods::AGENT_FOR_CHAT).len(), before + 1);
        logged(&needles);
        assert!(!listed(&tools).contains(&super::agent::AGENT_STATUS));
    }

    // It answers: the tools are there at the next listing, and stay.
    seen.lock().unwrap().clear();
    replace_reply(&engine, methods::AGENT_FOR_CHAT, json!({ "agent": agent_row() }));
    let relisted = handle_request(&tools, json!(1), "tools/list", json!({})).await;
    assert!(
        relisted["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == super::agent::AGENT_STATUS),
        "{relisted}"
    );
    let settled = calls_to(&engine, methods::AGENT_FOR_CHAT).len();
    handle_request(&tools, json!(1), "tools/list", json!({})).await;
    assert_eq!(
        calls_to(&engine, methods::AGENT_FOR_CHAT).len(),
        settled,
        "an answer is not asked for again at every listing"
    );
    assert!(seen.lock().unwrap().is_empty(), "{:?}", seen.lock().unwrap());

    // A chat the engine says used to be a coordinator: the engine's reason.
    let engine = Arc::new(Engine::default());
    engine.reply(
        methods::AGENT_FOR_CHAT,
        json!({ "agent": null, "reason": "Agent \"Release Train\" (agent-1) is archived" }),
    );
    let tools = tools_with(engine.clone(), chat_origin());
    super::init_with(&tools, true).await;
    logged(&["chat-9", "agent-1", "is archived"]);
    let refused = call(&tools, super::agent::AGENT_STATUS, json!({})).await;
    assert!(text(&refused).contains("this chat is not one"), "{refused}");

    // An ordinary chat, and an engine from before Agents: nothing to say.
    seen.lock().unwrap().clear();
    for reply in [Some(json!({ "agent": null })), None] {
        let engine = Arc::new(Engine::default());
        engine.reply(methods::GET_AGENT_TOOL_POLICY, json!({}));
        engine.reply(methods::COMPUTER_USE_STATUS, json!({ "approved": false }));
        if let Some(reply) = reply {
            engine.reply(methods::AGENT_FOR_CHAT, reply);
        }
        let tools = tools_with(engine.clone(), chat_origin());
        super::init_with(&tools, true).await;
        handle_request(&tools, json!(1), "tools/list", json!({})).await;
        assert_eq!(calls_to(&engine, methods::AGENT_FOR_CHAT).len(), 1);
    }
    assert!(seen.lock().unwrap().is_empty(), "{:?}", seen.lock().unwrap());
}

/// The `McpConnected` reports the engine has had, once `count` are in (they
/// are sent off the reply's path) and nothing more follows.
async fn connection_reports(engine: &Engine, count: usize) -> Vec<Value> {
    for _ in 0..500 {
        if calls_to(engine, methods::MCP_CONNECTED).len() >= count {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    calls_to(engine, methods::MCP_CONNECTED)
}

fn initialize() -> Value {
    json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } })
}

/// The engine restarts a session it does not hear from, and tools it serves
/// itself never said a word (no process read the run's id): every Cursor
/// CLI and Grok session was restarted after its window, then told it had no
/// Zeron tools. The run named on the grant is reported as soon as its agent
/// is past `initialize`, once.
#[tokio::test]
async fn a_run_the_engine_serves_reports_its_agent_connected_once() {
    let run_7 = json!({ "chatId": "chat-9", "run": "run-7" });

    // The handshake's end, for an agent that lists nothing until a prompt
    // needs a tool.
    let engine = Arc::new(Engine::default());
    engine.reply(methods::MCP_CONNECTED, json!({}));
    let (server, grant) = served(engine.clone(), chat_origin()).await;
    grant.expect_connected("run-7");
    post(&server, &grant, "initialize", initialize()).await;
    assert!(
        connection_reports(&engine, 0).await.is_empty(),
        "answering initialize is not the agent having read the answer"
    );
    notify(&server, &grant, "notifications/initialized").await;
    assert_eq!(connection_reports(&engine, 1).await, vec![run_7.clone()]);
    post(&server, &grant, "tools/list", json!({})).await;
    notify(&server, &grant, "notifications/initialized").await;
    assert_eq!(connection_reports(&engine, 1).await.len(), 1, "said once");

    // A client that skips the notification: its first listing.
    let engine = Arc::new(Engine::default());
    engine.reply(methods::MCP_CONNECTED, json!({}));
    let (server, grant) = served(engine.clone(), chat_origin()).await;
    grant.expect_connected("run-7");
    post(&server, &grant, "initialize", initialize()).await;
    post(&server, &grant, "tools/list", json!({})).await;
    assert_eq!(connection_reports(&engine, 1).await, vec![run_7.clone()]);
    post(&server, &grant, "tools/list", json!({})).await;
    assert_eq!(connection_reports(&engine, 1).await.len(), 1, "said once");

    // A runtime started ahead of its run connects before there is a run to
    // name: the run is reported when the engine names it.
    let engine = Arc::new(Engine::default());
    engine.reply(methods::MCP_CONNECTED, json!({}));
    let (server, grant) = served(engine.clone(), chat_origin()).await;
    post(&server, &grant, "initialize", initialize()).await;
    notify(&server, &grant, "notifications/initialized").await;
    assert!(connection_reports(&engine, 0).await.is_empty(), "no run to report");
    grant.expect_connected("run-7");
    assert_eq!(connection_reports(&engine, 1).await, vec![run_7]);

    // A run the engine does not wait to hear about reports nothing.
    let engine = Arc::new(Engine::default());
    engine.reply(methods::MCP_CONNECTED, json!({}));
    let (server, grant) = served(engine.clone(), chat_origin()).await;
    post(&server, &grant, "initialize", initialize()).await;
    notify(&server, &grant, "notifications/initialized").await;
    post(&server, &grant, "tools/list", json!({})).await;
    assert!(connection_reports(&engine, 0).await.is_empty());
}

/// An engine with one desktop: an acting batch takes its lease for the
/// batch's holder and is refused while another holds it (as the engine's
/// `ComputerUse` does), and `ComputerRelease` hands it back.
#[derive(Default)]
struct Desk {
    /// The holder and its chat.
    lease: Mutex<Option<(String, String)>>,
    releases: Mutex<Vec<String>>,
}

impl Desk {
    fn lease(&self) -> Option<(String, String)> {
        self.lease.lock().unwrap().clone()
    }
}

#[async_trait]
impl RpcService for Desk {
    async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
        let reply = match method {
            methods::LOCAL_DEVICE => json!({ "deviceId": "dev-local" }),
            methods::GET_AGENT_TOOL_POLICY => json!({}),
            methods::AGENT_FOR_CHAT => json!({ "agent": null }),
            methods::COMPUTER_USE_STATUS => json!({ "approved": true }),
            methods::COMPUTER_ACT => {
                let holder = params["holderId"].as_str().expect("a holder").to_owned();
                let chat = params["chatId"].as_str().expect("a chat").to_owned();
                let mut lease = self.lease.lock().unwrap();
                if let Some((held_by, its_chat)) = lease.as_ref()
                    && *held_by != holder
                {
                    return Err(RpcError::Failed(format!(
                        "The desktop is in use: another agent (chat {its_chat}) is driving"
                    )));
                }
                *lease = Some((holder, chat));
                json!({
                    "performed": ["left click x1 at 10,20"],
                    "shot": { "displayId": 1, "path": "/tmp/s.png", "width": 8, "height": 8, "pngBase64": "AAAA" },
                })
            }
            methods::COMPUTER_RELEASE => {
                let holder = params["holderId"].as_str().expect("a holder").to_owned();
                let mut lease = self.lease.lock().unwrap();
                if lease.as_ref().is_some_and(|(held_by, _)| *held_by == holder) {
                    *lease = None;
                }
                self.releases.lock().unwrap().push(holder);
                json!({})
            }
            other => return Err(RpcError::UnknownMethod(other.into())),
        };
        Ok(RpcReply::Value(reply))
    }
}

/// Every chat's tools live in the engine's process when it serves them, and
/// the lease was held under the process id: two chats' agents were one
/// holder, each clicking inside the other's session, and nothing handed the
/// lease back when a run ended. Each run is its own holder, and its lease
/// goes when its grant does.
#[tokio::test]
async fn chats_the_engine_serves_hold_the_desktop_one_at_a_time() {
    let desk = Arc::new(Desk::default());
    let factory: crate::http::ToolsFactory = {
        let desk = desk.clone();
        Arc::new(move |origin: &Origin| {
            let chat = origin.chat_id.clone().unwrap_or_default();
            Arc::new(Tools::new(Arc::new(Zeron::with_client(
                memory_client(zeron_rpc::agent_service(desk.clone(), chat)),
                origin.clone(),
            ))))
        })
    };
    let server = crate::http::McpHttpServer::bind(factory).await.unwrap();
    let grant = |chat: &str| {
        server
            .grant(Origin {
                chat_id: Some(chat.into()),
                ..chat_origin()
            })
            .unwrap()
    };
    let click = || {
        json!({
            "name": super::computer::ACT,
            "arguments": { "actions": [{ "action": "click", "x": 10, "y": 20 }] },
        })
    };
    let until = async |what: &str, done: &dyn Fn() -> bool| {
        for _ in 0..400 {
            if done() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("timed out waiting for {what}");
    };

    let (a, b) = (grant("chat-a"), grant("chat-b"));
    let acted = post(&server, &a, "tools/call", click()).await;
    assert_eq!(acted["isError"], false, "{acted}");
    let (holder_a, chat) = desk.lease().expect("chat-a holds the desktop");
    assert_eq!(chat, "chat-a");

    // Another chat's agent is another holder: refused, not let in on the
    // same lease.
    let refused = post(&server, &b, "tools/call", click()).await;
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(text(&refused).contains("chat chat-a"), "{refused}");
    assert_eq!(desk.lease(), Some((holder_a.clone(), "chat-a".into())));

    // Its run ending hands back only what it held: chat-a's lease stays.
    drop(b);
    until("chat-b's release", &|| !desk.releases.lock().unwrap().is_empty()).await;
    let holder_b = desk.releases.lock().unwrap()[0].clone();
    assert_ne!(holder_b, holder_a, "each run is its own holder");
    assert_eq!(desk.lease(), Some((holder_a.clone(), "chat-a".into())));

    // chat-a's run ends: the desktop is free at once, and the next agent
    // takes it under an id of its own.
    drop(a);
    until("chat-a's lease to be handed back", &|| desk.lease().is_none()).await;
    let b = grant("chat-b");
    let acted = post(&server, &b, "tools/call", click()).await;
    assert_eq!(acted["isError"], false, "{acted}");
    let (holder, chat) = desk.lease().expect("chat-b holds the desktop");
    assert_eq!(chat, "chat-b");
    assert!(holder != holder_a && holder != holder_b, "{holder}");

    // A run that never acted has nothing to hand back.
    let quiet = grant("chat-c");
    post(&server, &quiet, "tools/list", json!({})).await;
    let before = desk.releases.lock().unwrap().len();
    drop(quiet);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(desk.releases.lock().unwrap().len(), before);
}
