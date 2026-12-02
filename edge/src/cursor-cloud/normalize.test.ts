import { describe, expect, it } from "vitest";
import {
  SseParser,
  encodeStreamFrame,
  normalizeAgent,
  normalizeBotEntries,
  normalizeBotSession,
  normalizeConversation,
  normalizeEnvironments,
  normalizeMe,
  normalizeModels,
  normalizeProject,
  normalizeRun,
  normalizeStreamFrame,
  runOf
} from "./normalize";

describe("normalize: identity, agents, projects, runs", () => {
  it("reads /v0/me and refuses nameless keys", () => {
    expect(normalizeMe({ apiKeyName: "k", userEmail: "a@b.c", createdAt: "2026-01-01T00:00:00.000Z" })).toEqual({ apiKeyName: "k", email: "a@b.c", createdAt: Date.parse("2026-01-01T00:00:00.000Z") });
    expect(normalizeMe({ apiKeyName: "k" })).toEqual({ apiKeyName: "k" });
    expect(normalizeMe({})).toBeUndefined();
    expect(normalizeMe("nope")).toBeUndefined();
  });

  it("normalizes an agent, defaulting what upstream leaves out", () => {
    const agent = normalizeAgent({ id: "bc-1", name: "Fix", status: "ARCHIVED", url: "https://c/x", createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-02T00:00:00.000Z", latestRunId: "run-1", repos: [{ url: "https://g/r", startingRef: "main" }, { nope: 1 }] });
    expect(agent).toMatchObject({ id: "bc-1", name: "Fix", status: "ARCHIVED", latestRunId: "run-1", repos: [{ url: "https://g/r", startingRef: "main" }] });
    expect(agent!.updatedAt).toBeGreaterThan(agent!.createdAt);
    expect(normalizeAgent({ id: "bc-2", status: "weird" })).toMatchObject({ id: "bc-2", status: "ACTIVE", repos: [], createdAt: 0 });
    expect(normalizeAgent({ name: "no id" })).toBeUndefined();
  });

  it("normalizes projects", () => {
    expect(normalizeProject({ id: "p1", name: "P", status: "ARCHIVED", coordinatorAgentId: "bc-9", url: "https://c/p1", createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z" })).toMatchObject({ id: "p1", status: "ARCHIVED", coordinatorAgentId: "bc-9" });
    expect(normalizeProject({ id: "p2" })).toMatchObject({ status: "ACTIVE" });
    expect(normalizeProject({})).toBeUndefined();
  });

  it("normalizes runs, with active meaning output still to come", () => {
    expect(normalizeRun({ id: "r1", status: "RUNNING" })).toMatchObject({ active: true });
    expect(normalizeRun({ id: "r1", status: "FINISHED", result: "done", durationMs: 5 })).toMatchObject({ active: false, result: "done", durationMs: 5 });
    expect(normalizeRun({ id: "r1", status: "ERROR", error: { code: "x", message: "bad" } })).toMatchObject({ error: { code: "x", message: "bad" } });
    expect(runOf({ run: { id: "r2", status: "CREATING" } })).toMatchObject({ id: "r2", active: true });
    expect(runOf({})).toBeUndefined();
  });

  it("reads models and environments from {items} or a bare array", () => {
    expect(normalizeModels({ items: [{ id: "m", displayName: "M", aliases: ["a", 1] }, { displayName: "no id" }] })).toEqual([{ id: "m", displayName: "M", aliases: ["a"] }]);
    expect(normalizeModels([{ id: "m" }])).toEqual([{ id: "m", displayName: "m" }]);
    expect(normalizeEnvironments({ items: [{ id: "e1", name: "x" }, { name: "named" }, 4] })).toEqual([{ id: "e1", name: "x" }, { id: "named", name: "named" }]);
  });
});

describe("normalize: /v0 conversation", () => {
  it("maps user/assistant messages and drops empty ones", () => {
    expect(
      normalizeConversation({
        id: "bc-1",
        messages: [
          { id: "b1", type: "user_message", text: "hi" },
          { id: "b2", type: "assistant_message", text: "hello" },
          { id: "b3", type: "assistant_message", text: "  " },
          { type: "system", text: "x" },
          { type: "user_message", text: "again" }
        ]
      })
    ).toEqual([
      { id: "b1", role: "user", text: "hi" },
      { id: "b2", role: "assistant", text: "hello" },
      { id: "m4", role: "user", text: "again" }
    ]);
    expect(normalizeConversation(null)).toEqual([]);
  });
});

describe("normalize: SSE", () => {
  it("parses frames across arbitrary chunk boundaries, CRLF and comments", () => {
    const wire = ": hi\r\nid: 1\r\nevent: assistant\r\ndata: {\"text\":\r\ndata: \"a\"}\r\n\r\nevent: done\ndata: {}\n\n";
    for (const size of [1, 2, 3, 7, wire.length]) {
      const parser = new SseParser();
      const frames = [];
      for (let i = 0; i < wire.length; i += size) frames.push(...parser.push(wire.slice(i, i + size)));
      expect(frames, `chunk size ${size}`).toEqual([
        { event: "assistant", id: "1", data: '{"text":\n"a"}' },
        { event: "done", id: "1", data: "{}" }
      ]);
    }
  });

  it("translates every event type", () => {
    const f = (event: string, data: unknown, id?: string) => normalizeStreamFrame({ event, data: JSON.stringify(data), ...(id ? { id } : {}) });
    expect(f("status", { agentId: "bc-1", status: "RUNNING" }, "e1")).toEqual({ type: "status", agentId: "bc-1", status: "RUNNING", state: "running", cursor: "e1" });
    expect(f("status", { runId: "r", status: "WAITING_FOR_BACKGROUND_WORK" })).toMatchObject({ state: "waiting", runId: "r" });
    expect(f("assistant", { text: "hi" })).toEqual({ type: "assistant", text: "hi" });
    expect(f("thinking", { text: "hm" })).toEqual({ type: "thinking", text: "hm" });
    expect(f("tool_call", { callId: "c", name: "read", status: "completed", args: { a: 1 }, result: "ok", truncated: { result: true } })).toEqual({
      type: "tool",
      callId: "c",
      name: "read",
      status: "completed",
      args: { a: 1 },
      result: "ok",
      truncated: { result: true }
    });
    expect(f("interaction_update", { kind: "x" })).toEqual({ type: "interaction", update: { kind: "x" } });
    expect(f("result", { runId: "r", status: "ERROR", error: { code: "c", message: "m" } })).toMatchObject({ type: "result", error: { code: "c", message: "m" } });
    expect(f("heartbeat", {})).toEqual({ type: "heartbeat" });
    expect(f("error", { code: "x", message: "y" })).toEqual({ type: "error", code: "x", message: "y" });
    expect(f("done", {})).toEqual({ type: "done" });
  });

  it("skips what it does not understand and survives bad JSON", () => {
    expect(normalizeStreamFrame({ event: "novel", data: "{}" })).toBeUndefined();
    expect(normalizeStreamFrame({ event: "assistant", data: "{not json" })).toBeUndefined();
    expect(normalizeStreamFrame({ event: "assistant", data: "{}" })).toBeUndefined();
    expect(normalizeStreamFrame({ event: "tool_call", data: JSON.stringify({ name: "x" }) })).toBeUndefined();
  });

  it("re-encodes a frame with the resume cursor as its id, injection-proof", () => {
    expect(encodeStreamFrame({ type: "assistant", text: "a\nb", cursor: "e1" })).toBe('id: e1\nevent: assistant\ndata: {"type":"assistant","text":"a\\nb","cursor":"e1"}\n\n');
    expect(encodeStreamFrame({ type: "done", cursor: "x\ny" }).startsWith("id: xy\n")).toBe(true);
  });
});

describe("normalize: /v0/grokbot", () => {
  it("reads a session (ids stay decimal strings)", () => {
    expect(normalizeBotSession({ id: "4000000000000000001", name: "n", createdAtMs: 5, latestUpdatedSeq: "12" })).toEqual({ id: "4000000000000000001", name: "n", createdAt: 5, latestUpdatedSeq: "12" });
    expect(normalizeBotSession({ id: 7 })).toEqual({ id: "7" });
    expect(normalizeBotSession({ id: "abc" })).toBeUndefined();
    expect(normalizeBotSession({})).toBeUndefined();
  });

  it("reads entries and turn status", () => {
    const out = normalizeBotEntries({
      entries: [
        { seq: "1", updatedSeq: "3", kind: "message", role: "user", text: "hi", createdAtMs: 9 },
        { seq: "2", updatedSeq: "4", kind: "widget" },
        { seq: "x", updatedSeq: "5", kind: "bad" }
      ],
      latestUpdatedSeq: "4",
      turn: { idle: false, inFlight: true, queued: 0 }
    });
    expect(out.entries).toEqual([
      { seq: "1", updatedSeq: "3", kind: "message", role: "user", text: "hi", createdAt: 9 },
      { seq: "2", updatedSeq: "4", kind: "widget" }
    ]);
    expect(out.cursor).toBe("4");
    expect(out.turn).toEqual({ idle: false, inFlight: true, queued: 0, state: "running" });
  });

  it("derives queued/idle, and keeps the caller's cursor when nothing came back", () => {
    expect(normalizeBotEntries({ entries: [], turn: { idle: false, inFlight: false, queued: 2 } }, "9")).toMatchObject({ cursor: "9", turn: { state: "queued", queued: 2 } });
    expect(normalizeBotEntries({}).turn).toEqual({ idle: true, inFlight: false, queued: 0, state: "idle" });
    expect(normalizeBotEntries(null).cursor).toBe("-1");
  });
});
