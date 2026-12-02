/**
 * A fake Cursor API for the workerd tier (`https://cursor.test`, reached as
 * Miniflare's outbound service, so it runs in Node beside the tests). One
 * independent account per API key: any key starting `cursor_` is valid, one
 * starting `cursor_bad` answers 401. State is per key, so tests isolate by
 * minting a fresh key.
 *
 * Test controls (plain HTTP from the tests, no Authorization needed):
 *   GET  /__state?key=         call log (method, path, query, body, headers) + the account
 *   POST /__seed   {key, projects?, projectAgents?, agents?, conversation?, runs?, stream?, pageSize?}
 *   POST /__fail   {key, match, status, body?, times?}: fail the next calls whose path contains `match`
 */
import { Response, type Request } from "miniflare";
import { iso, makeAgent } from "./cursor-agent.ts";

type Json = Record<string, any>;

interface Account {
  email: string;
  projects: Json[];
  projectAgents: Record<string, Json[]>;
  agents: Json[];
  conversation: Record<string, Json[]>;
  runs: Record<string, Json[]>;
  stream: Record<string, string>;
  pageSize?: number;
  bots: Map<string, { id: string; name: string; createdAtMs: number; entries: Json[]; inFlight: boolean }>;
  seq: number;
  nextBot: number;
  calls: Json[];
  failures: { match: string; status: number; body?: Json; times: number }[];
}

const accounts = new Map<string, Account>();
const account = (key: string): Account => {
  let a = accounts.get(key);
  if (!a) {
    a = {
      email: `${key.replace(/[^a-z0-9]/gi, "").slice(-12).toLowerCase()}@cursor.test`,
      projects: [],
      projectAgents: {},
      agents: [],
      conversation: {},
      runs: {},
      stream: {},
      bots: new Map(),
      seq: 0,
      nextBot: 1000,
      calls: [],
      failures: []
    };
    accounts.set(key, a);
  }
  return a;
};

const reply = (status: number, body: unknown, headers: Record<string, string> = {}) =>
  new Response(typeof body === "string" ? body : JSON.stringify(body), {
    status,
    headers: { "content-type": typeof body === "string" ? "text/event-stream" : "application/json", ...headers }
  });

const page = (a: Account, items: Json[], query: URLSearchParams) => {
  const size = a.pageSize ?? 100;
  const start = Number(query.get("cursor") ?? "0") || 0;
  const slice = items.slice(start, start + size);
  return { items: slice, ...(start + size < items.length ? { nextCursor: String(start + size) } : {}) };
};



export const createCursorFake = () => async (request: Request): Promise<Response> => {
  const url = new URL(request.url);
  const path = url.pathname;
  const body: Json = request.method === "POST" ? await request.json().catch(() => ({})) : {};

  if (path === "/__state") {
    const a = account(url.searchParams.get("key") ?? "");
    return reply(200, { calls: a.calls, projects: a.projects, agents: a.agents, bots: [...a.bots.values()] });
  }
  if (path === "/__seed") {
    const { key, ...seed } = body;
    Object.assign(account(key), seed);
    return reply(200, { ok: true });
  }
  if (path === "/__fail") {
    account(body.key).failures.push({ match: body.match, status: body.status, body: body.body, times: body.times ?? 1 });
    return reply(200, { ok: true });
  }

  const auth = request.headers.get("authorization") ?? "";
  const key = auth.startsWith("Basic ") ? atob(auth.slice(6)).replace(/:$/, "") : "";
  if (!key.startsWith("cursor_") || key.startsWith("cursor_bad")) return reply(401, { error: "unauthorized", message: `Invalid API key ${key}` });
  const a = account(key);
  a.calls.push({
    method: request.method,
    path,
    query: Object.fromEntries(url.searchParams),
    body,
    lastEventId: request.headers.get("last-event-id"),
    authorization: auth
  });
  const failing = a.failures.find((f) => path.includes(f.match) && f.times > 0);
  if (failing) {
    failing.times -= 1;
    return reply(failing.status, failing.body ?? { error: "boom", message: `failure with ${key}` });
  }

  const m = (re: RegExp) => path.match(re);
  const method = request.method;

  if (method === "GET" && (path === "/v1/me" || path === "/v0/me")) {
    return reply(200, { apiKeyName: `key-${key.slice(-6)}`, userEmail: a.email, createdAt: iso(1_690_000_000_000) });
  }
  if (method === "GET" && path === "/v1/models") {
    return reply(200, { items: [{ id: "composer-2", displayName: "Composer 2" }, { id: "grok-5", displayName: "Grok 5", aliases: ["grok"] }] });
  }
  if (method === "GET" && path === "/v1/environments") return reply(200, { items: [{ id: "env-1", name: "default" }] });

  if (method === "GET" && path === "/v1/projects") {
    const include = url.searchParams.get("includeArchived") === "true";
    return reply(200, page(a, a.projects.filter((p) => include || p.status !== "ARCHIVED"), url.searchParams));
  }
  let g: RegExpMatchArray | null;
  if (method === "GET" && (g = m(/^\/v1\/projects\/([^/]+)\/agents$/))) {
    return reply(200, page(a, a.projectAgents[g[1]!] ?? [], url.searchParams));
  }
  if (method === "POST" && path === "/v1/projects") {
    const id = `proj-${++a.seq}`;
    const coordinator = makeAgent(`coord-${id}`, { name: "Coordinator" });
    const project = { id, name: body.name ?? "New project", status: "ACTIVE", coordinatorAgentId: coordinator.id, createdAt: iso(Date.now()), updatedAt: iso(Date.now()), url: `https://cursor.com/projects/${id}` };
    a.projects.push(project);
    a.projectAgents[id] = [];
    a.agents.push(coordinator);
    return reply(201, { project, run: { id: `run-${id}`, agentId: coordinator.id, status: "RUNNING", createdAt: iso(Date.now()), updatedAt: iso(Date.now()) } });
  }

  if (method === "GET" && path === "/v1/agents") {
    const include = url.searchParams.get("includeArchived") === "true";
    return reply(200, page(a, a.agents.filter((x) => include || x.status !== "ARCHIVED"), url.searchParams));
  }
  if (method === "POST" && path === "/v1/agents") {
    const id = `bc-${++a.seq}`;
    const agent = makeAgent(id, { name: body.name, latestRunId: `run-${id}` });
    if (!body.name) delete agent.name;
    a.agents.push(agent);
    return reply(201, { agent, run: { id: `run-${id}`, agentId: id, status: "CREATING", createdAt: iso(Date.now()), updatedAt: iso(Date.now()) } });
  }
  if (method === "GET" && (g = m(/^\/v1\/agents\/([^/]+)$/))) {
    const agent = a.agents.find((x) => x.id === g![1]) ?? Object.values(a.projectAgents).flat().find((x) => x.id === g![1]);
    return agent ? reply(200, agent) : reply(404, { error: "not_found", message: "Agent not found" });
  }
  if (method === "GET" && (g = m(/^\/v0\/agents\/([^/]+)\/conversation$/))) {
    return reply(200, { id: g[1], messages: a.conversation[g[1]!] ?? [] });
  }
  if (method === "GET" && (g = m(/^\/v1\/agents\/([^/]+)\/runs$/))) return reply(200, { items: a.runs[g[1]!] ?? [] });
  if (method === "POST" && (g = m(/^\/v1\/agents\/([^/]+)\/runs$/))) {
    const run = { id: `run-${++a.seq}`, agentId: g[1], status: "RUNNING", createdAt: iso(Date.now()), updatedAt: iso(Date.now()) };
    const agent = a.agents.find((x) => x.id === g![1]);
    if (agent) Object.assign(agent, { latestRunId: run.id, updatedAt: iso(Date.now()) });
    return reply(201, { run });
  }
  if (method === "POST" && (g = m(/^\/v1\/agents\/([^/]+)\/runs\/([^/]+)\/steer$/))) return reply(200, { delivery: "steered", runId: g[2] });
  if (method === "POST" && (g = m(/^\/v1\/agents\/([^/]+)\/runs\/([^/]+)\/cancel$/))) {
    const agent = a.agents.find((x) => x.id === g![1]);
    if (agent) agent.status = "IDLE";
    return reply(200, { id: g[2] });
  }
  if (method === "GET" && (g = m(/^\/v1\/agents\/([^/]+)\/stream$/))) {
    const text =
      a.stream[g[1]!] ??
      [
        `id: e1\nevent: status\ndata: ${JSON.stringify({ agentId: g[1], status: "RUNNING" })}\n\n`,
        `id: e2\nevent: assistant\ndata: ${JSON.stringify({ text: "Hello" })}\n\n`,
        `id: e3\nevent: tool_call\ndata: ${JSON.stringify({ callId: "c1", name: "read_file", status: "completed", args: { path: "a" } })}\n\n`,
        `id: e4\nevent: done\ndata: {}\n\n`
      ].join("");
    return reply(200, text);
  }

  // ── grokbot ──
  if (method === "POST" && path === "/v0/grokbot/sessions") {
    let bot = [...a.bots.values()].find((b) => b.name === body.name);
    if (!bot) {
      const id = String(a.nextBot++);
      bot = { id, name: body.name, createdAtMs: Date.now(), entries: [], inFlight: false };
      a.bots.set(id, bot);
    }
    return reply(200, { id: bot.id, name: bot.name, createdAtMs: bot.createdAtMs, latestUpdatedSeq: String(bot.entries.length) });
  }
  if ((g = m(/^\/v0\/grokbot\/sessions\/(\d+)(?:\/(messages|entries|interrupt))?$/))) {
    const bot = a.bots.get(g[1]!);
    if (!bot) return reply(404, { error: "Session not found" });
    if (method === "POST" && g[2] === "messages") {
      const n = bot.entries.length;
      const now = Date.now();
      bot.entries.push({ seq: String(n + 1), updatedSeq: String(n + 1), kind: "message", role: "user", text: body.text, createdAtMs: now });
      bot.entries.push({ seq: String(n + 2), updatedSeq: String(n + 2), kind: "message", role: "assistant", text: `echo: ${body.text}`, createdAtMs: now });
      bot.inFlight = true;
      return reply(200, { messageId: body.messageId ?? `m${n}`, delivery: "queued", workflowId: "wf" });
    }
    if (method === "GET" && g[2] === "entries") {
      const after = BigInt(url.searchParams.get("afterUpdatedSeq") ?? "-1");
      const entries = bot.entries.filter((e) => BigInt(e.updatedSeq) > after);
      return reply(200, {
        entries,
        latestUpdatedSeq: String(entries.at(-1)?.updatedSeq ?? after),
        turn: { idle: !bot.inFlight, inFlight: bot.inFlight, queued: 0 }
      });
    }
    if (method === "POST" && g[2] === "interrupt") {
      bot.inFlight = false;
      return reply(200, { interrupted: true });
    }
    if (method === "DELETE" && g[2] === undefined) {
      a.bots.delete(bot.id);
      return reply(200, { deleted: true });
    }
  }
  return reply(404, { error: "not_found", message: `fake has no ${method} ${path}` });
};
