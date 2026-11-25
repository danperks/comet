#!/usr/bin/env python3
"""Fake `cursor-agent acp` that runs subagents the way 2026.11.22 does.

Speaks ACP over stdio for one prompt, then exits. The frames and their order
are the real CLI's, captured from a run with the `subagents` capability
negotiated: the task tool call and `subagent_spawned` on the spawning
session, the child's transcript as `session/update`s under the child's own
session id, `subagent_state_update` back on the spawning session, and the
prompt answered only once every child is over. A finished task call is
followed by its `cursor/task` request, whichever session made the call, and
a todo update by its `cursor/update_todos`.

Like the real CLI, it turns subagent streaming on only for
`clientCapabilities._meta.subagents` (its ACP SDK drops the top-level
`subagents` key before the check), and without it sends none of the
subagent frames.

The prompt text picks the scenario; see `SCENARIOS`. Driven by
crates/harness/tests/cursor_subagents.rs.
"""
import json
import sys
import time

PARENT = "parent-1"
MODEL = "composer-2.5"
STATE = {"capabilities": {}, "subagents": False, "next_request": 0}
# What each task call was started with, for its `cursor/task`.
TASKS = {}


def emit(frame):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", **frame}) + "\n")
    sys.stdout.flush()


def read():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)


def update(session, body):
    emit({"method": "session/update", "params": {"sessionId": session, "update": body}})


def text(session, said):
    update(session, {"sessionUpdate": "agent_message_chunk",
                     "content": {"type": "text", "text": said}})


def thought(session, said):
    update(session, {"sessionUpdate": "agent_thought_chunk",
                     "content": {"type": "text", "text": said}})


def tool(session, call, title, kind, raw_input):
    update(session, {"sessionUpdate": "tool_call", "toolCallId": call, "title": title,
                     "kind": kind, "status": "pending", "rawInput": raw_input})
    update(session, {"sessionUpdate": "tool_call_update", "toolCallId": call,
                     "status": "in_progress"})


def tool_done(session, call, raw_output):
    update(session, {"sessionUpdate": "tool_call_update", "toolCallId": call,
                     "status": "completed", "rawOutput": raw_output})


def request(method, params):
    """A request to the client, and its answer."""
    STATE["next_request"] += 1
    request_id = STATE["next_request"]
    emit({"id": request_id, "method": method, "params": params})
    while True:
        frame = read()
        if frame.get("id") == request_id and "method" not in frame:
            return frame


def spawn(on, child, call, description, prompt, kind="explore"):
    """The task call on session `on`, then its subagent `child`."""
    TASKS[call] = {"description": description, "prompt": prompt, "agentId": child,
                   # A built-in type is its name, any other `{custom: name}`.
                   "subagentType": kind if kind == "explore" else {"custom": kind}}
    update(on, {"sessionUpdate": "tool_call", "toolCallId": call,
                "title": f"Task: {description}", "kind": "other", "status": "pending",
                "rawInput": {"_toolName": "task", "prompt": prompt, "description": description}})
    if STATE["subagents"]:
        update(on, {"sessionUpdate": "subagent_spawned", "subagentSessionId": child,
                    "name": kind, "task": prompt, "capabilities": {},
                    "_meta": {"cursor": {"toolCallId": call, "agentId": child, "model": MODEL}}})
    update(on, {"sessionUpdate": "tool_call_update", "toolCallId": call, "status": "in_progress"})


def child_text(child, said):
    if STATE["subagents"]:
        text(child, said)


def settle(on, child, call, state):
    if STATE["subagents"]:
        update(on, {"sessionUpdate": "subagent_state_update", "subagentSessionId": child,
                    "state": state,
                    "_meta": {"cursor": {"toolCallId": call, "agentId": child, "model": MODEL}}})


def notify(method, params):
    """A `cursor/*` request about a finished tool call. It names the call and
    no session, and the CLI does not wait for the answer."""
    STATE["next_request"] += 1
    emit({"id": STATE["next_request"], "method": method, "params": params})


def task_done(on, call, raw_output):
    tool_done(on, call, raw_output)
    params = {"toolCallId": call, **TASKS[call]}
    if "durationMs" in raw_output:
        params["durationMs"] = raw_output["durationMs"]
    notify("cursor/task", params)


def todos(session, call, items, merge):
    """A todo update on `session`: `items` are `(id, content, status)`."""
    tool(session, call, "Update TODOs", "other", {"_toolName": "updateTodos"})
    tool_done(session, call, {})
    notify("cursor/update_todos", {
        "toolCallId": call, "merge": merge,
        "todos": [{"id": i, "content": c, "status": s} for i, c, s in items]})


def permission(session, call, title, kind="other", content=None):
    """Ask to run `call`; the outcome as `selected:<option>` or `cancelled`."""
    answer = request("session/request_permission", {
        "sessionId": session,
        "toolCall": {"toolCallId": call, "title": title, "kind": kind, "status": "pending",
                     **({"content": content} if content else {})},
        "options": [
            {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
            {"optionId": "allow-always", "name": "Allow always", "kind": "allow_always"},
            {"optionId": "reject-once", "name": "Reject", "kind": "reject_once"},
        ]})
    outcome = answer.get("result", {}).get("outcome", {})
    if outcome.get("outcome") == "selected":
        return f"selected:{outcome.get('optionId')}"
    return outcome.get("outcome", "unanswered")


def capabilities():
    text(PARENT, json.dumps(STATE["capabilities"], sort_keys=True))


def foreground():
    thought(PARENT, "delegating")
    spawn(PARENT, "child-1", "task-1", "Read README contents", "Read README.md")
    if STATE["subagents"]:
        thought("child-1", "looking")
        update("child-1", {"sessionUpdate": "tool_call", "toolCallId": "read-1",
                           "title": "Read File", "kind": "read", "status": "pending",
                           "rawInput": {}})
        update("child-1", {"sessionUpdate": "tool_call_update", "toolCallId": "read-1",
                           "title": "Read README.md", "rawInput": {"path": "/w/README.md"},
                           "locations": [{"path": "/w/README.md"}]})
        update("child-1", {"sessionUpdate": "tool_call_update", "toolCallId": "read-1",
                           "status": "in_progress"})
        # The parent's session says nothing while the child works.
        time.sleep(0.3)
        tool_done("child-1", "read-1", {"content": "hello\n"})
        text("child-1", "README says ")
        text("child-1", "hello")
    settle(PARENT, "child-1", "task-1", "completed")
    task_done(PARENT, "task-1", {"durationMs": 9920, "isBackground": False})
    text(PARENT, "done")


def concurrent():
    spawn(PARENT, "child-a", "task-a", "Scan A", "scan a")
    spawn(PARENT, "child-b", "task-b", "Scan B", "scan b", kind="generalPurpose")
    child_text("child-b", "b1")
    child_text("child-a", "a1")
    if STATE["subagents"]:
        tool("child-a", "shell-a", "`ls a`", "execute", {"command": "ls a"})
        tool("child-b", "shell-b", "`ls b`", "execute", {"command": "ls b"})
        tool_done("child-b", "shell-b", {"exitCode": 0, "stdout": "", "stderr": ""})
        tool_done("child-a", "shell-a", {"exitCode": 0, "stdout": "", "stderr": ""})
    child_text("child-b", "b2")
    settle(PARENT, "child-a", "task-a", "completed")
    task_done(PARENT, "task-a", {"durationMs": 10, "isBackground": False})
    child_text("child-b", "b3")
    settle(PARENT, "child-b", "task-b", "completed")
    task_done(PARENT, "task-b", {"durationMs": 20, "isBackground": False})
    text(PARENT, "both done")


def permissions():
    spawn(PARENT, "child-1", "task-1", "Look it up", "look it up")
    # A child's web fetch is asked about under the child's session id; its
    # shell command and its write outside the workspace under the top-level
    # session's.
    fetch = permission("child-1", "fetch-1", "Allow web fetch?")
    shell = permission(PARENT, "shell-1", "`ls`", kind="execute")
    write = permission(PARENT, "write-1", "Write /elsewhere/notes.md", kind="edit", content=[
        {"type": "diff", "path": "/elsewhere/notes.md", "oldText": None, "newText": "hi\n"}])
    child_text("child-1", f"fetch {fetch}; shell {shell}; write {write}")
    settle(PARENT, "child-1", "task-1", "completed")
    task_done(PARENT, "task-1", {"durationMs": 10, "isBackground": False})
    text(PARENT, "done")


def background():
    spawn(PARENT, "child-1", "task-1", "Long job", "take a while")
    task_done(PARENT, "task-1", {"durationMs": 37, "isBackground": True})
    text(PARENT, "started")
    time.sleep(0.3)
    child_text("child-1", "working")
    settle(PARENT, "child-1", "task-1", "completed")
    # The completion wakes the parent inside the same prompt.
    text(PARENT, "all done")


def endings():
    spawn(PARENT, "child-f", "task-f", "Fails", "fail")
    spawn(PARENT, "child-c", "task-c", "Cancelled", "get cancelled")
    spawn(PARENT, "child-d", "task-d", "Disconnected", "hang")
    child_text("child-f", "trying")
    settle(PARENT, "child-f", "task-f", "failed")
    task_done(PARENT, "task-f", {"error": "the subagent gave up"})
    settle(PARENT, "child-c", "task-c", "cancelled")
    task_done(PARENT, "task-c", {"error": "aborted"})
    settle(PARENT, "child-d", "task-d", "disconnected")
    task_done(PARENT, "task-d", {"error": "aborted"})
    # Frames that raced the end.
    child_text("child-f", "too late")
    text(PARENT, "all three ended")


def nested():
    spawn(PARENT, "child-1", "task-1", "Outer", "outer job")
    child_text("child-1", "outer starts")
    if STATE["subagents"]:
        spawn("child-1", "grandchild-1", "task-2", "Inner", "inner job")
        text("grandchild-1", "inner works")
        settle("child-1", "grandchild-1", "task-2", "completed")
        task_done("child-1", "task-2", {"durationMs": 5, "isBackground": False})
    child_text("child-1", "outer ends")
    settle(PARENT, "child-1", "task-1", "completed")
    task_done(PARENT, "task-1", {"durationMs": 10, "isBackground": False})
    text(PARENT, "done")


def extensions():
    """The parent and a child each keep a todo list of their own."""
    todos(PARENT, "todo-p1", [("1", "Parent plans", "in_progress")], False)
    spawn(PARENT, "child-1", "task-1", "Tidy up", "tidy up")
    if STATE["subagents"]:
        todos("child-1", "todo-c1", [("1", "Child sweeps", "in_progress"),
                                     ("2", "Child mops", "pending")], False)
        todos("child-1", "todo-c2", [("1", "", "completed")], True)
    settle(PARENT, "child-1", "task-1", "completed")
    task_done(PARENT, "task-1", {"durationMs": 10, "isBackground": False})
    todos(PARENT, "todo-p2", [("1", "", "completed"), ("2", "Parent ships", "pending")], True)
    text(PARENT, "done")


def vanish():
    spawn(PARENT, "child-1", "task-1", "Doomed", "never finishes")
    child_text("child-1", "working")
    sys.exit(1)


def cancelled(prompt_id):
    spawn(PARENT, "child-1", "task-1", "Long job", "take a while")
    child_text("child-1", "working")
    while True:
        frame = read()
        if frame.get("method") == "session/cancel":
            break
    # The CLI aborts the turn's children, reports each, then ends the prompt.
    settle(PARENT, "child-1", "task-1", "cancelled")
    task_done(PARENT, "task-1", {"error": "aborted"})
    emit({"id": prompt_id, "result": {"stopReason": "cancelled"}})
    sys.exit(0)


SCENARIOS = {
    "capabilities": capabilities,
    "foreground": foreground,
    "concurrent": concurrent,
    "permissions": permissions,
    "background": background,
    "endings": endings,
    "nested": nested,
    "extensions": extensions,
    "vanish": vanish,
}


def main():
    if "--version" in sys.argv:
        print("2026.11.22-fixture")
        return
    while True:
        frame = read()
        method = frame.get("method")
        if "id" not in frame or method is None:
            continue
        if method == "initialize":
            STATE["capabilities"] = frame["params"].get("clientCapabilities") or {}
            meta = STATE["capabilities"].get("_meta") or {}
            STATE["subagents"] = meta.get("subagents") is True or isinstance(meta.get("subagents"), dict)
            session = {"subagents": {}} if STATE["subagents"] else {}
            emit({"id": frame["id"], "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True, "sessionCapabilities": session}}})
        elif method == "session/new":
            emit({"id": frame["id"], "result": {"sessionId": PARENT}})
        elif method == "session/prompt":
            prompt = " ".join(block.get("text", "") for block in frame["params"]["prompt"])
            if "cancelled" in prompt:
                cancelled(frame["id"])
            for name, scenario in SCENARIOS.items():
                if name in prompt:
                    scenario()
                    break
            emit({"id": frame["id"], "result": {"stopReason": "end_turn"}})
            return
        else:
            emit({"id": frame["id"], "result": {}})


main()
