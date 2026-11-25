//! Forge (`subagent-wait`): a reply being written that has handed its work
//! to the subagents it spawned and has nothing of its own in flight, and how
//! many of them still run. The transcript then says "Waiting for N
//! subagents…" in the working word's place (ui/screens/chat/
//! forge_subagent_wait.luau), since the agent itself is not working.
//!
//! The rule is the GPUI app's `transcript/waiting.rs` `waiting_label`, read
//! over the entry's JSON (zgx links no `zeron-doc`). `chat::message` puts the
//! count on a streaming reply's row as `forge_waiting`; a row made from its
//! kept one (`chat.rs` `LiveRow`) ends on a plain call or a thought, which
//! never waits, and carries none.

use serde_json::Value as Json;

/// How many subagents the turn of `entry` waits on, when that is all it does:
/// its latest part is a spawn or its narration, no other tool is running, and
/// that many of its subagents still are. None while it works on its own.
pub(crate) fn waiting_on(entry: &Json) -> Option<u32> {
    if entry["role"].as_str() != Some("assistant") {
        return None;
    }
    let parts = entry["parts"].as_array()?;
    let last = parts.last()?;
    let ends_on_handoff = match last["kind"].as_str() {
        Some("text") => true,
        Some("tool") => crate::chat::is_agent(last),
        _ => false,
    };
    if !ends_on_handoff {
        return None;
    }
    let mut running = 0;
    for part in parts.iter().filter(|p| p["kind"].as_str() == Some("tool")) {
        let resolved = part["resolved"].as_bool() == Some(true);
        if !crate::chat::is_agent(part) {
            if !resolved {
                return None;
            }
            continue;
        }
        // Under eager-done (and on Forge hosts) the spawn call resolves while
        // its subagent runs, so a stamped lifecycle wins over `resolved`.
        let live = match part["subagentStatus"].as_str() {
            Some(status) => status == "running",
            None => !resolved,
        };
        running += u32::from(live);
    }
    (running > 0).then_some(running)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn spawn(id: &str, status: &str) -> Json {
        json!({ "kind": "tool", "id": id, "resolved": true, "isError": false,
            "subagentRef": format!("chat--sub--{id}"), "subagentStatus": status,
            "call": { "kind": "unknown", "name": format!("Agent: {id}") } })
    }

    /// A spawn no subagent is bound to yet.
    fn unbound(resolved: bool) -> Json {
        json!({ "kind": "tool", "id": "s0", "resolved": resolved, "isError": false, "call": { "kind": "unknown", "name": "Agent" } })
    }

    fn run(id: &str, resolved: bool) -> Json {
        json!({ "kind": "tool", "id": id, "resolved": resolved, "isError": false, "call": { "kind": "exec", "command": "ls" } })
    }

    fn text(id: &str) -> Json {
        json!({ "kind": "text", "id": id, "text": "When they finish, I'll merge." })
    }

    fn turn(parts: Vec<Json>) -> Json {
        json!({ "id": "a1", "role": "assistant", "status": "streaming", "createdAt": 0, "parts": parts })
    }

    #[test]
    fn counts_running_subagents_once_the_turn_hands_off() {
        let parts = vec![run("r1", true), spawn("s1", "running"), spawn("s2", "done"), spawn("s3", "running")];
        assert_eq!(waiting_on(&turn(parts.clone())), Some(2));
        let mut narrated = parts;
        narrated.push(text("t1"));
        assert_eq!(waiting_on(&turn(narrated)), Some(2), "narration after the spawns still waits");
        assert_eq!(waiting_on(&turn(vec![spawn("s1", "running")])), Some(1));
        // (An MCP-shaped spawn is one too, as `ToolCall::is_subagent_spawn` has it.)
        let mcp = json!({ "kind": "tool", "id": "m1", "resolved": true, "subagentStatus": "running",
            "call": { "kind": "mcp", "server": "grok", "tool": "Agent: m1" } });
        assert_eq!(waiting_on(&turn(vec![mcp])), Some(1));
    }

    #[test]
    fn the_turn_working_on_its_own_is_not_waiting() {
        assert_eq!(waiting_on(&turn(vec![spawn("s1", "running"), run("r1", true)])), None);
        assert_eq!(waiting_on(&turn(vec![spawn("s1", "running"), run("r1", false), text("t1")])), None);
        assert_eq!(waiting_on(&turn(vec![spawn("s1", "done"), text("t1")])), None);
        assert_eq!(waiting_on(&turn(vec![spawn("s1", "failed")])), None);
        assert_eq!(waiting_on(&turn(vec![unbound(false)])), Some(1), "an unbound spawn waits until its call resolves");
        assert_eq!(waiting_on(&turn(vec![unbound(true)])), None);
        // Thinking after the spawns is the agent's own work.
        let thought = json!({ "kind": "reasoning", "id": "th", "text": "What next?" });
        assert_eq!(waiting_on(&turn(vec![spawn("s1", "running"), thought])), None);
        assert_eq!(waiting_on(&turn(vec![])), None);
        let mut prompt = turn(vec![text("t1")]);
        prompt["role"] = json!("user");
        assert_eq!(waiting_on(&prompt), None);
    }

    /// The row says so only while the reply is written: `forge_waiting` on a
    /// streaming reply, none once it settles or while it works itself.
    #[test]
    fn a_streaming_reply_s_row_carries_the_count() {
        let waiting = |entry: &Json| {
            let row = crate::chat::built_whole(|| crate::chat::message(entry, None)).expect("a row");
            row.field("forge_waiting").and_then(|n| n.as_f64())
        };
        let handed_off = turn(vec![spawn("s1", "running"), spawn("s2", "running"), text("t1")]);
        assert_eq!(waiting(&handed_off), Some(2.));
        let mut settled = handed_off.clone();
        settled["status"] = json!("complete");
        assert_eq!(waiting(&settled), None);
        assert_eq!(waiting(&turn(vec![spawn("s1", "running"), run("r1", false)])), None);
    }
}
