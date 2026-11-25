#!/usr/bin/env python3
"""Fake `cursor-agent acp` peer that sends Cursor's ACP extension methods.

Each prompt plays the script in $FAKE_CURSOR_SCRIPT, a JSON list of steps:

  {"request": "<method>", "params": {...}}   a JSON-RPC request; waits for its
                                             answer (a `session/cancel` that
                                             arrives meanwhile is noted)
  {"update": {...}}                          a `session/update` of the session
  {"text": "..."}                            an agent message chunk
  {"mode": true}                             an agent message chunk saying the
                                             session's mode, `mode=<mode>;`

The session has the CLI's `mode` config option (`agent`, `plan`, `ask`),
which `session/set_config_option` sets.

Every answer is appended to $FAKE_CURSOR_LOG as one JSON line,
`{"method": ..., "result": ...}` or `{"method": ..., "error": ...}`: the
exact frame the client sent back. The turn then ends `end_turn`, or
`cancelled` if a `session/cancel` came in.
"""
import json
import os
import sys

SESSION = "cursor-ext-session"
MODE = {"current": "agent"}


def config():
    return [{"id": "mode", "name": "Mode", "category": "mode", "type": "select",
             "currentValue": MODE["current"],
             "options": [{"value": mode, "name": mode} for mode in ("agent", "plan", "ask")]}]


def emit(frame):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", **frame}) + "\n")
    sys.stdout.flush()


def update(value):
    emit({"method": "session/update", "params": {"sessionId": SESSION, "update": value}})


def log(entry):
    with open(os.environ["FAKE_CURSOR_LOG"], "a") as out:
        out.write(json.dumps(entry) + "\n")


def read():
    while True:
        line = sys.stdin.readline()
        if not line:
            sys.exit(0)
        line = line.strip()
        if not line:
            continue
        try:
            return json.loads(line)
        except ValueError:
            continue


def play(steps):
    """Run the script; whether the client cancelled the turn meanwhile."""
    cancelled = False
    next_id = 1000
    for step in steps:
        if "text" in step:
            update({"sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": step["text"]}})
        elif "mode" in step:
            update({"sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"mode={MODE['current']};"}})
        elif "update" in step:
            update(step["update"])
        elif "request" in step:
            next_id += 1
            emit({"id": next_id, "method": step["request"], "params": step.get("params", {})})
            while True:
                frame = read()
                if frame.get("method") == "session/cancel":
                    cancelled = True
                elif "method" not in frame and frame.get("id") == next_id:
                    entry = {"method": step["request"]}
                    for key in ("result", "error"):
                        if key in frame:
                            entry[key] = frame[key]
                    log(entry)
                    break
                elif frame.get("id") is not None and "method" in frame:
                    emit({"id": frame["id"], "result": {}})
    return cancelled


def main():
    while True:
        frame = read()
        method, ident = frame.get("method"), frame.get("id")
        if method is None:
            continue
        if method == "initialize":
            emit({"id": ident, "result": {"protocolVersion": 1,
                                          "agentCapabilities": {"loadSession": True}}})
        elif method == "session/new":
            emit({"id": ident, "result": {"sessionId": SESSION, "configOptions": config()}})
        elif method == "session/set_config_option" and frame["params"].get("configId") == "mode":
            MODE["current"] = frame["params"]["value"]
            emit({"id": ident, "result": {"configOptions": config()}})
        elif method == "session/prompt":
            cancelled = play(json.loads(os.environ.get("FAKE_CURSOR_SCRIPT") or "[]"))
            emit({"id": ident, "result": {"stopReason": "cancelled" if cancelled else "end_turn"}})
        elif ident is not None:
            emit({"id": ident, "result": {}})


if __name__ == "__main__":
    main()
