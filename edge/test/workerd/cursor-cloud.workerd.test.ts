/**
 * Cursor Cloud (src/cursor-cloud/): the CursorCloudAccount DO behind
 * /cursor-cloud/{orgId}/*, against a fake `api.cursor.com` (cursor-fake.ts)
 * and the real RegistryRoom. Standalone: nothing here binds VAULT or any
 * Cloud workflow, as on wrangler.selfhost.jsonc.
 */
import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { encodeHlc, type Op } from "../../src/registry-core";
import { call, newUser, userBearer, type TestUser } from "./cloud-helpers";
import { makeAgent } from "./cursor-agent";

const rand = () => crypto.randomUUID().replace(/-/g, "").slice(0, 10);
const newKey = () => `cursor_${rand()}${rand()}`;

type WireRow = { kind: string; id: string; deleted: boolean; fields: Record<string, unknown> };
type Json = Record<string, any>;

const cc = (u: TestUser, method: string, path: string, body?: unknown, bearer = userBearer(u)) => call(method, `/cursor-cloud/org1${path}`, bearer, body);
const ok = async (res: Response, status = 200): Promise<Json> => {
  const text = await res.text();
  expect(res.status, text).toBe(status);
  return text ? JSON.parse(text) : {};
};

const registry = async (u: TestUser): Promise<WireRow[]> => ((await (await call("GET", "/registry/org1/rows", userBearer(u))).json()) as { rows: WireRow[] }).rows;
const live = (rows: WireRow[], kind: string) => rows.filter((r) => r.kind === kind && !r.deleted);
const row = (rows: WireRow[], kind: string, id: string) => rows.find((r) => r.kind === kind && r.id === id);

const fake = {
  seed: (key: string, seed: Json) => fetch("https://cursor.test/__seed", { method: "POST", body: JSON.stringify({ key, ...seed }) }),
  fail: (key: string, match: string, status: number, times = 1) => fetch("https://cursor.test/__fail", { method: "POST", body: JSON.stringify({ key, match, status, times }) }),
  state: async (key: string): Promise<{ calls: Json[]; projects: Json[]; agents: Json[]; bots: Json[] }> => (await fetch(`https://cursor.test/__state?key=${key}`)).json()
};

const stub = (u: TestUser) => env.CURSOR_CLOUD.get(env.CURSOR_CLOUD.idFromName(`cursorcloud1/org1/${u.userId}`));

/** A user with one Cursor account that already has a project, a worker and a standalone agent upstream. */
const world = async (extra: Json = {}) => {
  const u = newUser("cc");
  const key = newKey();
  const coord = makeAgent("bc-coord", { name: "Coordinator" });
  const worker = makeAgent("bc-worker", { name: "Worker 1" });
  const solo = makeAgent("bc-solo", { name: "Solo task" });
  await fake.seed(key, {
    projects: [{ id: "p1", name: "Launch", status: "ACTIVE", coordinatorAgentId: "bc-coord", url: "https://cursor.com/projects/p1", createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-02T00:00:00.000Z" }],
    projectAgents: { p1: [worker] },
    // The all-agents list holds project agents too: only the standalone one is the inbox's.
    agents: [coord, worker, solo],
    ...extra
  });
  const added = await ok(await cc(u, "POST", "/accounts", { apiKey: key, label: "Work" }), 201);
  return { u, key, slotId: added.account.slotId as string, added, coord, worker, solo };
};

describe("accounts", () => {
  it("adds keys (validated by /v1/me), several per user, never returning one", async () => {
    const u = newUser("cc");
    const [k1, k2] = [newKey(), newKey()];
    const a = await ok(await cc(u, "POST", "/accounts", { apiKey: k1, label: "Personal" }), 201);
    const b = await ok(await cc(u, "POST", "/accounts", { apiKey: k2 }), 201);
    expect(a.account).toMatchObject({ label: "Personal", apiKeyName: expect.stringContaining("key-"), email: expect.stringMatching(/@cursor\.test$/), keyStorage: "encrypted" });
    expect(a.account.slotId).not.toBe(b.account.slotId);
    expect(a.account.slotId).toMatch(/^k[0-9a-f]{10}$/);

    const list = await cc(u, "GET", "/accounts");
    const text = await list.text();
    expect(JSON.parse(text).accounts.map((x: Json) => x.slotId)).toEqual([a.account.slotId, b.account.slotId]);
    for (const secret of [k1, k2]) {
      expect(text).not.toContain(secret);
      expect(JSON.stringify(a)).not.toContain(secret);
      expect(JSON.stringify(b)).not.toContain(secret);
    }
    // /v1/me was called with Basic base64(key:).
    const calls = (await fake.state(k1)).calls;
    expect(calls[0]).toMatchObject({ method: "GET", path: "/v1/me", authorization: `Basic ${btoa(`${k1}:`)}` });
  });

  it("deduplicates by key, updating the label", async () => {
    const u = newUser("cc");
    const key = newKey();
    const first = await ok(await cc(u, "POST", "/accounts", { apiKey: key }), 201);
    const again = await ok(await cc(u, "POST", "/accounts", { apiKey: ` ${key} `, label: "Renamed" }));
    expect(again).toMatchObject({ deduplicated: true, account: { slotId: first.account.slotId, label: "Renamed" } });
    expect((await ok(await cc(u, "GET", "/accounts"))).accounts).toHaveLength(1);
  });

  it("rejects a key Cursor refuses, and malformed input, storing nothing", async () => {
    const u = newUser("cc");
    const rejected = await ok(await cc(u, "POST", "/accounts", { apiKey: "cursor_bad_key_0001" }), 400);
    expect(rejected.error).toBe("invalid_api_key");
    expect(JSON.stringify(rejected)).not.toContain("cursor_bad_key_0001");
    for (const body of [{}, { apiKey: "short" }, { apiKey: "has space inside key" }, { apiKey: newKey(), label: "x".repeat(81) }]) {
      expect((await ok(await cc(u, "POST", "/accounts", body), 400)).error).toBe("bad_request");
    }
    expect((await cc(u, "POST", "/accounts")).status).toBe(400);
    expect((await ok(await cc(u, "GET", "/accounts"))).accounts).toEqual([]);
  });

  it("falls back to /v0/me when /v1/me returns 403 or 404", async () => {
    const u = newUser("cc");
    const key = newKey();
    await fake.fail(key, "/v1/me", 403);
    const added = await ok(await cc(u, "POST", "/accounts", { apiKey: key }), 201);
    expect(added.account.apiKeyName).toContain("key-");
    const meCalls = (await fake.state(key)).calls.filter((c) => c.path.endsWith("/me"));
    expect(meCalls.map((c) => c.path)).toEqual(["/v1/me", "/v0/me"]);
  });

  it("relays a Cursor outage while adding without creating a slot", async () => {
    const u = newUser("cc");
    const key = newKey();
    await fake.fail(key, "/v1/me", 500);
    expect((await ok(await cc(u, "POST", "/accounts", { apiKey: key }), 502)).error).toBe("upstream_error");
    expect((await ok(await cc(u, "GET", "/accounts"))).accounts).toEqual([]);
  });

  it("holds at most 16 keys", async () => {
    const u = newUser("cc");
    for (let i = 0; i < 16; i++) await ok(await cc(u, "POST", "/accounts", { apiKey: newKey() }), 201);
    expect((await ok(await cc(u, "POST", "/accounts", { apiKey: newKey() }), 409)).error).toBe("too_many_accounts");
    expect((await ok(await cc(u, "GET", "/accounts"))).accounts).toHaveLength(16);
  });

  it("seals keys at rest with AES-256-GCM", async () => {
    const { u, key } = await world();
    const rows = await runInDurableObject(stub(u), (_i, state) => state.storage.sql.exec("SELECT envelope, key_hash FROM slots").toArray());
    expect(rows).toHaveLength(1);
    const dump = JSON.stringify(rows);
    expect(dump).not.toContain(key);
    expect(JSON.parse(rows[0]!.envelope as string)).toMatchObject({ v: 1, alg: "aes-256-gcm" });
    // Nothing else in storage holds it either.
    const everything = await runInDurableObject(stub(u), (_i, state) =>
      JSON.stringify(["meta", "slots", "bots", "synced"].map((t) => state.storage.sql.exec(`SELECT * FROM ${t}`).toArray()))
    );
    expect(everything).not.toContain(key);
  });

  it("without a KEK (self-host) stores an explicit plaintext envelope, upgraded once a KEK exists", async () => {
    const u = newUser("cc");
    const key = newKey();
    const kek = env as unknown as { CURSOR_CLOUD_KEK?: string };
    // The DO's own env, as a self-host deployment without the secret would have it.
    const setKek = (value: string | undefined) =>
      runInDurableObject(stub(u), (instance) => {
        (instance as unknown as { env: { CURSOR_CLOUD_KEK?: string } }).env = { ...(instance as unknown as { env: object }).env, CURSOR_CLOUD_KEK: value };
      });
    const original = kek.CURSOR_CLOUD_KEK;
    await setKek(undefined);
    const added = await ok(await cc(u, "POST", "/accounts", { apiKey: key }), 201);
    expect(added.account.keyStorage).toBe("plaintext");
    const stored = async () => JSON.parse((await runInDurableObject(stub(u), (_i, s) => s.storage.sql.exec("SELECT envelope FROM slots").toArray()))[0]!.envelope as string);
    expect(await stored()).toEqual({ v: 1, alg: "plaintext", key });
    // Still works without the KEK…
    expect((await ok(await cc(u, "GET", `/agents/${added.account.slotId}/bc-solo/transcript`, undefined))).slotId).toBe(added.account.slotId);
    // …and the first use under a KEK seals it.
    await setKek(original);
    await ok(await cc(u, "POST", "/sync", {}));
    expect(await stored()).toMatchObject({ alg: "aes-256-gcm" });
    expect((await ok(await cc(u, "GET", "/accounts"))).accounts[0].keyStorage).toBe("encrypted");
  });

  it("a key sealed under a KEK that is gone is reported, not guessed at", async () => {
    const { u, slotId } = await world();
    await runInDurableObject(stub(u), (instance) => {
      const self = instance as unknown as { env: object };
      self.env = { ...self.env, CURSOR_CLOUD_KEK: undefined };
    });
    expect((await ok(await cc(u, "GET", `/agents/${slotId}/bc-solo/transcript`), 409)).error).toBe("key_needs_kek");
    const sync = await ok(await cc(u, "POST", "/sync", {}));
    expect(sync.results[0].error.code).toBe("key_needs_kek");
    expect((await ok(await cc(u, "GET", "/accounts"))).accounts[0].lastError).toContain("key_needs_kek");
  });

  it("removing a slot deletes its key and bots and tombstones everything it synced", async () => {
    const { u, key, slotId } = await world();
    await ok(await cc(u, "POST", "/bots", { slotId, name: "Helper" }), 201);
    const before = await registry(u);
    expect(live(before, "spaces").length).toBe(2);
    expect(live(before, "chats").length).toBe(3);
    expect(live(before, "bots").length).toBe(1);

    expect(await ok(await cc(u, "DELETE", `/accounts/${slotId}`))).toEqual({ removed: true, tombstonesPending: 0 });
    const after = await registry(u);
    for (const kind of ["spaces", "chats", "bots"]) expect(live(after, kind), kind).toEqual([]);
    expect(after.filter((r) => r.deleted).length).toBe(6);
    expect((await ok(await cc(u, "GET", "/accounts"))).accounts).toEqual([]);
    expect((await ok(await cc(u, "GET", "/bots"))).bots).toEqual([]);
    const left = await runInDurableObject(stub(u), (_i, s) => JSON.stringify(["slots", "bots", "synced"].map((t) => s.storage.sql.exec(`SELECT * FROM ${t}`).toArray())));
    expect(left).toBe("[[],[],[]]");
    expect(left).not.toContain(key);
    expect((await cc(u, "DELETE", `/accounts/${slotId}`)).status).toBe(404);
    // Its other accounts are untouched.
    expect((await cc(u, "GET", `/agents/${slotId}/bc-solo/transcript`)).status).toBe(404);
  });
});

describe("registry sync", () => {
  it("syncs projects as spaces, project agents and standalone agents as chats", async () => {
    const { u, slotId, added } = await world();
    expect(added.sync).toMatchObject({ slotId, projects: 1, agents: 3, bots: 0, upserted: 5, deleted: 0 });
    const rows = await registry(u);

    expect(row(rows, "spaces", `cursor-proj:${slotId}:p1`)!.fields).toMatchObject({
      name: "Launch",
      provider: "cursor-cloud",
      cursorAccountSlot: slotId,
      cursorAccountEmail: expect.stringMatching(/@cursor\.test$/),
      cursorProjectId: "p1",
      cursorCoordinatorAgentId: "bc-coord",
      cursorUrl: "https://cursor.com/projects/p1",
      cursorStatus: "ACTIVE",
      deviceId: `cursor-cloud:${slotId}`
    });
    expect(row(rows, "chats", `cursor-agent:${slotId}:bc-coord`)!.fields).toMatchObject({
      deviceId: `cursor-cloud:${slotId}`,
      spaceId: `cursor-proj:${slotId}:p1`,
      title: "Coordinator",
      cursorAgentId: "bc-coord",
      cursorRole: "coordinator",
      cursorStatus: "ACTIVE",
      cursorUrl: "https://cursor.com/agents/bc-coord",
      archived: false,
      roomGen: 2
    });
    expect(row(rows, "chats", `cursor-agent:${slotId}:bc-worker`)!.fields).toMatchObject({ spaceId: `cursor-proj:${slotId}:p1`, cursorRole: "worker", title: "Worker 1" });
    expect(row(rows, "spaces", `cursor-inbox:${slotId}`)!.fields).toMatchObject({ name: "Cursor Cloud (Work)", provider: "cursor-cloud", cursorAccountSlot: slotId });
    expect(row(rows, "chats", `cursor-agent:${slotId}:bc-solo`)!.fields).toMatchObject({ spaceId: `cursor-inbox:${slotId}`, cursorAgentId: "bc-solo" });
    // (Absent upstream = no field: a null write clears it in the registry.)
    expect(row(rows, "chats", `cursor-agent:${slotId}:bc-solo`)!.fields).not.toHaveProperty("cursorRole");
    // Every agent has exactly one chat.
    expect(live(rows, "chats")).toHaveLength(3);
    expect((await ok(await cc(u, "GET", "/accounts"))).accounts[0]).toMatchObject({ synced: { projects: 1, agents: 3, bots: 0 }, lastError: null });
  });

  it("follows pagination, pushes only what changed, and tombstones what disappeared", async () => {
    const { u, key, slotId } = await world({ pageSize: 1 });
    const again = await ok(await cc(u, "POST", "/sync", {}));
    expect(again.results[0]).toMatchObject({ projects: 1, agents: 3, upserted: 0, deleted: 0 });

    // Upstream: the worker is archived, the standalone agent is gone, a project appears.
    await fake.seed(key, {
      projectAgents: { p1: [makeAgent("bc-worker", { name: "Worker 1", status: "ARCHIVED" })], p2: [] },
      projects: [
        { id: "p1", name: "Launch", status: "ACTIVE", coordinatorAgentId: "bc-coord", url: "https://cursor.com/projects/p1", createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-02T00:00:00.000Z" },
        { id: "p2", name: "Second", status: "ACTIVE", createdAt: "2026-02-01T00:00:00.000Z", updatedAt: "2026-02-01T00:00:00.000Z", url: "https://cursor.com/projects/p2" }
      ],
      agents: [makeAgent("bc-coord", { name: "Coordinator" }), makeAgent("bc-worker", { name: "Worker 1", status: "ARCHIVED" })]
    });
    const changed = (await ok(await cc(u, "POST", "/sync", { slotId }))).results[0];
    // upserted: the archived worker + the new project; deleted: the solo chat and the (now empty) inbox space.
    expect(changed).toMatchObject({ projects: 2, agents: 2, upserted: 2, deleted: 2 });
    const rows = await registry(u);
    expect(row(rows, "chats", `cursor-agent:${slotId}:bc-worker`)!.fields).toMatchObject({ archived: true, cursorStatus: "ARCHIVED" });
    expect(row(rows, "spaces", `cursor-proj:${slotId}:p2`)!.fields).toMatchObject({ name: "Second" });
    expect(row(rows, "spaces", `cursor-proj:${slotId}:p2`)!.fields).not.toHaveProperty("cursorCoordinatorAgentId");
    expect(row(rows, "chats", `cursor-agent:${slotId}:bc-solo`)!.deleted).toBe(true);
    expect(row(rows, "spaces", `cursor-inbox:${slotId}`)!.deleted).toBe(true);
    const calls = (await fake.state(key)).calls.filter((c) => c.path === "/v1/agents" && c.query.cursor);
    expect(calls.length).toBeGreaterThan(0);
  });

  it("`force` re-pushes everything", async () => {
    const { u } = await world();
    const forced = (await ok(await cc(u, "POST", "/sync", { force: true }))).results[0];
    expect(forced.upserted).toBe(5);
  });

  it("a failing listing records the error and deletes nothing", async () => {
    const { u, key, slotId } = await world();
    await fake.fail(key, "/v1/agents", 500);
    const failed = (await ok(await cc(u, "POST", "/sync", { slotId }))).results[0];
    expect(failed.error).toMatchObject({ code: "upstream_error" });
    expect(live(await registry(u), "chats")).toHaveLength(3);
    expect((await ok(await cc(u, "GET", "/accounts"))).accounts[0].lastError).toContain("upstream_error");
    expect((await ok(await cc(u, "POST", "/sync", { slotId }))).results[0].error).toBeUndefined();
    expect((await ok(await cc(u, "GET", "/accounts"))).accounts[0].lastError).toBeNull();
  });

  it("keeps each account's rows apart and needs a slotId once there are two", async () => {
    const { u, slotId: first } = await world();
    const second = await ok(await cc(u, "POST", "/accounts", { apiKey: newKey() }), 201);
    const secondSlot = second.account.slotId as string;
    expect((await ok(await cc(u, "POST", "/agents", { prompt: "do it" }), 400)).error).toBe("slot_required");
    expect((await ok(await cc(u, "POST", "/bots", { name: "x" }), 400)).error).toBe("slot_required");
    expect((await cc(u, "POST", "/sync", { slotId: "knope000000" })).status).toBe(404);
    const created = await ok(await cc(u, "POST", "/agents", { slotId: secondSlot, prompt: "do it" }), 201);
    expect(created.chatId).toBe(`cursor-agent:${secondSlot}:${created.agent.id}`);
    const rows = await registry(u);
    expect(row(rows, "spaces", `cursor-inbox:${secondSlot}`)).toBeDefined();
    expect(live(rows, "chats").filter((r) => r.fields.cursorAccountSlot === first)).toHaveLength(3);
    // Removing one account leaves the other's rows.
    await ok(await cc(u, "DELETE", `/accounts/${first}`));
    expect(live(await registry(u), "chats").map((r) => r.fields.cursorAccountSlot)).toEqual([secondSlot]);
  });

  it("models and environments are cached per account", async () => {
    const { u, key, slotId } = await world();
    const models = await ok(await cc(u, "GET", "/models"));
    expect(models.slots).toHaveLength(1);
    expect(models.slots[0]).toMatchObject({ slotId, email: expect.any(String), items: [{ id: "composer-2", displayName: "Composer 2" }, { id: "grok-5", aliases: ["grok"] }] });
    await ok(await cc(u, "GET", "/models"));
    const count = async () => (await fake.state(key)).calls.filter((c) => c.path === "/v1/models").length;
    expect(await count()).toBe(1);
    await ok(await cc(u, "GET", `/models?slotId=${slotId}&refresh=1`));
    expect(await count()).toBe(2);
    expect((await ok(await cc(u, "GET", "/environments"))).slots[0].items).toEqual([{ id: "env-1", name: "default" }]);
    // A failed refresh serves the cache, marked stale.
    await fake.fail(key, "/v1/models", 500);
    const stale = await ok(await cc(u, "GET", "/models?refresh=1"));
    expect(stale.slots[0]).toMatchObject({ stale: true, error: { code: "upstream_error" } });
    expect(stale.slots[0].items).toHaveLength(2);
  });
});

describe("projects and agents", () => {
  it("creates a project (space + coordinator chat) and an agent (inbox chat)", async () => {
    const u = newUser("cc");
    const key = newKey();
    const { account } = await ok(await cc(u, "POST", "/accounts", { apiKey: key }), 201);
    const slotId = account.slotId as string;
    const project = await ok(await cc(u, "POST", "/projects", { name: "Brand new", prompt: { text: "start" } }), 201);
    expect(project).toMatchObject({ slotId, spaceId: `cursor-proj:${slotId}:${project.project.id}`, project: { name: "Brand new", status: "ACTIVE" }, run: { status: "RUNNING", active: true }, synced: true });
    const agent = await ok(await cc(u, "POST", "/agents", { slotId, prompt: "fix the build", model: { id: "composer-2" }, name: "Build fix" }), 201);
    expect(agent).toMatchObject({ chatId: `cursor-agent:${slotId}:${agent.agent.id}`, agent: { name: "Build fix" }, run: { status: "CREATING" } });

    const rows = await registry(u);
    expect(row(rows, "spaces", project.spaceId)!.fields).toMatchObject({ name: "Brand new", cursorStatus: "ACTIVE" });
    expect(row(rows, "chats", project.coordinatorChatId)!.fields).toMatchObject({ cursorRole: "coordinator", spaceId: project.spaceId });
    expect(row(rows, "chats", agent.chatId)!.fields).toMatchObject({ title: "Build fix", spaceId: `cursor-inbox:${slotId}` });
    expect(row(rows, "spaces", `cursor-inbox:${slotId}`)).toBeDefined();

    // String prompts become Cursor's {text}; the slot never goes upstream.
    const sent = (await fake.state(key)).calls.filter((c) => c.method === "POST" && (c.path === "/v1/agents" || c.path === "/v1/projects"));
    expect(sent.map((c) => c.body)).toEqual([{ name: "Brand new", prompt: { text: "start" } }, { prompt: { text: "fix the build" }, model: { id: "composer-2" }, name: "Build fix" }]);
    expect((await ok(await cc(u, "POST", "/agents", { slotId, prompt: "" }), 400)).error).toBe("bad_request");
  });

  it("serves a transcript: conversation, runs and status", async () => {
    const { u, slotId } = await world({
      conversation: { "bc-solo": [{ id: "b1", type: "user_message", text: "hi" }, { id: "b2", type: "assistant_message", text: "hello" }] },
      runs: { "bc-solo": [{ id: "run-1", agentId: "bc-solo", status: "FINISHED", result: "done" }] }
    });
    const t = await ok(await cc(u, "GET", `/agents/${slotId}/bc-solo/transcript`));
    expect(t).toEqual({
      slotId,
      agentId: "bc-solo",
      chatId: `cursor-agent:${slotId}:bc-solo`,
      status: "ACTIVE",
      messages: [{ id: "b1", role: "user", text: "hi" }, { id: "b2", role: "assistant", text: "hello" }],
      runs: [{ id: "run-1", agentId: "bc-solo", status: "FINISHED", active: false, result: "done" }]
    });
  });

  it("proxies the stream as normalized SSE, forwarding the resume cursor and never the key", async () => {
    const { u, key, slotId } = await world();
    const res = await cc(u, "GET", `/agents/${slotId}/bc-solo/stream?cursor=e1`);
    expect(res.status).toBe(200);
    expect(res.headers.get("content-type")).toBe("text/event-stream");
    const text = await res.text();
    expect(text).toContain('id: e2\nevent: assistant\ndata: {"type":"assistant","text":"Hello","cursor":"e2"}');
    expect(text).toContain("event: tool");
    expect(text).toContain("event: done");
    expect(text).not.toContain(key);
    const upstream = (await fake.state(key)).calls.find((c) => c.path === "/v1/agents/bc-solo/stream")!;
    expect(upstream).toMatchObject({ query: { cursor: "e1" }, lastEventId: "e1" });
    // Last-Event-ID works too.
    const viaHeader = await call("GET", `/cursor-cloud/org1/agents/${slotId}/bc-solo/stream`, userBearer(u), undefined, { "last-event-id": "e3" });
    expect(await viaHeader.text()).toContain("event: done");
    expect((await fake.state(key)).calls.filter((c) => c.path.endsWith("/stream")).at(-1)).toMatchObject({ query: { cursor: "e3" } });
    expect((await cc(u, "GET", `/agents/${slotId}/bc-solo/stream?cursor=`)).status).toBe(400);
  });

  it("sends, steers and cancels, keeping the chat row's status current", async () => {
    const { u, key, slotId } = await world();
    const sent = await ok(await cc(u, "POST", `/agents/${slotId}/bc-solo/send`, { text: "and also this", mode: "plan" }), 201);
    expect(sent).toMatchObject({ slotId, agentId: "bc-solo", run: { status: "RUNNING", active: true } });
    const runId = sent.run.id as string;
    let calls = (await fake.state(key)).calls;
    expect(calls.find((c) => c.method === "POST" && c.path === "/v1/agents/bc-solo/runs")!.body).toEqual({ prompt: { text: "and also this" }, mode: "plan" });

    // Steer defaults to the agent's latest run (the one just started).
    const steered = await ok(await cc(u, "POST", `/agents/${slotId}/bc-solo/steer`, { text: "use tabs" }));
    expect(steered).toEqual({ slotId, agentId: "bc-solo", runId, delivery: "steered" });
    calls = (await fake.state(key)).calls;
    expect(calls.find((c) => c.path.endsWith("/steer"))).toMatchObject({ path: `/v1/agents/bc-solo/runs/${runId}/steer`, body: { prompt: { text: "use tabs" } } });
    const explicit = await ok(await cc(u, "POST", `/agents/${slotId}/bc-solo/steer`, { prompt: { text: "x" }, runId: "run-77" }));
    expect(explicit.runId).toBe("run-77");

    const cancelled = await ok(await cc(u, "POST", `/agents/${slotId}/bc-solo/cancel`, {}));
    expect(cancelled).toEqual({ slotId, agentId: "bc-solo", runId, cancelled: true });
    // The fake idles an agent on cancel; the chat row follows.
    expect(row(await registry(u), "chats", `cursor-agent:${slotId}:bc-solo`)!.fields).toMatchObject({ cursorStatus: "IDLE" });

    expect((await ok(await cc(u, "POST", `/agents/${slotId}/bc-solo/send`, { text: " " }), 400)).error).toBe("bad_request");
    expect((await ok(await cc(u, "POST", `/agents/${slotId}/bc-solo/steer`, { text: "x", runId: "bad/id" }), 400)).error).toBe("bad_request");
    expect((await ok(await cc(u, "POST", `/agents/${slotId}/bc-missing/steer`, { text: "x" }), 404)).error).toBe("not_found");
  });

  it("relays upstream errors with Cursor's own status and a scrubbed message", async () => {
    const { u, key, slotId } = await world();
    await fake.fail(key, "/conversation", 404);
    const res = await ok(await cc(u, "GET", `/agents/${slotId}/bc-solo/transcript`), 404);
    expect(res.error).toBe("not_found");
    expect(JSON.stringify(res)).not.toContain(key);
    // A key Cursor revokes is a 403 about the key, never a 401 (which would read as "sign in to Zeron again").
    await fake.fail(key, "/v1/agents/bc-solo/runs", 401);
    const revoked = await cc(u, "POST", `/agents/${slotId}/bc-solo/send`, { text: "x" });
    expect(revoked.status).toBe(403);
    expect((await revoked.json()) as Json).toMatchObject({ error: "cursor_key_rejected" });
  });
});

describe("bots", () => {
  it("creates (get-or-create by name), lists and syncs a first-class bots row", async () => {
    const { u, slotId, key } = await world();
    const created = await ok(await cc(u, "POST", "/bots", { name: "Helper", description: "Triages issues" }), 201);
    const id = created.bot.botId as string;
    expect(created).toMatchObject({
      created: true,
      synced: true,
      bot: { id: `cursor-bot:${slotId}:${id}`, slotId, name: "Helper", description: "Triages issues", provider: "cursor-grokbot", status: "idle", accountEmail: expect.any(String) }
    });
    expect((await fake.state(key)).calls.find((c) => c.path === "/v0/grokbot/sessions")!.body).toEqual({ name: "Helper", description: "Triages issues" });

    const rows = await registry(u);
    expect(row(rows, "bots", `cursor-bot:${slotId}:${id}`)!.fields).toEqual({
      id: `cursor-bot:${slotId}:${id}`,
      kind: "bots",
      name: "Helper",
      description: "Triages issues",
      provider: "cursor-grokbot",
      deviceId: `cursor-cloud:${slotId}`,
      accountSlot: slotId,
      accountEmail: expect.stringMatching(/@cursor\.test$/),
      botSessionId: id,
      status: "idle",
      createdAt: expect.any(Number),
      updatedAt: expect.any(Number)
    });

    // Same name → same session, no second row.
    const again = await ok(await cc(u, "POST", "/bots", { name: "Helper" }));
    expect(again).toMatchObject({ created: false, bot: { botId: id } });
    const list = await ok(await cc(u, "GET", "/bots"));
    expect(list.bots.map((b: Json) => b.botId)).toEqual([id]);
    expect((await ok(await cc(u, "GET", "/bots?slotId=kffffffffff"))).bots).toEqual([]);
    expect(live(await registry(u), "bots")).toHaveLength(1);
    // The next full sync keeps it (bots are desired rows) and pushes nothing new.
    expect((await ok(await cc(u, "POST", "/sync", {}))).results[0]).toMatchObject({ bots: 1, upserted: 0, deleted: 0 });
    expect((await ok(await cc(u, "POST", "/bots", { name: "" }), 400)).error).toBe("bad_request");
  });

  it("sends, reads entries by cursor, tracks the turn in the row, and interrupts", async () => {
    const { u, slotId } = await world();
    const { bot } = await ok(await cc(u, "POST", "/bots", { name: "Echo" }), 201);
    const base = `/bots/${slotId}/${bot.botId}`;
    const status = async () => row(await registry(u), "bots", bot.id)!.fields.status;

    const sent = await ok(await cc(u, "POST", `${base}/send`, { text: "hello bot", messageId: "m-1" }), 202);
    expect(sent).toMatchObject({ slotId, botId: bot.botId, messageId: "m-1", delivery: "queued" });
    expect(await status()).toBe("running");

    const first = await ok(await cc(u, "GET", `${base}/entries`));
    expect(first.entries).toEqual([
      { seq: "1", updatedSeq: "1", kind: "message", role: "user", text: "hello bot", createdAt: expect.any(Number) },
      { seq: "2", updatedSeq: "2", kind: "message", role: "assistant", text: "echo: hello bot", createdAt: expect.any(Number) }
    ]);
    expect(first).toMatchObject({ cursor: "2", turn: { inFlight: true, state: "running" } });
    const next = await ok(await cc(u, "GET", `${base}/entries?afterUpdatedSeq=1&limit=5`));
    expect(next.entries.map((e: Json) => e.seq)).toEqual(["2"]);
    expect((await ok(await cc(u, "GET", `${base}/entries?afterUpdatedSeq=2`))).entries).toEqual([]);

    expect(await ok(await cc(u, "POST", `${base}/interrupt`, { reason: "stop" }))).toEqual({ slotId, botId: bot.botId, interrupted: true });
    const idle = await ok(await cc(u, "GET", `${base}/entries?afterUpdatedSeq=2`));
    expect(idle.turn).toMatchObject({ idle: true, state: "idle" });
    expect(await status()).toBe("idle");

    for (const bad of ["abc", "1.5", "99999999999999999999"]) {
      expect((await ok(await cc(u, "GET", `${base}/entries?afterUpdatedSeq=${bad}`), 400)).error).toBe("bad_request");
    }
    expect((await ok(await cc(u, "GET", `${base}/entries?limit=999`), 400)).error).toBe("bad_request");
    expect((await ok(await cc(u, "POST", `${base}/send`, { text: "" }), 400)).error).toBe("bad_request");
    // A bot this account never created is not reachable through it.
    expect((await ok(await cc(u, "GET", `/bots/${slotId}/12345/entries`), 404)).error).toBe("unknown_bot");
  });

  it("deletes locally and from the registry; `?remote=1` also deletes it upstream", async () => {
    const { u, key, slotId } = await world();
    const keep = (await ok(await cc(u, "POST", "/bots", { name: "Local only" }), 201)).bot;
    const drop = (await ok(await cc(u, "POST", "/bots", { name: "Everywhere" }), 201)).bot;

    expect(await ok(await cc(u, "DELETE", `/bots/${slotId}/${keep.botId}`))).toEqual({ removed: true, remote: false, tombstonePending: false });
    expect(row(await registry(u), "bots", keep.id)!.deleted).toBe(true);
    expect((await fake.state(key)).bots.map((b) => b.id)).toContain(keep.botId);
    expect((await ok(await cc(u, "GET", "/bots"))).bots.map((b: Json) => b.botId)).toEqual([drop.botId]);

    expect(await ok(await cc(u, "DELETE", `/bots/${slotId}/${drop.botId}?remote=1`))).toEqual({ removed: true, remote: true, tombstonePending: false });
    expect(row(await registry(u), "bots", drop.id)!.deleted).toBe(true);
    expect((await fake.state(key)).bots.map((b) => b.id)).not.toContain(drop.botId);
    expect((await ok(await cc(u, "GET", "/bots"))).bots).toEqual([]);
    expect((await ok(await cc(u, "DELETE", `/bots/${slotId}/${drop.botId}`), 404)).error).toBe("unknown_bot");
  });

  it("an upstream that already forgot the bot still lets `?remote=1` finish; other failures keep it", async () => {
    const { u, key, slotId } = await world();
    const { bot } = await ok(await cc(u, "POST", "/bots", { name: "Flaky" }), 201);
    await fake.fail(key, `/v0/grokbot/sessions/${bot.botId}`, 500);
    expect((await ok(await cc(u, "DELETE", `/bots/${slotId}/${bot.botId}?remote=1`), 502)).error).toBe("upstream_error");
    expect((await ok(await cc(u, "GET", "/bots"))).bots).toHaveLength(1);
    expect(row(await registry(u), "bots", bot.id)!.deleted).toBe(false);
    await fake.fail(key, `/v0/grokbot/sessions/${bot.botId}`, 404);
    expect((await ok(await cc(u, "DELETE", `/bots/${slotId}/${bot.botId}?remote=1`))).removed).toBe(true);
  });
});

describe("access", () => {
  it("is for the signed-in user in their own org only", async () => {
    const { u, slotId } = await world();
    expect((await call("GET", "/cursor-cloud/org1/accounts")).status).toBe(401);
    expect((await call("GET", "/cursor-cloud/org2/accounts", userBearer(u))).status).toBe(403);
    const other = newUser("cc");
    // Another user in the same org has their own, empty, account.
    expect((await ok(await cc(other, "GET", "/accounts"))).accounts).toEqual([]);
    expect((await cc(other, "GET", `/agents/${slotId}/bc-solo/transcript`)).status).toBe(404);
    expect((await cc(other, "POST", "/sync", {})).status).toBe(200);
    expect(live(await registry(other), "chats")).toEqual([]);
  });

  it("refuses a runner (a Cloud sandbox) everywhere, before the DO is reached", async () => {
    const { u, slotId } = await world();
    const runner = `Bearer runner:${u.userId}@org1:cloud-x`;
    for (const [method, path, body] of [
      ["GET", "/accounts"],
      ["POST", "/accounts", { apiKey: newKey() }],
      ["DELETE", `/accounts/${slotId}`],
      ["POST", "/sync", {}],
      ["GET", "/models"],
      ["POST", "/projects", { name: "x" }],
      ["POST", "/agents", { prompt: "x" }],
      ["GET", `/agents/${slotId}/bc-solo/transcript`],
      ["GET", `/agents/${slotId}/bc-solo/stream`],
      ["POST", `/agents/${slotId}/bc-solo/send`, { text: "x" }],
      ["GET", "/bots"],
      ["POST", "/bots", { name: "x" }],
      ["POST", `/bots/${slotId}/1/send`, { text: "x" }]
    ] as [string, string, unknown?][]) {
      const res = await cc(u, method, path, body, runner);
      expect(res.status, `${method} ${path}`).toBe(403);
      expect(JSON.stringify(await res.json())).toContain("runner tokens cannot use Cursor Cloud");
    }
    // Nothing happened: the account is intact.
    expect((await ok(await cc(u, "GET", "/accounts"))).accounts).toHaveLength(1);
  });

  it("a runner can neither write nor read bots rows in the registry", async () => {
    const { u, slotId } = await world();
    const { bot } = await ok(await cc(u, "POST", "/bots", { name: "Private" }), 201);
    const runner = `Bearer runner:${u.userId}@org1:cloud-x`;
    const hlc = encodeHlc(Date.now() + 10_000, 0, "cloud-x");
    const op = (kind: string, id: string, extra: Partial<Op>): Op => ({ kind, id, op: "upsert", hlc, ...extra });
    const pushed = await call("POST", "/registry/org1/push?device=cloud-x", runner, {
      batch: `b-${rand()}`,
      ops: [
        op("bots", "cursor-bot:forged:1", { set: { name: "forged", deviceId: "cloud-x", provider: "cursor-grokbot" } }),
        op("bots", bot.id, { set: { name: "renamed", deviceId: "cloud-x" } }),
        op("bots", bot.id, { op: "delete", set: undefined })
      ]
    });
    const result = (await pushed.json()) as { applied: number; rejected: { kind: string; error: string }[] };
    expect(result.applied).toBe(0);
    expect(result.rejected).toHaveLength(3);
    expect(result.rejected.every((r) => r.kind === "bots" && /not writable/.test(r.error))).toBe(true);

    const seen = ((await (await call("GET", "/registry/org1/rows", runner)).json()) as { rows: WireRow[] }).rows;
    expect(seen.filter((r) => r.kind === "bots")).toEqual([]);
    expect(live(seen, "chats").length).toBeGreaterThan(0); // the runner still sees hosted kinds
    // The user's view is untouched.
    expect(row(await registry(u), "bots", bot.id)!.fields).toMatchObject({ name: "Private", accountSlot: slotId });
  });

  it("answers 404/405 for unknown paths and methods", async () => {
    const { u } = await world();
    expect((await cc(u, "GET", "/nope")).status).toBe(404);
    expect((await cc(u, "PUT", "/accounts")).status).toBe(405);
    expect((await cc(u, "GET", "/sync")).status).toBe(405);
    expect((await cc(u, "GET", "/accounts/NOT-A-SLOT")).status).toBe(404);
  });
});
