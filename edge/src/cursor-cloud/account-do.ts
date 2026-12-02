/**
 * CursorCloudAccount — one user's Cursor Cloud (`cursorcloud1/{orgId}/{userId}`).
 *
 * Holds up to 16 Cursor API keys ("slots"), talks to `api.cursor.com` with
 * them (client.ts), and mirrors what lives there into the user's
 * RegistryRoom (`reg1/{orgId}/{userId}`) so every Zeron client sees it with
 * the rest of their sidebar: /v1 Projects as `spaces`, /v1 Agents as `chats`,
 * /v0/grokbot Bots as first-class `bots` rows (rows.ts).
 *
 * Standalone by design: SQLite storage plus REGISTRY_ROOMS, nothing from the
 * Cloud device (no VAULT, no workflows), so it runs on wrangler.selfhost.jsonc
 * as well as wrangler.jsonc.
 *
 * Keys are sealed at rest (secret-box.ts) and never leave this object except
 * in an upstream `Authorization` header: no response, log line or error
 * carries one.
 *
 * Reached only through routes.ts, which forwards the verified caller's user
 * and org as headers; this DO trusts them (as every DO here) but pins its
 * first caller and refuses any other identity afterwards.
 */
import { DurableObject } from "cloudflare:workers";
import { AUTH_ORG_HEADER, AUTH_USER_HEADER, type Env } from "../env";
import { encodeHlc, validateOp, type Op } from "../registry-core";
import { CursorApiError, CursorClient } from "./client";
import {
  itemsOf,
  nextCursorOf,
  normalizeAgent,
  normalizeBotEntries,
  normalizeBotSession,
  normalizeConversation,
  normalizeEnvironments,
  normalizeMe,
  normalizeModels,
  normalizeProject,
  normalizeRuns,
  normalizeStreamFrame,
  encodeStreamFrame,
  runOf,
  SseParser,
  type CursorAgent,
  type CursorProject
} from "./normalize";
import { AGENT_ID_RE, SLOT_RE, matchRoute, type Route } from "./paths";
import {
  agentChatId,
  agentChatRow,
  botRow,
  botRowId,
  inboxSpaceId,
  inboxSpaceRow,
  projectSpaceId,
  projectSpaceRow,
  stableJson,
  type ChatRowOptions,
  type DesiredRow,
  type Fields,
  type SlotInfo
} from "./rows";
import { EnvelopeError, KekError, envelopeAlg, importKek, keyedHash, openKey, sealKey, type Kek } from "./secret-box";

/** The registry `device` this object writes as (and the HLC suffix). */
const REGISTRY_WRITER = "cursor-cloud";
export const MAX_SLOTS = 16;
const MAX_BOTS_PER_SLOT = 200;
const MAX_BODY_BYTES = 256 * 1024;
const MODELS_TTL_MS = 10 * 60_000;
const PUSH_BATCH = 100;
const LIST_PAGE = 100;
const MAX_AGENT_PAGES = 10;
const MAX_PROJECTS = 200;
const SYNC_CONCURRENCY = 4;
const API_KEY_RE = /^[\x21-\x7e]{8,512}$/;

interface SlotRow {
  slot_id: string;
  key_hash: string;
  envelope: string;
  email: string | null;
  api_key_name: string | null;
  label: string | null;
  created_at: number;
  last_sync_at: number | null;
  last_error: string | null;
  models: string | null;
  models_at: number | null;
  environments: string | null;
  environments_at: number | null;
}

interface BotDbRow {
  slot_id: string;
  session_id: string;
  name: string;
  description: string | null;
  status: string;
  created_at: number;
  updated_at: number;
}

export interface SyncResult {
  slotId: string;
  projects: number;
  agents: number;
  bots: number;
  upserted: number;
  deleted: number;
  error?: { code: string; message: string };
}

const json = (value: unknown, status = 200): Response =>
  new Response(JSON.stringify(value), { status, headers: { "content-type": "application/json" } });
const bad = (code: string, message: string, status = 400): CursorApiError => new CursorApiError(status, code, message);
const isObject = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

const mapLimit = async <T, R>(items: readonly T[], limit: number, fn: (item: T) => Promise<R>): Promise<R[]> => {
  const out: R[] = new Array(items.length);
  let next = 0;
  const worker = async () => {
    for (;;) {
      const i = next++;
      if (i >= items.length) return;
      out[i] = await fn(items[i]!);
    }
  };
  await Promise.all(Array.from({ length: Math.min(limit, items.length) }, worker));
  return out;
};

/** Every page of a cursor-paginated list. */
const collect = async <T>(
  page: (cursor?: string) => Promise<unknown>,
  normalize: (raw: unknown) => T | undefined,
  maxPages: number
): Promise<T[]> => {
  const out: T[] = [];
  let cursor: string | undefined;
  for (let i = 0; i < maxPages; i++) {
    const raw = await page(cursor);
    for (const item of itemsOf(raw)) {
      const n = normalize(item);
      if (n) out.push(n);
    }
    cursor = nextCursorOf(raw);
    if (!cursor) break;
  }
  return out;
};

export class CursorCloudAccount extends DurableObject<Env> {
  private ids: { orgId: string; userId: string } | undefined;
  private pepper: Uint8Array | undefined;
  private lastHlcMs = 0;
  private hlcCounter = 0;
  private readonly syncing = new Map<string, Promise<SyncResult>>();

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    void ctx.blockConcurrencyWhile(async () => {
      const sql = ctx.storage.sql;
      sql.exec("CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL)");
      sql.exec(`CREATE TABLE IF NOT EXISTS slots (
        slot_id TEXT PRIMARY KEY, key_hash TEXT NOT NULL UNIQUE, envelope TEXT NOT NULL,
        email TEXT, api_key_name TEXT, label TEXT, created_at INTEGER NOT NULL,
        last_sync_at INTEGER, last_error TEXT,
        models TEXT, models_at INTEGER, environments TEXT, environments_at INTEGER)`);
      sql.exec(`CREATE TABLE IF NOT EXISTS bots (
        slot_id TEXT NOT NULL, session_id TEXT NOT NULL, name TEXT NOT NULL, description TEXT,
        status TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
        PRIMARY KEY (slot_id, session_id))`);
      // What this object has put in the registry: the last fields it pushed
      // (so unchanged rows are not pushed again, and a user's own edits are
      // not stomped on every sync) and rows whose tombstone is still owed.
      sql.exec(`CREATE TABLE IF NOT EXISTS synced (
        kind TEXT NOT NULL, id TEXT NOT NULL, slot_id TEXT NOT NULL, fields TEXT NOT NULL,
        pending_delete INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (kind, id))`);
      const meta = (k: string) => sql.exec("SELECT v FROM meta WHERE k = ?", k).toArray()[0]?.v as string | undefined;
      const orgId = meta("orgId");
      const userId = meta("userId");
      if (orgId && userId) this.ids = { orgId, userId };
      const pepper = meta("pepper");
      if (pepper) this.pepper = Uint8Array.from(atob(pepper), (c) => c.charCodeAt(0));
    });
  }

  // ── HTTP surface ─────────────────────────────────────────────────────────

  async fetch(request: Request): Promise<Response> {
    try {
      const denied = this.bind(request);
      if (denied) return denied;
      const url = new URL(request.url);
      const route = matchRoute(request.method, url.pathname.split("/").filter(Boolean));
      if (route === undefined) return json({ error: "not_found", message: "Not found." }, 404);
      if (route === "method") return json({ error: "method_not_allowed", message: "Method not allowed." }, 405);
      return await this.dispatch(route, request, url);
    } catch (e) {
      return this.failure(e);
    }
  }

  private failure(e: unknown): Response {
    if (e instanceof CursorApiError) return json({ error: e.code, message: e.message }, e.status);
    if (e instanceof KekError) return json({ error: "kek_invalid", message: e.message }, 500);
    // Name only: nothing here may carry user data.
    console.warn("cursor-cloud: unexpected error", e instanceof Error ? e.name : typeof e);
    return json({ error: "internal", message: "Something went wrong." }, 500);
  }

  /** Pin the first caller; refuse anyone else. */
  private bind(request: Request): Response | undefined {
    const userId = request.headers.get(AUTH_USER_HEADER);
    const orgId = request.headers.get(AUTH_ORG_HEADER);
    if (!userId || !orgId) return json({ error: "unauthenticated" }, 401);
    if (this.ids) {
      return this.ids.userId === userId && this.ids.orgId === orgId ? undefined : json({ error: "forbidden" }, 403);
    }
    const pepper = crypto.getRandomValues(new Uint8Array(32));
    const sql = this.ctx.storage.sql;
    sql.exec("INSERT OR REPLACE INTO meta (k, v) VALUES ('orgId', ?), ('userId', ?), ('pepper', ?)", orgId, userId, btoa(String.fromCharCode(...pepper)));
    this.ids = { orgId, userId };
    this.pepper = pepper;
    return undefined;
  }

  private async dispatch(route: Route, request: Request, url: URL): Promise<Response> {
    switch (route.name) {
      case "accounts.list":
        return json({ maxAccounts: MAX_SLOTS, accounts: this.slots().map((s) => this.accountView(s)) });
      case "accounts.add":
        return this.addAccount(await readObject(request, true));
      case "accounts.remove":
        return this.removeAccount(route.slotId);
      case "sync":
        return this.syncRoute(await readObject(request, false));
      case "models":
        return this.catalog("models", url);
      case "environments":
        return this.catalog("environments", url);
      case "projects.create":
        return this.createProject(await readObject(request, true));
      case "agents.create":
        return this.createAgent(await readObject(request, true));
      case "agents.transcript":
        return this.transcript(route.slotId, route.agentId);
      case "agents.stream":
        return this.stream(route.slotId, route.agentId, url, request);
      case "agents.send":
        return this.sendToAgent(route.slotId, route.agentId, await readObject(request, true));
      case "agents.steer":
        return this.steerAgent(route.slotId, route.agentId, await readObject(request, true));
      case "agents.cancel":
        return this.cancelAgent(route.slotId, route.agentId, await readObject(request, false));
      case "bots.list":
        return this.listBots(url);
      case "bots.create":
        return this.createBot(await readObject(request, true));
      case "bots.remove":
        return this.removeBot(route.slotId, route.botId, url.searchParams.get("remote") === "1");
      case "bots.entries":
        return this.botEntries(route.slotId, route.botId, url);
      case "bots.send":
        return this.sendToBot(route.slotId, route.botId, await readObject(request, true));
      case "bots.interrupt":
        return this.interruptBot(route.slotId, route.botId, await readObject(request, false));
    }
  }

  // ── storage helpers ──────────────────────────────────────────────────────

  private get sql(): SqlStorage {
    return this.ctx.storage.sql;
  }

  private slots(): SlotRow[] {
    return this.sql.exec("SELECT * FROM slots ORDER BY created_at, slot_id").toArray() as unknown as SlotRow[];
  }

  private slot(slotId: string): SlotRow | undefined {
    return this.sql.exec("SELECT * FROM slots WHERE slot_id = ?", slotId).toArray()[0] as unknown as SlotRow | undefined;
  }

  private requireSlot(slotId: string): SlotRow {
    const slot = this.slot(slotId);
    if (!slot) throw bad("unknown_account", "No such Cursor account.", 404);
    return slot;
  }

  /** The slot a request names, or the only one there is. */
  private resolveSlot(slotId: unknown): SlotRow {
    if (slotId !== undefined && slotId !== null && slotId !== "") {
      if (typeof slotId !== "string" || !SLOT_RE.test(slotId)) throw bad("bad_request", "Invalid slotId.");
      return this.requireSlot(slotId);
    }
    const all = this.slots();
    if (all.length === 0) throw bad("no_account", "Add a Cursor API key first.", 409);
    if (all.length > 1) throw bad("slot_required", "Several Cursor accounts: pass slotId.");
    return all[0]!;
  }

  private info(slot: SlotRow): SlotInfo {
    return {
      slotId: slot.slot_id,
      ...(slot.email ? { email: slot.email } : {}),
      ...(slot.label ? { label: slot.label } : {}),
      createdAt: slot.created_at
    };
  }

  private aad(slotId: string): string {
    return `cursorcloud1|${this.ids?.orgId}|${this.ids?.userId}|${slotId}`;
  }

  private async kek(): Promise<Kek | undefined> {
    return importKek(this.env.CURSOR_CLOUD_KEK);
  }

  /** A client for a slot's key (opened, and upgraded to the KEK if one has since been set). */
  private async clientFor(slot: SlotRow): Promise<CursorClient> {
    const kek = await this.kek();
    let apiKey: string;
    try {
      apiKey = await openKey(slot.envelope, kek, this.aad(slot.slot_id));
    } catch (e) {
      if (e instanceof EnvelopeError) {
        throw bad(e.code === "needs_kek" ? "key_needs_kek" : e.code === "kek_mismatch" ? "key_kek_mismatch" : "key_unreadable", e.message, 409);
      }
      throw e;
    }
    if (kek && envelopeAlg(slot.envelope) === "plaintext") {
      this.sql.exec("UPDATE slots SET envelope = ? WHERE slot_id = ?", await sealKey(apiKey, kek, this.aad(slot.slot_id)), slot.slot_id);
    }
    return new CursorClient({ apiKey, baseUrl: this.env.CURSOR_API_BASE_URL });
  }

  private async clientForId(slotId: string): Promise<{ slot: SlotRow; client: CursorClient }> {
    const slot = this.requireSlot(slotId);
    return { slot, client: await this.clientFor(slot) };
  }

  private accountView(slot: SlotRow) {
    const counts = this.sql
      .exec(
        `SELECT SUM(kind = 'spaces' AND id LIKE 'cursor-proj:%') AS projects, SUM(kind = 'chats') AS agents, SUM(kind = 'bots') AS bots
         FROM synced WHERE slot_id = ? AND pending_delete = 0`,
        slot.slot_id
      )
      .toArray()[0] as { projects: number | null; agents: number | null; bots: number | null } | undefined;
    return {
      slotId: slot.slot_id,
      label: slot.label,
      email: slot.email,
      apiKeyName: slot.api_key_name,
      createdAt: slot.created_at,
      lastSyncAt: slot.last_sync_at,
      lastError: slot.last_error,
      keyStorage: envelopeAlg(slot.envelope) === "aes-256-gcm" ? "encrypted" : "plaintext",
      synced: { projects: counts?.projects ?? 0, agents: counts?.agents ?? 0, bots: counts?.bots ?? 0 }
    };
  }

  // ── accounts ─────────────────────────────────────────────────────────────

  private async addAccount(body: Record<string, unknown>): Promise<Response> {
    const apiKey = typeof body.apiKey === "string" ? body.apiKey.trim() : "";
    if (!API_KEY_RE.test(apiKey)) throw bad("bad_request", "apiKey must be a Cursor API key.");
    const label = parseLabel(body.label);
    const kek = await this.kek();
    const hash = await keyedHash(this.pepper!, apiKey);

    const existing = (): SlotRow | undefined => this.sql.exec("SELECT * FROM slots WHERE key_hash = ?", hash).toArray()[0] as unknown as SlotRow | undefined;
    const dedupe = (slot: SlotRow): Response => {
      if (label !== undefined) this.sql.exec("UPDATE slots SET label = ? WHERE slot_id = ?", label || null, slot.slot_id);
      return json({ account: this.accountView(this.requireSlot(slot.slot_id)), deduplicated: true });
    };
    const already = existing();
    if (already) return dedupe(already);
    if (this.slots().length >= MAX_SLOTS) throw bad("too_many_accounts", `At most ${MAX_SLOTS} Cursor accounts.`, 409);

    // The key must work: GET /v1/me (with /v0/me fallback), which also names its owner.
    const client = new CursorClient({ apiKey, baseUrl: this.env.CURSOR_API_BASE_URL });
    let identity;
    try {
      identity = normalizeMe(await client.me());
    } catch (e) {
      if (e instanceof CursorApiError && e.code === "cursor_key_rejected") throw bad("invalid_api_key", "Cursor rejected this API key.");
      throw e;
    }
    if (!identity) throw bad("upstream_invalid", "Cursor did not say who this key belongs to.", 502);

    // Re-check after the network round trip: a concurrent add of the same key.
    const raced = existing();
    if (raced) return dedupe(raced);
    if (this.slots().length >= MAX_SLOTS) throw bad("too_many_accounts", `At most ${MAX_SLOTS} Cursor accounts.`, 409);

    const slotId = `k${[...crypto.getRandomValues(new Uint8Array(5))].map((b) => b.toString(16).padStart(2, "0")).join("")}`;
    const envelope = await sealKey(apiKey, kek, this.aad(slotId));
    this.sql.exec(
      "INSERT INTO slots (slot_id, key_hash, envelope, email, api_key_name, label, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
      slotId,
      hash,
      envelope,
      identity.email ?? null,
      identity.apiKeyName,
      label || null,
      Date.now()
    );
    const sync = await this.syncSlot(slotId, true);
    return json({ account: this.accountView(this.requireSlot(slotId)), deduplicated: false, sync }, 201);
  }

  private async removeAccount(slotId: string): Promise<Response> {
    this.requireSlot(slotId);
    // Key and bots go first and unconditionally; the registry rows follow
    // (and are retried by the next sync if the registry is unreachable).
    this.sql.exec("DELETE FROM bots WHERE slot_id = ?", slotId);
    this.sql.exec("DELETE FROM slots WHERE slot_id = ?", slotId);
    this.sql.exec("UPDATE synced SET pending_delete = 1 WHERE slot_id = ?", slotId);
    const pending = await this.flushPending();
    return json({ removed: true, tombstonesPending: pending });
  }

  // ── sync ─────────────────────────────────────────────────────────────────

  private async syncRoute(body: Record<string, unknown>): Promise<Response> {
    const force = body.force === true;
    const targets = body.slotId === undefined ? this.slots() : [this.resolveSlot(body.slotId)];
    await this.flushPending();
    const results: SyncResult[] = [];
    for (const slot of targets) results.push(await this.syncSlot(slot.slot_id, force));
    return json({ results });
  }

  /** Sync one slot (concurrent callers share one run). Never throws: errors land in the result and `last_error`. */
  private syncSlot(slotId: string, force: boolean): Promise<SyncResult> {
    const running = this.syncing.get(slotId);
    if (running) return running;
    const run = this.doSync(slotId, force).finally(() => this.syncing.delete(slotId));
    this.syncing.set(slotId, run);
    return run;
  }

  private async doSync(slotId: string, force: boolean): Promise<SyncResult> {
    const result: SyncResult = { slotId, projects: 0, agents: 0, bots: 0, upserted: 0, deleted: 0 };
    try {
      const slot = this.requireSlot(slotId);
      const client = await this.clientFor(slot);
      const info = this.info(slot);
      const projects = await collect((cursor) => client.listProjects({ cursor, limit: LIST_PAGE, includeArchived: true }), normalizeProject, 5);
      const agents = await collect((cursor) => client.listAgents({ cursor, limit: LIST_PAGE, includeArchived: true }), normalizeAgent, MAX_AGENT_PAGES);
      const known = new Map(agents.map((a) => [a.id, a]));
      const claimed = new Set<string>();
      const desired: DesiredRow[] = [];

      const perProject = await mapLimit(projects.slice(0, MAX_PROJECTS), SYNC_CONCURRENCY, async (project) => {
        const workers = await collect((cursor) => client.listProjectAgents(project.id, { cursor, limit: LIST_PAGE }), normalizeAgent, 5);
        const coordinator = await this.coordinatorOf(client, project, known);
        return { project, workers, coordinator };
      });
      for (const { project, workers, coordinator } of perProject) {
        desired.push(projectSpaceRow(info, project));
        const spaceId = projectSpaceId(slotId, project.id);
        if (coordinator) {
          claimed.add(coordinator.id);
          desired.push(agentChatRow(info, coordinator, { spaceId, role: "coordinator", projectId: project.id, fallbackTitle: project.name }));
        }
        for (const worker of workers) {
          if (claimed.has(worker.id)) continue;
          claimed.add(worker.id);
          desired.push(agentChatRow(info, worker, { spaceId, role: "worker", projectId: project.id }));
        }
      }
      const standalone = agents.filter((a) => !claimed.has(a.id));
      if (standalone.length > 0) {
        desired.push(inboxSpaceRow(info));
        for (const agent of standalone) desired.push(agentChatRow(info, agent, { spaceId: inboxSpaceId(slotId) }));
      }
      const bots = this.botsOf(slotId);
      for (const bot of bots) desired.push(botRow(info, this.botInfo(bot)));

      // Only a listing that completed may delete: a failed page throws above.
      const { upserted, deleted } = await this.reconcile(slotId, desired, { force, deleteMissing: projects.length <= MAX_PROJECTS });
      Object.assign(result, { projects: projects.length, agents: agents.length, bots: bots.length, upserted, deleted });
      this.sql.exec("UPDATE slots SET last_sync_at = ?, last_error = NULL WHERE slot_id = ?", Date.now(), slotId);
    } catch (e) {
      const error = e instanceof CursorApiError ? { code: e.code, message: e.message } : e instanceof KekError ? { code: "kek_invalid", message: e.message } : { code: "sync_failed", message: "Sync failed." };
      if (!(e instanceof CursorApiError) && !(e instanceof KekError)) console.warn("cursor-cloud: sync failed", e instanceof Error ? e.name : typeof e);
      result.error = error;
      this.sql.exec("UPDATE slots SET last_error = ? WHERE slot_id = ?", `${error.code}: ${error.message}`.slice(0, 300), slotId);
    }
    return result;
  }

  /** A project's coordinator as an agent: from the list, by id, or a stand-in. */
  private async coordinatorOf(client: CursorClient, project: CursorProject, known: Map<string, CursorAgent>): Promise<CursorAgent | undefined> {
    const id = project.coordinatorAgentId;
    if (!id) return undefined;
    const listed = known.get(id);
    if (listed) return listed;
    try {
      const fetched = normalizeAgent(await client.getAgent(id));
      if (fetched) return fetched;
    } catch (e) {
      if (!(e instanceof CursorApiError)) throw e;
    }
    return { id, status: project.status === "ARCHIVED" ? "ARCHIVED" : "ACTIVE", repos: [], createdAt: project.createdAt, updatedAt: project.updatedAt };
  }

  private nextHlc(): string {
    const now = Date.now();
    if (now > this.lastHlcMs) {
      this.lastHlcMs = now;
      this.hlcCounter = 0;
    } else {
      this.hlcCounter += 1;
    }
    return encodeHlc(this.lastHlcMs, this.hlcCounter, REGISTRY_WRITER);
  }

  /** Push one batch of ops to the user's registry room. Throws unless the whole batch applied. */
  private async pushOps(ops: Op[]): Promise<void> {
    const { orgId, userId } = this.ids!;
    const room = this.env.REGISTRY_ROOMS.get(this.env.REGISTRY_ROOMS.idFromName(`reg1/${orgId}/${userId}`));
    let res: Response;
    try {
      res = await room.fetch(
        new Request(`https://registry/push?device=${REGISTRY_WRITER}`, {
          method: "POST",
          headers: { [AUTH_USER_HEADER]: userId, "content-type": "application/json" },
          body: JSON.stringify({ batch: `cursor-cloud-${crypto.randomUUID()}`, ops })
        })
      );
    } catch {
      throw bad("registry_unavailable", "Could not reach the workspace registry.", 502);
    }
    if (!res.ok) throw bad("registry_unavailable", `The workspace registry refused the update (${res.status}).`, 502);
  }

  /**
   * Make the registry match `desired` for one slot: upsert rows that are new
   * or changed since the last push (all of them with `force`), and with
   * `deleteMissing` tombstone rows of the slot that are no longer desired.
   */
  private async reconcile(
    slotId: string,
    desired: DesiredRow[],
    options: { force?: boolean; deleteMissing?: boolean }
  ): Promise<{ upserted: number; deleted: number }> {
    if (!this.slot(slotId)) return { upserted: 0, deleted: 0 };
    const previous = new Map<string, { fields: string; pending: boolean }>();
    for (const r of this.sql.exec("SELECT kind, id, fields, pending_delete FROM synced WHERE slot_id = ?", slotId).toArray()) {
      previous.set(`${r.kind}\0${r.id}`, { fields: r.fields as string, pending: r.pending_delete === 1 });
    }
    const hlc = this.nextHlc();
    const steps: { op: Op; done: () => void }[] = [];
    const wanted = new Set<string>();
    for (const row of desired) {
      const key = `${row.kind}\0${row.id}`;
      wanted.add(key);
      const json = stableJson(row.fields);
      const before = previous.get(key);
      if (!options.force && before && !before.pending && before.fields === json) continue;
      const op: Op = { kind: row.kind, id: row.id, op: "upsert", set: row.fields, hlc };
      const invalid = validateOp(op);
      if (invalid) {
        console.warn("cursor-cloud: skipping a row the registry would refuse:", row.kind, invalid);
        continue;
      }
      steps.push({
        op,
        done: () => {
          // A slot removed meanwhile keeps nothing.
          if (this.slot(slotId)) this.sql.exec("INSERT OR REPLACE INTO synced (kind, id, slot_id, fields, pending_delete) VALUES (?, ?, ?, ?, 0)", row.kind, row.id, slotId, json);
        }
      });
    }
    let upserted = steps.length;
    let deleted = 0;
    if (options.deleteMissing) {
      for (const [key, before] of previous) {
        if (wanted.has(key) || before.pending) continue;
        const [kind, id] = key.split("\0") as [string, string];
        steps.push({ op: { kind, id, op: "delete", hlc }, done: () => this.sql.exec("DELETE FROM synced WHERE kind = ? AND id = ?", kind, id) });
        deleted++;
      }
    }
    for (let i = 0; i < steps.length; i += PUSH_BATCH) {
      const batch = steps.slice(i, i + PUSH_BATCH);
      await this.pushOps(batch.map((s) => s.op));
      for (const s of batch) s.done();
    }
    if (steps.length === 0) upserted = 0;
    return { upserted, deleted };
  }

  /** Tombstone every row whose delete is still owed; returns how many remain owed. */
  private async flushPending(): Promise<number> {
    const rows = this.sql.exec("SELECT kind, id FROM synced WHERE pending_delete = 1").toArray() as { kind: string; id: string }[];
    if (rows.length === 0) return 0;
    const hlc = this.nextHlc();
    let remaining = rows.length;
    try {
      for (let i = 0; i < rows.length; i += PUSH_BATCH) {
        const batch = rows.slice(i, i + PUSH_BATCH);
        await this.pushOps(batch.map((r) => ({ kind: r.kind, id: r.id, op: "delete" as const, hlc })));
        for (const r of batch) this.sql.exec("DELETE FROM synced WHERE kind = ? AND id = ?", r.kind, r.id);
        remaining -= batch.length;
      }
    } catch (e) {
      console.warn("cursor-cloud: tombstones deferred", e instanceof CursorApiError ? e.code : "error");
    }
    return remaining;
  }

  /** Reconcile just these rows, best effort (a failed registry push is retried by the next sync). */
  private async pushRows(slotId: string, rows: DesiredRow[]): Promise<boolean> {
    try {
      await this.reconcile(slotId, rows, { deleteMissing: false });
      return true;
    } catch (e) {
      console.warn("cursor-cloud: registry update deferred", e instanceof CursorApiError ? e.code : "error");
      return false;
    }
  }

  /** Re-read one agent and update its chat row, best effort. */
  private async refreshAgent(slot: SlotRow, client: CursorClient, agentId: string): Promise<void> {
    try {
      const agent = normalizeAgent(await client.getAgent(agentId));
      if (!agent) return;
      const info = this.info(slot);
      const prev = this.sql.exec("SELECT fields FROM synced WHERE kind = 'chats' AND id = ?", agentChatId(slot.slot_id, agentId)).toArray()[0];
      if (prev) {
        const f = JSON.parse(prev.fields as string) as Fields;
        const options: ChatRowOptions = {
          spaceId: String(f.spaceId),
          ...(f.cursorRole === "coordinator" || f.cursorRole === "worker" ? { role: f.cursorRole } : {}),
          ...(typeof f.cursorProjectId === "string" ? { projectId: f.cursorProjectId } : {}),
          ...(typeof f.title === "string" ? { fallbackTitle: f.title } : {})
        };
        await this.pushRows(slot.slot_id, [agentChatRow(info, agent, options)]);
      } else {
        await this.pushRows(slot.slot_id, [inboxSpaceRow(info), agentChatRow(info, agent, { spaceId: inboxSpaceId(slot.slot_id) })]);
      }
    } catch (e) {
      if (!(e instanceof CursorApiError)) throw e;
    }
  }

  // ── models & environments ────────────────────────────────────────────────

  private async catalog(which: "models" | "environments", url: URL): Promise<Response> {
    const refresh = url.searchParams.get("refresh") === "1";
    const requested = url.searchParams.get("slotId");
    const targets = requested ? [this.resolveSlot(requested)] : this.slots();
    const column = which;
    const atColumn = `${which}_at`;
    const entries = await mapLimit(targets, SYNC_CONCURRENCY, async (slot) => {
      const cached = slot[column] ? (JSON.parse(slot[column]!) as unknown[]) : undefined;
      const at = slot[atColumn as "models_at" | "environments_at"];
      const base = { slotId: slot.slot_id, label: slot.label, email: slot.email };
      if (cached && at !== null && !refresh && Date.now() - at < MODELS_TTL_MS) return { ...base, items: cached, fetchedAt: at };
      try {
        const client = await this.clientFor(slot);
        const raw = which === "models" ? await client.models() : await client.environments();
        const items = which === "models" ? normalizeModels(raw) : normalizeEnvironments(raw);
        const now = Date.now();
        this.sql.exec(`UPDATE slots SET ${column} = ?, ${atColumn} = ? WHERE slot_id = ?`, JSON.stringify(items), now, slot.slot_id);
        return { ...base, items, fetchedAt: now };
      } catch (e) {
        if (requested && !cached) throw e;
        const error = e instanceof CursorApiError ? { code: e.code, message: e.message } : { code: "internal", message: "Could not load the catalog." };
        return { ...base, items: cached ?? [], fetchedAt: at, stale: cached !== undefined, error };
      }
    });
    return json({ slots: entries });
  }

  // ── projects & agents ────────────────────────────────────────────────────

  private async createProject(body: Record<string, unknown>): Promise<Response> {
    const { slotId, ...rest } = body;
    const { slot, client } = await this.clientForId(this.resolveSlot(slotId).slot_id);
    const raw = await client.createProject(withPrompt(rest));
    const project = normalizeProject(isObject(raw) ? raw.project : undefined);
    if (!project) throw bad("upstream_invalid", "Cursor did not return the new project.", 502);
    const info = this.info(slot);
    const rows: DesiredRow[] = [projectSpaceRow(info, project)];
    const coordinator = await this.coordinatorOf(client, project, new Map());
    if (coordinator) {
      rows.push(agentChatRow(info, coordinator, { spaceId: projectSpaceId(slot.slot_id, project.id), role: "coordinator", projectId: project.id, fallbackTitle: project.name }));
    }
    const synced = await this.pushRows(slot.slot_id, rows);
    return json(
      {
        slotId: slot.slot_id,
        project,
        run: runOf(raw) ?? null,
        spaceId: projectSpaceId(slot.slot_id, project.id),
        coordinatorChatId: coordinator ? agentChatId(slot.slot_id, coordinator.id) : null,
        synced
      },
      201
    );
  }

  private async createAgent(body: Record<string, unknown>): Promise<Response> {
    const { slotId, ...rest } = body;
    const { slot, client } = await this.clientForId(this.resolveSlot(slotId).slot_id);
    const raw = await client.createAgent(withPrompt(rest));
    const agent = normalizeAgent(isObject(raw) ? raw.agent : undefined);
    if (!agent) throw bad("upstream_invalid", "Cursor did not return the new agent.", 502);
    const info = this.info(slot);
    const synced = await this.pushRows(slot.slot_id, [inboxSpaceRow(info), agentChatRow(info, agent, { spaceId: inboxSpaceId(slot.slot_id) })]);
    return json(
      { slotId: slot.slot_id, agent, run: runOf(raw) ?? null, chatId: agentChatId(slot.slot_id, agent.id), spaceId: inboxSpaceId(slot.slot_id), synced },
      201
    );
  }

  private async transcript(slotId: string, agentId: string): Promise<Response> {
    const { client } = await this.clientForId(slotId);
    const [conversation, runs, agent] = await Promise.allSettled([client.conversation(agentId), client.listRuns(agentId, { limit: 20 }), client.getAgent(agentId)]);
    if (conversation.status === "rejected") throw conversation.reason;
    return json({
      slotId,
      agentId,
      chatId: agentChatId(slotId, agentId),
      status: agent.status === "fulfilled" ? (normalizeAgent(agent.value)?.status ?? null) : null,
      messages: normalizeConversation(conversation.value),
      runs: runs.status === "fulfilled" ? normalizeRuns(runs.value) : []
    });
  }

  private async stream(slotId: string, agentId: string, url: URL, request: Request): Promise<Response> {
    const { client } = await this.clientForId(slotId);
    const cursor = url.searchParams.get("cursor") ?? request.headers.get("last-event-id") ?? undefined;
    if (cursor !== undefined && (cursor.length === 0 || cursor.length > 256 || /[\r\n]/.test(cursor))) throw bad("bad_request", "Invalid cursor.");
    const upstream = await client.streamAgent(agentId, { cursor });
    const parser = new SseParser();
    const decoder = new TextDecoder();
    const encoder = new TextEncoder();
    const normalized = new TransformStream<Uint8Array, Uint8Array>({
      transform(chunk, controller) {
        for (const frame of parser.push(decoder.decode(chunk, { stream: true }))) {
          const out = normalizeStreamFrame(frame);
          if (out) controller.enqueue(encoder.encode(encodeStreamFrame(out)));
        }
      }
    });
    return new Response(upstream.body!.pipeThrough(normalized), {
      headers: { "content-type": "text/event-stream", "cache-control": "no-cache", "x-accel-buffering": "no" }
    });
  }

  private async sendToAgent(slotId: string, agentId: string, body: Record<string, unknown>): Promise<Response> {
    const { slot, client } = await this.clientForId(slotId);
    const payload: Record<string, unknown> = { prompt: promptOf(body) };
    if (isObject(body.model)) payload.model = body.model;
    if (body.mode === "agent" || body.mode === "plan") payload.mode = body.mode;
    const run = runOf(await client.createRun(agentId, payload));
    await this.refreshAgent(slot, client, agentId);
    return json({ slotId, agentId, run: run ?? null }, 201);
  }

  /** The run a steer or cancel is for: the one named, else the agent's latest. */
  private async runIdFor(client: CursorClient, agentId: string, body: Record<string, unknown>): Promise<string> {
    if (body.runId !== undefined) {
      if (typeof body.runId !== "string" || !AGENT_ID_RE.test(body.runId)) throw bad("bad_request", "Invalid runId.");
      return body.runId;
    }
    const latest = normalizeAgent(await client.getAgent(agentId))?.latestRunId;
    if (!latest) throw bad("no_active_run", "This agent has no run to act on.", 409);
    return latest;
  }

  private async steerAgent(slotId: string, agentId: string, body: Record<string, unknown>): Promise<Response> {
    const { slot, client } = await this.clientForId(slotId);
    const prompt = promptOf(body);
    const runId = await this.runIdFor(client, agentId, body);
    const raw = await client.steerRun(agentId, runId, { prompt });
    await this.refreshAgent(slot, client, agentId);
    return json({ slotId, agentId, runId: (isObject(raw) && typeof raw.runId === "string" ? raw.runId : undefined) ?? runId, delivery: isObject(raw) && typeof raw.delivery === "string" ? raw.delivery : "steered" });
  }

  private async cancelAgent(slotId: string, agentId: string, body: Record<string, unknown>): Promise<Response> {
    const { slot, client } = await this.clientForId(slotId);
    const runId = await this.runIdFor(client, agentId, body);
    await client.cancelRun(agentId, runId);
    await this.refreshAgent(slot, client, agentId);
    return json({ slotId, agentId, runId, cancelled: true });
  }

  // ── bots ─────────────────────────────────────────────────────────────────

  private botsOf(slotId: string): BotDbRow[] {
    return this.sql.exec("SELECT * FROM bots WHERE slot_id = ? ORDER BY created_at, session_id", slotId).toArray() as unknown as BotDbRow[];
  }

  private bot(slotId: string, botId: string): BotDbRow {
    const row = this.sql.exec("SELECT * FROM bots WHERE slot_id = ? AND session_id = ?", slotId, botId).toArray()[0] as unknown as BotDbRow | undefined;
    if (!row) throw bad("unknown_bot", "No such bot on this account.", 404);
    return row;
  }

  private botInfo(row: BotDbRow) {
    return {
      sessionId: row.session_id,
      name: row.name,
      ...(row.description ? { description: row.description } : {}),
      status: row.status,
      createdAt: row.created_at,
      updatedAt: row.updated_at
    };
  }

  private botView(row: BotDbRow) {
    const slot = this.slot(row.slot_id);
    return {
      id: botRowId(row.slot_id, row.session_id),
      slotId: row.slot_id,
      botId: row.session_id,
      name: row.name,
      description: row.description,
      provider: "cursor-grokbot",
      status: row.status,
      accountEmail: slot?.email ?? null,
      createdAt: row.created_at,
      updatedAt: row.updated_at
    };
  }

  private listBots(url: URL): Response {
    const requested = url.searchParams.get("slotId");
    if (requested && !SLOT_RE.test(requested)) throw bad("bad_request", "Invalid slotId.");
    const rows = (this.sql.exec("SELECT * FROM bots ORDER BY created_at, slot_id, session_id").toArray() as unknown as BotDbRow[]).filter((b) => !requested || b.slot_id === requested);
    return json({ bots: rows.map((b) => this.botView(b)) });
  }

  private async createBot(body: Record<string, unknown>): Promise<Response> {
    const name = typeof body.name === "string" ? body.name.trim() : "";
    if (name.length < 1 || name.length > 255) throw bad("bad_request", "name must be 1-255 characters.");
    const description = typeof body.description === "string" ? body.description : undefined;
    if (body.description !== undefined && (description === undefined || description.length > 30_000)) throw bad("bad_request", "description must be text of at most 30000 characters.");
    const { slot, client } = await this.clientForId(this.resolveSlot(body.slotId).slot_id);
    const known = this.botsOf(slot.slot_id);
    const session = normalizeBotSession(await client.createBotSession({ name, ...(description ? { description } : {}) }));
    if (!session) throw bad("upstream_invalid", "Cursor did not return the bot session.", 502);
    const existed = known.some((b) => b.session_id === session.id);
    if (!existed && known.length >= MAX_BOTS_PER_SLOT) throw bad("too_many_bots", `At most ${MAX_BOTS_PER_SLOT} bots per account.`, 409);
    const now = Date.now();
    this.sql.exec(
      `INSERT INTO bots (slot_id, session_id, name, description, status, created_at, updated_at) VALUES (?, ?, ?, ?, 'idle', ?, ?)
       ON CONFLICT(slot_id, session_id) DO UPDATE SET name = excluded.name, description = excluded.description, updated_at = excluded.updated_at`,
      slot.slot_id,
      session.id,
      session.name ?? name,
      description ?? null,
      session.createdAt ?? now,
      now
    );
    const row = this.bot(slot.slot_id, session.id);
    const synced = await this.pushRows(slot.slot_id, [botRow(this.info(slot), this.botInfo(row))]);
    return json({ bot: this.botView(row), created: !existed, synced }, existed ? 200 : 201);
  }

  private async removeBot(slotId: string, botId: string, remote: boolean): Promise<Response> {
    const row = this.bot(slotId, botId);
    let remoteDeleted = false;
    if (remote) {
      const { client } = await this.clientForId(slotId);
      try {
        await client.deleteBot(botId);
        remoteDeleted = true;
      } catch (e) {
        // Already gone upstream is the outcome asked for.
        if (!(e instanceof CursorApiError && e.status === 404)) throw e;
      }
    }
    this.sql.exec("DELETE FROM bots WHERE slot_id = ? AND session_id = ?", slotId, botId);
    this.sql.exec("UPDATE synced SET pending_delete = 1 WHERE kind = 'bots' AND id = ?", botRowId(slotId, row.session_id));
    const pending = await this.flushPending();
    return json({ removed: true, remote: remoteDeleted, tombstonePending: pending > 0 });
  }

  private async botEntries(slotId: string, botId: string, url: URL): Promise<Response> {
    const row = this.bot(slotId, botId);
    const after = url.searchParams.get("afterUpdatedSeq") ?? undefined;
    if (after !== undefined && !/^-?\d{1,19}$/.test(after)) throw bad("bad_request", "afterUpdatedSeq must be an integer.");
    const limitText = url.searchParams.get("limit");
    const limit = limitText === null ? undefined : Number(limitText);
    if (limit !== undefined && (!Number.isInteger(limit) || limit < 1 || limit > 200)) throw bad("bad_request", "limit must be 1-200.");
    const { slot, client } = await this.clientForId(slotId);
    const result = normalizeBotEntries(await client.botEntries(botId, { afterUpdatedSeq: after, limit }), after);
    await this.noteBotStatus(slot, row, result.turn.state === "idle" ? "idle" : "running");
    return json({ slotId, botId, ...result });
  }

  private async noteBotStatus(slot: SlotRow, row: BotDbRow, status: string): Promise<void> {
    if (row.status === status) return;
    this.sql.exec("UPDATE bots SET status = ?, updated_at = ? WHERE slot_id = ? AND session_id = ?", status, Date.now(), row.slot_id, row.session_id);
    const fresh = this.sql.exec("SELECT * FROM bots WHERE slot_id = ? AND session_id = ?", row.slot_id, row.session_id).toArray()[0] as unknown as BotDbRow | undefined;
    if (fresh) await this.pushRows(slot.slot_id, [botRow(this.info(slot), this.botInfo(fresh))]);
  }

  private async sendToBot(slotId: string, botId: string, body: Record<string, unknown>): Promise<Response> {
    const row = this.bot(slotId, botId);
    const text = typeof body.text === "string" ? body.text : "";
    if (text.trim() === "" || text.length > 200_000) throw bad("bad_request", "text must be 1-200000 characters.");
    const messageId = typeof body.messageId === "string" && body.messageId.length >= 1 && body.messageId.length <= 128 ? body.messageId : undefined;
    const { slot, client } = await this.clientForId(slotId);
    const raw = await client.sendBotMessage(botId, { text, ...(messageId ? { messageId } : {}) });
    await this.noteBotStatus(slot, row, "running");
    return json({ slotId, botId, messageId: isObject(raw) && typeof raw.messageId === "string" ? raw.messageId : (messageId ?? null), delivery: isObject(raw) && typeof raw.delivery === "string" ? raw.delivery : null }, 202);
  }

  private async interruptBot(slotId: string, botId: string, body: Record<string, unknown>): Promise<Response> {
    this.bot(slotId, botId);
    const reason = typeof body.reason === "string" ? body.reason.slice(0, 256) : undefined;
    const { client } = await this.clientForId(slotId);
    await client.interruptBot(botId, reason ? { reason } : {});
    return json({ slotId, botId, interrupted: true });
  }
}

// ── request parsing ─────────────────────────────────────────────────────────

/** A JSON object body, or `{}` when optional and empty. */
const readObject = async (request: Request, required: boolean): Promise<Record<string, unknown>> => {
  if (Number(request.headers.get("content-length") ?? "0") > MAX_BODY_BYTES) throw bad("too_large", "Request body too large.", 413);
  const text = await request.text().catch(() => "");
  if (text.length > MAX_BODY_BYTES) throw bad("too_large", "Request body too large.", 413);
  if (text.trim() === "") {
    if (required) throw bad("bad_request", "Expected a JSON object body.");
    return {};
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    throw bad("bad_request", "Body is not valid JSON.");
  }
  if (!isObject(parsed)) throw bad("bad_request", "Expected a JSON object body.");
  return parsed;
};

const parseLabel = (value: unknown): string | undefined => {
  if (value === undefined || value === null) return undefined;
  if (typeof value !== "string" || value.trim().length > 80) throw bad("bad_request", "label must be text of at most 80 characters.");
  return value.trim();
};

/** `{text, images?}` from a send/steer body: `text`, or `prompt` as a string or object. */
const promptOf = (body: Record<string, unknown>): { text: string; images?: unknown[] } => {
  const source = body.prompt ?? body.text;
  const text = typeof source === "string" ? source : isObject(source) && typeof source.text === "string" ? source.text : "";
  if (text.trim() === "" || text.length > 200_000) throw bad("bad_request", "A prompt of 1-200000 characters is required.");
  const images = isObject(source) && Array.isArray(source.images) ? source.images : Array.isArray(body.images) ? body.images : undefined;
  return { text, ...(images ? { images } : {}) };
};

/** A create body with its prompt in Cursor's `{text}` form (`text` and string prompts accepted). */
const withPrompt = (body: Record<string, unknown>): Record<string, unknown> => {
  const { text, prompt, ...rest } = body;
  if (prompt === undefined && text === undefined) return rest;
  return { ...rest, prompt: promptOf({ prompt, text }) };
};
