//! Computer use: look at and drive the host's desktop, behind a per-chat
//! approval only the user can give.
//!
//! All five tools are always listed (clients ignore `tools/list_changed`, so
//! a tool revealed late is a tool never seen). Every call except
//! `unlock_computer_use` is refused through the [`Gate`](super::Gate)'s
//! per-tool lock until the chat is approved. The unlock asks the engine
//! (`ComputerUnlock`), which puts an Approve / Deny prompt on the host's
//! desktop and blocks until the user answers there; nothing here, and no RPC
//! this server can make, grants approval by itself. A server started for an
//! already-approved chat opens at [`init`]. The engine checks the approval
//! again on every call, so a stale gate cannot outlive a revocation.
//!
//! Screenshots come back as MCP image blocks via `lift_images`. The desktop
//! lease this server took is handed back when stdin closes ([`finish`]), or,
//! for tools the engine serves itself, when the run they were made for ends.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde_json::{Value, json};
use zeron_proto::computer_use::{
    ComputerActionOutcome, ComputerActionRequest, ComputerApp, ComputerHolder, ComputerRegion,
    ComputerShot, ComputerUnlockStatus, ComputerWaitResult, normalize_reason,
};
use zeron_rpc::methods;

use crate::tools::{ToolDef, Tools};

pub const UNLOCK: &str = "unlock_computer_use";
pub const SCREENSHOT: &str = "computer_screenshot";
pub const ACT: &str = "computer_act";
pub const APPS: &str = "computer_apps";
pub const WAIT: &str = "computer_wait";

/// The tools the unlock opens.
pub const GATED: [&str; 4] = [SCREENSHOT, ACT, APPS, WAIT];

/// One agent's hold on the desktop.
#[derive(Default)]
pub struct Holder {
    /// The id its lease is held under.
    id: OnceLock<String>,
    /// Whether it ever sent an acting batch, so [`finish`] knows there may
    /// be a lease to hand back.
    acted: AtomicBool,
}

pub fn defs() -> Vec<ToolDef> {
    vec![
        unlock_def(),
        screenshot_def(),
        act_def(),
        apps_def(),
        wait_def(),
    ]
}

pub fn handles(name: &str) -> bool {
    name == UNLOCK || GATED.contains(&name)
}

/// The id this agent's lease is held under. One `zeron mcp` process is one
/// agent, so its process id tells it from the rest.
fn holder_id(tools: &Tools) -> &str {
    tools
        .agent
        .computer
        .id
        .get_or_init(|| format!("mcp-{}", std::process::id()))
}

/// Tools the engine serves itself all live in its process: each run's are a
/// holder of their own, or every chat's agent would hold one lease between
/// them and click through each other. Called before their first use.
pub fn serve(tools: &Tools) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let _ = tools.agent.computer.id.set(format!(
        "mcp-{}-run-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
}

fn chat_id(tools: &Tools) -> Result<&str, String> {
    tools.zeron.origin().chat_id.as_deref().ok_or_else(|| {
        "computer use is approved per chat, and this server has no chat (ZERON_CHAT_ID); only a \
         server Zeron starts for a chat can use it"
            .to_owned()
    })
}

/// What a gated tool says before the unlock. Names the tool to call rather
/// than only refusing, so the model's next move is obvious.
pub fn locked_message(name: &str) -> String {
    format!(
        "{name} is locked. Prefer code, tests, scripts, APIs, launch arguments, fixtures, or a \
         temporary test hook. If pointer/keyboard interaction is still genuinely necessary, call \
         {UNLOCK} with a concrete reason; the user must approve it in Zeron on this machine \
         before any computer-use tool works."
    )
}

/// Lock the gated tools, then open them if the engine says this chat is
/// already approved. Called once at server start, after the policy.
pub async fn init(tools: &Tools) {
    for tool in GATED {
        tools.agent.lock(tool, locked_message(tool));
    }
    let Some(chat_id) = tools.zeron.origin().chat_id.clone() else {
        return;
    };
    if !tools.agent.listed(UNLOCK) {
        return;
    }
    let status = tokio::time::timeout(
        super::POLICY_TIMEOUT,
        tools
            .zeron
            .call(methods::COMPUTER_USE_STATUS, json!({ "chatId": chat_id })),
    )
    .await;
    if let Ok(Ok(status)) = status
        && status.get("approved").and_then(Value::as_bool) == Some(true)
    {
        open(tools);
    }
}

fn open(tools: &Tools) {
    for tool in GATED {
        tools.agent.unlock(tool);
    }
}

/// Stdin closed, or the run these tools were served for ended: the agent's
/// session is over. Hand the desktop back now so the next agent waits zero
/// seconds instead of the lease's idle timeout. Best effort; the lease
/// lapses on its own.
pub async fn finish(tools: &Tools) {
    if !tools.agent.computer.acted.load(Ordering::Relaxed) {
        return;
    }
    let _ = tokio::time::timeout(
        super::POLICY_TIMEOUT,
        tools.zeron.call(
            methods::COMPUTER_RELEASE,
            json!({ "holderId": holder_id(tools) }),
        ),
    )
    .await;
}

/// Appended to `initialize` instructions while the group is on.
pub const HINT: &str = "\n\n\
Computer use is a last resort: write and run code, tests, scripts, APIs, \
fixtures, launch arguments, headless automation, or temporary test hooks \
instead of clicking whenever possible. Even when the user explicitly asks for \
GUI work, unlock_computer_use blocks until they approve it in Zeron.";

pub async fn call(tools: &Tools, name: &str, args: Value) -> Result<Value, String> {
    match name {
        UNLOCK => unlock(tools, &args).await,
        SCREENSHOT => screenshot(tools, &args).await,
        ACT => act(tools, args).await,
        APPS => apps(tools, &args).await,
        WAIT => wait(tools, &args).await,
        other => Err(format!("unknown tool: {other}")),
    }
}

async fn unlock(tools: &Tools, args: &Value) -> Result<Value, String> {
    let chat_id = chat_id(tools)?;
    let reason = normalize_reason(args.get("reason").and_then(Value::as_str))?;
    let reply = tools
        .zeron
        .call(
            methods::COMPUTER_UNLOCK,
            json!({ "chatId": chat_id, "holderId": holder_id(tools), "reason": reason }),
        )
        .await
        .map_err(|e| {
            format!(
                "Computer use remains locked because approval could not be requested: {e}. \
                 Continue with code, tests, scripts, APIs, or temporary test hooks instead."
            )
        })?;
    let status: ComputerUnlockStatus = serde_json::from_value(reply).map_err(|e| e.to_string())?;
    if !status.granted {
        let why = status
            .reason
            .as_deref()
            .unwrap_or("the user did not approve it");
        return Err(format!(
            "Computer use was not approved ({why}). The tools remain locked. Do not ask again \
             unless the user gives a new explicit instruction; continue through code, tests, \
             scripts, APIs, or temporary test hooks."
        ));
    }
    open(tools);
    let mut text = instructions();
    if let Some(other) = &status.other {
        text.push_str(&busy_notice(other));
    }
    Ok(json!({ "approved": true, "instructions": text }))
}

fn display_id(args: &Value) -> Option<u32> {
    args.get("displayId")
        .and_then(Value::as_u64)
        .and_then(|id| u32::try_from(id).ok())
}

async fn screenshot(tools: &Tools, args: &Value) -> Result<Value, String> {
    let mut params = json!({ "chatId": chat_id(tools)? });
    if let Some(id) = display_id(args) {
        params["displayId"] = json!(id);
    }
    match args.get("region") {
        None | Some(Value::Null) => {}
        Some(raw) => {
            let region: ComputerRegion = serde_json::from_value(raw.clone())
                .map_err(|e| format!("region is not a rectangle: {e}"))?;
            region.validate()?;
            params["region"] = json!(region);
        }
    }
    let reply = tools
        .zeron
        .call(methods::COMPUTER_SCREENSHOT, params)
        .await
        .map_err(|e| e.to_string())?;
    let shot: ComputerShot = serde_json::from_value(reply).map_err(|e| e.to_string())?;
    let (mut value, images) = shot_parts(shot);
    value["note"] = json!(describe_shot_value(&value));
    value["images"] = images;
    Ok(value)
}

async fn act(tools: &Tools, mut args: Value) -> Result<Value, String> {
    let chat_id = chat_id(tools)?.to_owned();
    // The engine validates too; failing here keeps a bad batch off the wire.
    let request = ComputerActionRequest::from_arguments(&args)?;
    let Some(object) = args.as_object_mut() else {
        return Err("arguments must be an object".into());
    };
    object.insert("chatId".into(), json!(chat_id));
    object.insert("holderId".into(), json!(holder_id(tools)));
    if request.actions.iter().any(|a| a.is_mutating()) {
        tools.agent.computer.acted.store(true, Ordering::Relaxed);
    }
    let reply = tools
        .zeron
        .call(methods::COMPUTER_ACT, args)
        .await
        .map_err(|e| e.to_string())?;
    let outcome: ComputerActionOutcome =
        serde_json::from_value(reply).map_err(|e| e.to_string())?;
    let mut note = format!("Did: {}.", outcome.performed.join(", "));
    let mut value = json!({ "performed": outcome.performed });
    match outcome.shot {
        Some(shot) => {
            let (shot, images) = shot_parts(shot);
            note.push(' ');
            note.push_str(&describe_shot_value(&shot));
            value["shot"] = shot;
            value["images"] = images;
        }
        None => note.push_str(
            " The screenshot afterwards failed, so this is unverified — take one before acting \
             again.",
        ),
    }
    // Ahead of the picture: a mapping that has drifted makes the picture the
    // wrong thing to reason about.
    if let Some(warning) = outcome.warning {
        note.push_str("\n\n");
        note.push_str(&warning);
        value["warning"] = json!(warning);
    }
    value["note"] = json!(note);
    Ok(value)
}

async fn apps(tools: &Tools, args: &Value) -> Result<Value, String> {
    let mut params = json!({ "chatId": chat_id(tools)? });
    if let Some(id) = display_id(args) {
        params["displayId"] = json!(id);
    }
    let reply = tools
        .zeron
        .call(methods::COMPUTER_APPS, params)
        .await
        .map_err(|e| e.to_string())?;
    let apps: Vec<ComputerApp> =
        serde_json::from_value(reply["apps"].clone()).map_err(|e| e.to_string())?;
    let note = describe_apps(&apps);
    Ok(json!({ "apps": apps, "note": note }))
}

async fn wait(tools: &Tools, args: &Value) -> Result<Value, String> {
    let mut params = json!({ "chatId": chat_id(tools)?, "holderId": holder_id(tools) });
    if let Some(ms) = args
        .get("timeoutMs")
        .or_else(|| args.get("timeout_ms"))
        .and_then(Value::as_i64)
        .filter(|ms| *ms > 0)
    {
        params["timeoutMs"] = json!(ms);
    }
    let reply = tools
        .zeron
        .call(methods::COMPUTER_WAIT, params)
        .await
        .map_err(|e| e.to_string())?;
    let outcome: ComputerWaitResult = serde_json::from_value(reply).map_err(|e| e.to_string())?;
    let note = describe_wait(&outcome);
    let mut value = serde_json::to_value(&outcome).map_err(|e| e.to_string())?;
    value["note"] = json!(note);
    Ok(value)
}

/// The shot without its PNG (which would otherwise be read as text), and the
/// PNG as a `lift_images` entry.
fn shot_parts(mut shot: ComputerShot) -> (Value, Value) {
    let png = shot.png_base64.take();
    let value = serde_json::to_value(&shot).unwrap_or_default();
    let images = match png {
        Some(data) => json!([{ "data": data, "mimeType": "image/png" }]),
        None => json!([]),
    };
    (value, images)
}

fn describe_shot_value(value: &Value) -> String {
    serde_json::from_value::<ComputerShot>(value.clone())
        .map(|shot| describe_shot(&shot))
        .unwrap_or_default()
}

/// Says where the picture's coordinate space starts and stops, because every
/// coordinate the model sends back is only meaningful relative to this frame.
///
/// The stated size is worth distrusting on its own — anything carrying the
/// image here may have resized it — so this points at the axis drawn into the
/// picture, which travels with the pixels and cannot fall out of step with
/// them.
fn describe_shot(shot: &ComputerShot) -> String {
    let mut text = match shot.region {
        None => format!(
            "Screenshot of display {}: {}x{} pixels, 0,0 at the top-left.",
            shot.display_id, shot.width, shot.height
        ),
        Some(region) => format!(
            "Close-up of display {}: the {:.0}x{:.0} area at {:.0},{:.0} of the full screen, \
             shown here at {}x{} pixels. The printed numbers are the same coordinates as the \
             full screen — a click at those numbers lands on what you see here.",
            shot.display_id,
            region.width,
            region.height,
            region.x,
            region.y,
            shot.width,
            shot.height
        ),
    };
    text.push_str(
        " Read coordinates off the ruler printed along the top and left edges: those printed \
         numbers are the coordinates to use, even if this image was resized on its way to you.",
    );
    if let (Some(x), Some(y)) = (shot.cursor_x, shot.cursor_y) {
        text.push_str(&format!(" The pointer is at {x},{y}."));
    }
    if let Some(front) = &shot.front_app {
        text.push_str(&format!(
            " Focus is on {front} — keystrokes go there, so check this is the app you mean \
             before typing."
        ));
    }
    text
}

fn describe_apps(apps: &[ComputerApp]) -> String {
    if apps.is_empty() {
        return "No applications have windows on this display.".to_owned();
    }
    let mut text = String::new();
    for app in apps {
        for window in &app.windows {
            let title = if window.title.is_empty() {
                "(untitled)"
            } else {
                &window.title
            };
            text.push_str(&format!(
                "{} — {title}: {:.0},{:.0} to {:.0},{:.0}\n",
                app.name,
                window.x,
                window.y,
                window.x + window.width,
                window.y + window.height
            ));
        }
    }
    text.push_str("Coordinates are pixels in a screenshot of this display.");
    text
}

fn describe_wait(outcome: &ComputerWaitResult) -> String {
    let waited = outcome.waited_ms / 1000;
    if outcome.free {
        return format!(
            "The desktop is free — no other agent holds the lease (waited {waited}s). Act now: \
             your first {ACT} batch takes the lease."
        );
    }
    let who = match outcome.other.as_ref().and_then(|o| o.chat_id.as_deref()) {
        Some(chat) => format!("another agent (chat {chat})"),
        None => "another agent".to_owned(),
    };
    format!(
        "Still busy after {waited}s: {who} holds the desktop. Call {WAIT} again to keep waiting, \
         or make progress without the pointer — region screenshots of your window, or driving \
         your app by shell command, osascript, or its API."
    )
}

/// The manual handed back by the unlock.
///
/// It leads with delegation because that is the instruction most likely to be
/// skipped and most expensive to skip: a computer-use loop is dozens of
/// screenshots, and running it inline buries whatever conversation it was
/// meant to serve.
pub fn instructions() -> String {
    format!(
        "The user approved computer use for this chat. You can now call {SCREENSHOT}, {ACT}, \
         {APPS}, and {WAIT} to drive this Mac's desktop.\n\n{BODY}"
    )
}

/// Who is driving right now, appended to the unlock's reply when the engine
/// reports a live holder. It repeats the essentials of the sharing section
/// because this is the moment they apply.
pub fn busy_notice(holder: &ComputerHolder) -> String {
    let who = match &holder.chat_id {
        Some(chat) => format!("another agent (chat {chat})"),
        None => "another agent".to_owned(),
    };
    format!(
        "\n\n## Right now\n\nThe desktop is currently in use: {who} holds the pointer and \
         keyboard (acting {}s ago, holding for {}s). Do not click, type, drag, or launch until \
         it frees. Watch your own window with region screenshots, drive your app by command \
         (shell, osascript, its API), or call {WAIT} to pause until the desktop is free.",
        holder.idle_for_ms / 1000,
        holder.held_for_ms / 1000,
    )
}

fn unlock_def() -> ToolDef {
    ToolDef {
        name: UNLOCK,
        description: "Request user approval for computer use. This is a LAST RESORT, not a testing shortcut. First interact with the project directly: write and run tests or scripts; use its CLI, API, database, logs, fixtures, launch arguments, accessibility hooks, or headless browser; and when useful make temporary debug/test changes that expose the state or action you need (clean them up before finishing). Do not substitute screenshots and clicks for code you can execute and assert. Call this only after those routes are exhausted, or when the user explicitly requested GUI interaction. A call blocks on an Approve/Deny prompt the user answers in Zeron on this machine, and MUST explain the specific GUI-only need. Approval is scoped to this chat and its subagents. computer_screenshot, computer_act, computer_apps, and computer_wait are listed, but refuse every call until the chat is approved.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "reason": {
                    "type": "string",
                    "description": "Specific reason pointer/keyboard interaction is necessary, including which code-first alternatives were tried or why the user's explicit GUI request requires it."
                }
            },
            "required": ["reason"],
            "additionalProperties": false
        }),
    }
}

/// The crop rectangle, shared by the screenshot tool and the screenshot
/// action so the two cannot describe it differently.
fn region_schema() -> Value {
    json!({
        "type": "object",
        "description": "Show only this rectangle of the last picture, filling the frame. Use it to read text too small to make out on the full screen — the full screen is deliberately delivered small so that nothing resizes it in transit. The close-up is labelled with the same coordinates as the full screen, so a number you read here is a valid click.",
        "properties": {
            "x": { "type": "number", "description": "Left edge, in pixels of the last picture." },
            "y": { "type": "number", "description": "Top edge, in pixels of the last picture." },
            "width": { "type": "number", "description": "Width in pixels of the last picture, at least 16." },
            "height": { "type": "number", "description": "Height in pixels of the last picture, at least 16." }
        },
        "required": ["x", "y", "width", "height"],
        "additionalProperties": false
    })
}

fn screenshot_def() -> ToolDef {
    ToolDef {
        name: SCREENSHOT,
        description: "Take a picture of the desktop and return it. Coordinates for every other computer-use tool are pixels in this picture, with 0,0 at its top-left; the image has an axis printed along the top and left edges, and those printed numbers are the coordinates to use. Call it before your first action and any time you are not certain what is on screen; computer_act already returns a fresh picture after it acts, so you rarely need this in the middle of a loop. Pass a region to zoom into part of the screen when text is too small to read — the close-up keeps the same coordinates.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "displayId": {
                    "type": "integer",
                    "description": "Which display to photograph. Omit for the one you are already working on (or the main display, the first time)."
                },
                "region": region_schema()
            },
            "additionalProperties": false
        }),
    }
}

fn act_def() -> ToolDef {
    ToolDef {
        name: ACT,
        description: "Run one or more desktop actions in order, then return a screenshot of the result. Coordinates are pixels in the most recent screenshot — never in the display's own resolution, and never from a screenshot taken before the screen changed. Batch only steps you are already certain of (click a field, type into it, press return); end the batch wherever you would need to look before deciding. If a step fails, the error names it and lists the steps that already ran, so a retry does not repeat them.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "actions": {
                    "type": "array",
                    "description": "Steps to run in order, at most 20.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "action": {
                                "type": "string",
                                "enum": ["screenshot", "move", "click", "drag", "scroll", "type", "key", "wait", "launch", "open"],
                                "description": "click: press at x,y. move: hover at x,y, e.g. to reveal a menu. drag: press at x,y and release at toX,toY. scroll: wheel at x,y by dx/dy. type: enter literal text into whatever has focus. key: press a chord. wait: let the screen settle. launch: open or focus an app, waiting until it holds focus. open: open a URL in the default browser — always use this for URLs instead of typing into an address bar. screenshot: look, without changing anything — give it a region to have the closing picture show that part of the screen close up."
                            },
                            "region": region_schema(),
                            "x": { "type": "number", "description": "Horizontal pixel in the last screenshot. Required for click, move, drag, and scroll." },
                            "y": { "type": "number", "description": "Vertical pixel in the last screenshot. Required for click, move, drag, and scroll." },
                            "toX": { "type": "number", "description": "Horizontal pixel to release at. Required for drag." },
                            "toY": { "type": "number", "description": "Vertical pixel to release at. Required for drag." },
                            "button": { "type": "string", "enum": ["left", "right", "middle"], "description": "Mouse button for click and drag. Defaults to left." },
                            "count": { "type": "integer", "description": "For click: 1, 2 (double), or 3 (triple). For key: how many times to repeat, up to 20. Defaults to 1." },
                            "modifiers": {
                                "type": "array",
                                "items": { "type": "string", "enum": ["cmd", "shift", "option", "control"] },
                                "description": "Modifiers to hold during a click or drag, e.g. [\"cmd\"] to open a link in a new tab."
                            },
                            "dx": { "type": "integer", "description": "Scroll steps right (negative scrolls left)." },
                            "dy": { "type": "integer", "description": "Scroll steps up (negative scrolls down, which is what reading further down a page needs)." },
                            "text": { "type": "string", "description": "Literal text to type. Newlines are pressed as Return. Use this for content, not for shortcuts." },
                            "key": { "type": "string", "description": "A chord such as \"return\", \"escape\", \"tab\", \"cmd+s\", \"cmd+shift+4\", \"down\". Use this for shortcuts and navigation." },
                            "ms": { "type": "integer", "description": "Milliseconds to wait, up to 10000. Use after an action that starts something slow, like loading a page." },
                            "app": { "type": "string", "description": "Application name or bundle id to open or focus, e.g. \"Safari\" or \"com.apple.Safari\"." },
                            "url": { "type": "string", "description": "http(s) URL to open in the default browser. Required for open. Navigates directly — no address bar, no autocomplete, no typing race." }
                        },
                        "required": ["action"]
                    }
                },
                "displayId": {
                    "type": "integer",
                    "description": "Which display these coordinates belong to. Omit to keep using the one your last screenshot came from."
                },
                "settleMs": {
                    "type": "integer",
                    "description": "How long to let the screen settle before the closing screenshot. Defaults to 400ms; raise it when you have just triggered something slow."
                }
            },
            "required": ["actions"],
            "additionalProperties": false
        }),
    }
}

fn apps_def() -> ToolDef {
    ToolDef {
        name: APPS,
        description: "List the applications with windows on screen, and where each window sits in screenshot pixels. Use it to find out what is running and to aim at a window that is behind another, rather than hunting for it by clicking around.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "displayId": {
                    "type": "integer",
                    "description": "Which display to list windows on. Omit for the one you are already working on."
                }
            },
            "additionalProperties": false
        }),
    }
}

fn wait_def() -> ToolDef {
    ToolDef {
        name: WAIT,
        description: "Pause until the desktop is free to act on — until no other agent holds the pointer-and-keyboard lease — or until the timeout passes. The wait parks on the server and costs nothing while it lasts. Call it when computer_act refused because another agent was driving and your task genuinely needs the pointer. Prefer the lease-free routes first: screenshots of your own window's region, and driving the app by shell command, osascript, or its API — those need no waiting at all. Returns whether the desktop is free now and, when it is not, who still holds it; call again to keep waiting.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "timeoutMs": {
                    "type": "integer",
                    "description": "How long to wait before reporting the desktop still busy, in milliseconds. Defaults to 120000 (2 minutes); capped at 600000 (10 minutes)."
                }
            },
            "additionalProperties": false
        }),
    }
}

const BODY: &str = "\
## Code first, pixels last

Approval does not make clicks the preferred test path. Keep using executable, \
assertable routes wherever they exist: tests, scripts, CLIs, APIs, direct data \
inspection, logs, fixtures, launch arguments, accessibility hooks, and headless \
browsers. It is acceptable to add a temporary debug or test hook so the project \
can be driven and inspected directly; remove temporary changes before finishing. \
Use computer use only for the remaining GUI-only step.

## Hand this to a subagent

Do not run the loop on this thread. One task is dozens of round trips, each \
returning a full-screen image, and inline it will bury the conversation you \
are having with the user. Start a subagent with your harness's Task/subagent tool, give it the \
goal in plain terms rather than a list of clicks, and ask it back for what it \
saw and did.

Use the strongest model your harness offers — Opus 5 (`claude-opus-5-thinking-high`) \
where it is available, otherwise the best on your list. Weaker models misread \
coordinates and click confidently on the wrong thing, and a wrong click here \
lands on a real machine.

Tell the subagent to call `unlock_computer_use` first; it may be talking to a \
fresh server, and the call is cheap.

## The loop

Look, act, look again. `computer_screenshot` starts you off. `computer_act` \
runs your steps and returns a fresh picture, so the next decision is always \
made against what is actually on screen rather than what you expected.

Batch the steps you are already sure of — click the field, type the text, \
press return — and end the batch wherever you would want to look before \
choosing. When a step fails, the error names it and lists what already ran, \
so pick the retry up from there instead of replaying the batch.

## Coordinates

Every coordinate you send is a pixel in the full-screen picture you were most \
recently given, with 0,0 at its top-left. Not the display's real resolution, \
not a window position you remember, not a picture taken before something \
moved.

Each picture has an axis printed along the top and left edges, over a faint \
grid. Read your coordinates off those printed numbers. They are drawn into \
the image itself, so they stay correct even if something between here and you \
resized it — which is why they are there, and why they beat any figure you \
calculate yourself. A close-up uses the same numbers as the full screen: a \
label that says 620 is 620, whether you read it on the whole desktop or on a \
crop of it.

If a click misses, you will be told: the reply says where the pointer was \
sent and where it actually ended up. That message means your coordinates came \
from the wrong picture, and every further click will miss the same way until \
you take a fresh one and measure again.

## Reading small text

The full screen arrives small — small enough that nothing downstream will \
resize it, because a resize nobody can see would quietly break every \
coordinate above. So do not squint at it. Ask for a region instead: pass \
`region` to `computer_screenshot`, or add a `screenshot` step with a region \
to the end of a `computer_act` batch, and that rectangle comes back filling \
the frame at full detail.

A region is given in the pixels of the picture you are looking at now. What \
comes back is magnified, but labelled with the same coordinates as the full \
screen, so a number you read on the close-up is a valid click. Take a \
full-screen picture again only when you need to see outside the crop, not to \
reset the axis.

## Working well

Every reply names the app and window holding focus, as `App — Window title`. \
Check it before you type: keystrokes go to that window, not to the one you \
remember bringing forward. If it is not the app you meant, `launch` it — \
launch waits until the app actually holds focus, and fails loudly when \
something else keeps it.

To open a URL, use the `open` action. It hands the URL to the default \
browser already navigated. Typing into an address bar races its autocomplete \
and loses often enough that it is never worth it.

Prefer a keyboard shortcut to a click when both would do: `cmd+t`, `tab`, and \
`return` land exactly where they are aimed, and pixels do not. Use \
`computer_apps` to find a window rather than clicking around to uncover it, \
and `launch` to bring an app forward rather than hunting for its icon.

If the same target fails twice, stop and describe what you can see. A third \
attempt at a coordinate that has already missed twice is how a session ends \
up somewhere nobody intended.

## One desktop, shared between agents

There is one pointer and one keyboard focus, shared with the user and with \
every other agent working at the same time. Acting takes a lease on the \
desktop: your first acting batch claims it, every further batch renews it, \
and it lapses after 60 seconds without acting. While another agent holds the \
lease, `computer_act` refuses rather than let two sessions interleave clicks \
— and your own clicks would land inside its work just as badly the other way \
around.

When you are told the desktop is busy: do not click, type, drag, launch, or \
open. Looking is always allowed — use `computer_apps` to find the window \
that matters to you and pass its rectangle as `region` to \
`computer_screenshot`, so you watch your window rather than whatever the \
other agent has in front. Drive your own app or site by command instead of \
by pointer: shell commands, `osascript`, the app's CLI or HTTP API, `curl`, \
or a headless browser touch nothing shared and need no lease at all. Only \
when the task genuinely needs the pointer, call `computer_wait` — it parks \
cheaply until the desktop frees or its timeout passes, and names who still \
holds it. When your own pointer work is done, stop acting and end your \
session promptly: the lease frees the moment your session ends, and after a \
minute of idleness either way.

## This is someone's machine

The user is sitting in front of it, and everything you do is visible and \
real. Leave alone what you did not come for: do not close their windows, \
dismiss dialogs you did not cause, or type into an application you were not \
asked to touch.

Anything irreversible or outward-facing — sending a message, posting, \
deleting, paying, installing, changing a system setting — needs the user's \
explicit go-ahead first. Quote what you are about to do and where, then wait. \
If you are in a subagent and cannot ask, stop and report back up instead.";
