/**
 * RegistryRoom — one Durable Object per per-user workspace registry
 * (`reg1/{orgId}/{userId}`), the wedge-proof replacement for the Loro
 * workspace doc (docs/registry-sync.md).
 *
 * The DO is the authority: it stores CURRENT row state in its SQLite (no
 * update log, no replay, no wasm), applies pushed ops with per-field LWW
 * (registry-core.ts), bumps one monotonic `seq` per accepted batch, and
 * broadcasts merged rows to every connected socket. Cold start is a table
 * read — the 2026-07/08 wedge class (CPU-limited history replay) cannot
 * exist here by construction.
 *
 * Persistence model:
 * - `rows` — the state. Written synchronously inside the message event (write
 *   rate is index-scale: renames, status flips — never transcript traffic).
 *   A push writes nothing else: the head is derived from the rows.
 * - `meta` — a lagging seq copy, gcFloor, per-device push attribution, backup
 *   marks. Per-push bookkeeping waits for the alarm's flush (≤ 5 min).
 * - presence — memory-only by construction (15s client beats, rebroadcast).
 * - liveness — memory-only too: an engine's 15s "these runs are still alive"
 *   beat (`live` frame: one timestamp + chat ids). It moves `updatedAt` on
 *   the readers' replicas without a row write, a seq bump, or a clock —
 *   the row itself is rewritten only when a field actually changes
 *   (docs/ios-energy-profile-2026-11.md F4).
 *
 * Ephemera reach clients that declared the `live` capability in their hello
 * as coalesced `beat` frames (presence + liveness, one frame per socket per
 * short window). Older clients redial on an unknown frame tag, so they get
 * the old shapes instead: 1:1 `presence` relays, and liveness folded into a
 * synthesized `rows` frame at the current seq.
 *
 * Cloud runners (the Worker stamps RUNNER_DEVICE_HEADER for runner bearers)
 * act as their device, not the user: row deliveries to them are filtered and
 * every op they push is ownership-checked, by their session's reach
 * (registry-runner.ts). The reach is kept here, where it is enforced: only
 * the person's CloudAccount sets it (`/runner-reach`), and the Worker asks
 * here before a runner reaches another chat or device (`/runner-admit`).
 *
 * Hibernation discipline: no wall-clock timers except the sub-second beat
 * coalescing window (an inbound beat has already woken the DO; the timer
 * only holds it a moment longer); ping/pong rides the auto-response pair;
 * the one alarm does the bookkeeping flush and, daily, tombstone GC + the
 * R2 backup.
 */
import { applyOp, validateOp, type Op, type Row } from "./registry-core";
import {
  NO_SCOPE,
  chatHost,
  isRunnerReach,
  parentOf,
  runnerCanSee,
  runnerOpRefusal,
  type RunnerReach,
  type RunnerScope
} from "./registry-runner";
import { CLOUD_DEVICE_PREFIX } from "./cloud/policy";
import { RUNNER_DROP_PATH, type RunnerDrop } from "./runner-revocation";
import { AUTH_USER_HEADER, RUNNER_ACCOUNT_HEADER, RUNNER_DEVICE_HEADER, apnsConfig, type Env } from "./env";
import { isDeadToken, sendApns, type ApnsEnvironment } from "./apns";
import { WriteMeter } from "./write-meter";
import {
  apnsPayload,
  chatForNotification,
  notificationFor,
  parsePrefs,
  type Category,
  type PushPrefs
} from "./push-notify";
import {
  MAX_CHANNELS_PER_USER,
  timingSafeEqualHex,
  type StoredWebhookChannel
} from "./webhooks";

/** Full states a runner is sent at most once what it sees changed
 * (RegistryRoom.runnerBehind). */
const RUNNER_FULL_TRIES = 3;
/** Meta keys per runner device: its full-resync record, its session's reach
 * (absent: `devices`) and its revocation epoch (RegistryRoom.setRunnerReach). */
const runnerSentKey = (device: string): string => `runnerSentAll:${device}`;
const runnerReachKey = (device: string): string => `runnerReach:${device}`;
const runnerEpochKey = (device: string): string => `runnerEpoch:${device}`;
/** Rooms one `/runner-reach` call closes a runner out of at most; the
 * CloudAccount calls again for the rest. */
const MAX_DROPS_PER_CALL = 200;
/** Close code for a runner's registry sockets when its reach changes: it
 * reconnects, and its next state is full. */
const REACH_CHANGED = 1012;

const DAY_MS = 24 * 60 * 60 * 1000;
/** Tombstones older than this are purged; cursors from before the purge
 * horizon get a full resync (`gcFloor`). */
const TOMBSTONE_RETAIN_MS = 30 * DAY_MS;
/** Ops per push batch — a cascade delete of a huge space stays comfortably
 * under this; anything larger is split by the client. */
const MAX_BATCH_OPS = 500;
/** Serialized inbound frame budget. */
const MAX_FRAME_BYTES = 1_000_000;
/** Chats one liveness beat may name (an engine's running runs). */
const MAX_LIVE_CHATS = 200;
/** Ephemera (presence, liveness) addressed to a `live`-capable socket are
 * held this long and sent as one `beat`, so beats from several devices that
 * land close together cost one frame per reader, not one each. */
export const BEAT_WINDOW_MS = 500;
/** The capability this room offers (echoed in `state.caps`). */
const CAP_LIVE = "live";
/** How long per-push bookkeeping (the stored seq copy, per-device push
 * counts) may lag. Writing it on every push was 3 of a
 * one-row push's 5 billed rows; an active room now pays a few rows per
 * flush instead. */
const BOOKKEEPING_FLUSH_MS = 5 * 60_000;

interface SocketState {
  userId: string;
  device: string;
  /** Set once a valid hello established the session. */
  ready?: boolean;
  /** Capabilities the client declared in its hello (`live`: accepts `beat`
   * frames and applies `state.live` itself). Absent = pre-capability client. */
  caps?: string[];
  /** Cloud runner socket: its verified device id. Rows are filtered and
   * pushes ownership-checked for it (registry-runner.ts). */
  runner?: string;
  /** The runner's account (logical Cloud device; JWT `cld`). */
  runnerAccount?: string;
}

/** One device's latest liveness beat. */
interface LiveBeat {
  at: number;
  chats: string[];
}

/** Ephemera waiting for one socket's next `beat` frame. */
interface PendingBeat {
  presence: Record<string, number>;
  live: Record<string, LiveBeat>;
}

/** An op a runner pushed that it does not own — skipped, not fatal. */
interface RejectedOp {
  kind: string;
  id: string;
  error: string;
}

interface WireOp extends Op {}

/** What a runner's rows are filtered by (registry-runner.ts). */
interface RunnerView {
  reach: RunnerReach;
  scope: RunnerScope;
}

interface PushOutcome {
  ok: number;
  rejected: number;
  lastOkAt: number;
}

/** A phone that asked for notifications (APNs token + its choices). */
interface PushTarget {
  device: string;
  token: string;
  environment: ApnsEnvironment;
  prefs: PushPrefs;
}

/** One notification decided by a push batch. */
interface Notification {
  chatId: string;
  title: string;
  category: Category;
}

/** Recent deliveries on /stats (the only place to see them). */
interface PushLogEntry {
  at: number;
  chatId: string;
  category: Category;
  device: string;
  result: string;
}

const TOKEN_RE = /^[0-9a-fA-F]{32,512}$/;
const ID_RE = /^[A-Za-z0-9_-]{1,128}$/;
const PUSH_LOG_MAX = 30;

export class RegistryRoom implements DurableObject {
  private readonly ctx: DurableObjectState;
  private readonly env: Env;
  /** device → last presence beat (epoch ms). Memory-only. */
  private readonly presence = new Map<string, number>();
  /** device → its latest liveness beat (validated: rows that exist, are
   * live, and are hosted by that device). Memory-only. */
  private readonly liveness = new Map<string, LiveBeat>();
  /** Ephemera queued per `live`-capable socket until the window closes. */
  private readonly pendingBeats = new Map<WebSocket, PendingBeat>();
  private beatTimer: ReturnType<typeof setTimeout> | undefined;
  /** Every statement goes through here, so /stats can say what this object
   * has written since it started. */
  private readonly sql: WriteMeter;
  /** device → push counts not yet in `meta.pushOutcomes`; /stats merges
   * them. Eviction can lose the counts since the last flush: diagnostics. */
  private readonly unflushedOutcomes = new Map<string, PushOutcome>();
  /** When the bookkeeping flush is due; undefined = nothing to flush. The
   * alarm it arms is durable, so evicting this field loses no flush. */
  private flushAt?: number;

  constructor(ctx: DurableObjectState, env: Env) {
    this.ctx = ctx;
    this.env = env;
    this.sql = new WriteMeter(ctx.storage.sql);
    this.sql.exec(
      "CREATE TABLE IF NOT EXISTS rows (kind TEXT NOT NULL, id TEXT NOT NULL, seq INTEGER NOT NULL, deleted INTEGER NOT NULL, del_hlc TEXT, fields TEXT NOT NULL, clocks TEXT NOT NULL, PRIMARY KEY (kind, id))"
    );
    this.sql.exec("CREATE INDEX IF NOT EXISTS rows_seq ON rows (seq)");
    this.sql.exec(
      "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)"
    );
    // Push targets are private to this room: never rows (those broadcast to
    // every socket, sync to every device and back up to R2).
    this.sql.exec(
      "CREATE TABLE IF NOT EXISTS push_targets (device TEXT PRIMARY KEY, token TEXT NOT NULL, environment TEXT NOT NULL, prefs TEXT NOT NULL, updated_at INTEGER NOT NULL)"
    );
    // The rooms each runner was admitted to through its `devices` reach
    // (`chat:{id}`, `device:{id}`): what isolating it closes it out of.
    // Bounded by the chats and devices the registry has.
    this.sql.exec(
      "CREATE TABLE IF NOT EXISTS runner_rooms (device TEXT NOT NULL, room TEXT NOT NULL, PRIMARY KEY (device, room))"
    );
    // Webhook trigger channels (webhooks.ts): private to this room like
    // push_targets (never broadcast to sockets or synced to runners), kept
    // beside `rows` so target-agent validation happens atomically in one DO.
    this.sql.exec(
      "CREATE TABLE IF NOT EXISTS webhook_channels (id TEXT PRIMARY KEY, name TEXT NOT NULL, agent_id TEXT NOT NULL, token TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE, enabled INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, last_triggered_at INTEGER, trigger_count INTEGER NOT NULL DEFAULT 0)"
    );
    // Same protocol-level keepalive as SessionRoom — and the same caveat: a
    // pong is runtime-answered and proves nothing about this DO's health.
    // Clients judge liveness by probe frames (crates/sync/src/registry.rs).
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  // ── meta helpers ──────────────────────────────────────────────────────────

  private getMeta(key: string): string | undefined {
    const rows = [...this.sql.exec("SELECT value FROM meta WHERE key = ?", key)];
    return rows[0]?.value as string | undefined;
  }

  private setMeta(key: string, value: string): void {
    this.sql.exec(
      "INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
      key,
      value
    );
  }

  /** The room's head comes from what the table holds, so it can never
   * disagree with the rows: the highest row's seq, or the GC floor when
   * tombstone GC removed the top rows (the floor is their max seq). Neither
   * can regress. `meta.seq` is a lagging copy for older releases (see
   * `flushBookkeeping`); `/reset` clears both, so the head drops to 0 there
   * as before. */
  private seq(): number {
    const top = [...this.sql.exec("SELECT MAX(seq) AS top FROM rows")][0]?.top as number | null;
    return Math.max(top ?? 0, this.gcFloor(), Number(this.getMeta("seq") ?? "0"));
  }

  private gcFloor(): number {
    return Number(this.getMeta("gcFloor") ?? "0");
  }

  // ── row storage ───────────────────────────────────────────────────────────

  private loadRow(kind: string, id: string): Row | undefined {
    const rows = [
      ...this.sql.exec(
        "SELECT seq, deleted, del_hlc, fields, clocks FROM rows WHERE kind = ? AND id = ?",
        kind,
        id
      )
    ];
    const raw = rows[0];
    if (!raw) return undefined;
    return {
      kind,
      id,
      seq: raw.seq as number,
      deleted: (raw.deleted as number) === 1,
      ...(raw.del_hlc ? { delHlc: raw.del_hlc as string } : {}),
      fields: JSON.parse(raw.fields as string) as Row["fields"],
      clocks: JSON.parse(raw.clocks as string) as Row["clocks"]
    };
  }

  private saveRow(row: Row): void {
    this.sql.exec(
      "INSERT INTO rows (kind, id, seq, deleted, del_hlc, fields, clocks) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(kind, id) DO UPDATE SET seq = excluded.seq, deleted = excluded.deleted, del_hlc = excluded.del_hlc, fields = excluded.fields, clocks = excluded.clocks",
      row.kind,
      row.id,
      row.seq,
      row.deleted ? 1 : 0,
      row.delHlc ?? null,
      JSON.stringify(row.fields),
      JSON.stringify(row.clocks)
    );
  }

  /** What one reader may receive: everything for user callers; for a
   * runner, what its reach shows it (registry-runner.ts). `view` is the
   * runner's, when the caller already has it. */
  private visible(rows: Row[], runner: string | undefined, view = runner === undefined ? undefined : this.runnerView(runner)): Row[] {
    if (runner === undefined || view === undefined) return rows;
    return rows.filter((row) => runnerCanSee(runner, row, view.reach, view.scope));
  }

  /** The reach of runner `device`'s session, as its CloudAccount last set it. */
  private runnerReach(device: string): RunnerReach {
    return this.getMeta(runnerReachKey(device)) === "isolated" ? "isolated" : "devices";
  }

  /** The reach and, isolated, the scope a runner's rows are filtered by. */
  private runnerView(device: string): RunnerView {
    const reach = this.runnerReach(device);
    return { reach, scope: reach === "isolated" ? this.runnerScope(device) : NO_SCOPE };
  }

  private runnerEpoch(device: string): number {
    return Number(this.getMeta(runnerEpochKey(device)) ?? "0");
  }

  /**
   * Whether runner `device`, at `cursor`, has yet to be sent every row it now
   * sees (registry-runner.ts). Before, a runner was sent only its own rows,
   * so a Cloud machine that synced then holds a cursor past laptop chats,
   * projects and sessions it never received: its first state since is full.
   *
   * Recorded per device as the cursor it first came with (`from`) and how
   * many full states it was sent (`sent`). A cursor past `from` proves it
   * applied one (it can only have moved through a state sent since). At
   * `from` still, the reply may have been lost, or the room was quiet (the
   * state's seq was `from` too), which a cursor can't tell apart: it is sent
   * again, at most [`RUNNER_FULL_TRIES`] times in all. Writes only while it
   * sends; the record goes with its device row.
   *
   * Returns whether the state is full: `full` (already full for another
   * reason: a first sync, a cursor behind GC or ahead of the head), or this.
   * A runner sent everything for another reason is recorded as caught up.
   */
  private runnerBehind(device: string | undefined, cursor: number | null, full: boolean): boolean {
    if (device === undefined) return full;
    const key = runnerSentKey(device);
    const raw = this.getMeta(key);
    if (full) {
      if (raw === undefined) this.setMeta(key, JSON.stringify({ from: -1, sent: 0 }));
      return true;
    }
    if (cursor === null) return true;
    const record = raw === undefined ? undefined : (JSON.parse(raw) as { from: number; sent: number });
    if (record !== undefined && (cursor > record.from || record.sent >= RUNNER_FULL_TRIES)) return false;
    this.setMeta(key, JSON.stringify({ from: record?.from ?? cursor, sent: (record?.sent ?? 0) + 1 }));
    return true;
  }

  /** What `device` reaches beyond its own rows: the projects of the live
   * chats it hosts, and the live chats whose parent it hosts (delegates it
   * started on other machines). */
  private runnerScope(device: string): RunnerScope {
    const spaces = new Set<string>();
    const hosted = new Set<string>();
    const parents: [string, string][] = [];
    for (const raw of this.sql.exec<{ id: string; fields: string }>(
      "SELECT id, fields FROM rows WHERE kind = 'chats' AND deleted = 0"
    )) {
      try {
        const fields = JSON.parse(raw.fields) as Record<string, unknown>;
        if (fields.deviceId === device) {
          hosted.add(raw.id);
          if (typeof fields.spaceId === "string") spaces.add(fields.spaceId);
        }
        if (typeof fields.parentChatId === "string") parents.push([raw.id, fields.parentChatId]);
      } catch {
        /* a malformed row names no project and no parent */
      }
    }
    const children = new Set(parents.filter(([, parent]) => hosted.has(parent)).map(([id]) => id));
    return { spaces, children };
  }

  /** Whether Cloud machine `target` hosts a live chat whose parent `device`
   * hosts: a delegate `device` started, which it manages in any reach. */
  private delegatesTo(device: string, target: string): boolean {
    if (!target.startsWith(CLOUD_DEVICE_PREFIX)) return false;
    for (const raw of this.sql.exec<{ fields: string }>(
      "SELECT fields FROM rows WHERE kind = 'chats' AND deleted = 0"
    )) {
      try {
        const fields = JSON.parse(raw.fields) as Record<string, unknown>;
        if (fields.deviceId !== target || typeof fields.parentChatId !== "string") continue;
        if (chatHost(this.loadRow("chats", fields.parentChatId)) === device) return true;
      } catch {
        /* a malformed row delegates nothing */
      }
    }
    return false;
  }

  /** Whether `device` is one of the person's: a live device row, or the host
   * of a live chat (a Cloud machine whose engine hasn't written its row yet). */
  private knownDevice(device: string): boolean {
    const row = this.loadRow("devices", device);
    if (row && !row.deleted) return true;
    for (const raw of this.sql.exec<{ fields: string }>(
      "SELECT fields FROM rows WHERE kind = 'chats' AND deleted = 0"
    )) {
      try {
        if ((JSON.parse(raw.fields) as Record<string, unknown>).deviceId === device) return true;
      } catch {
        /* a malformed row hosts nothing */
      }
    }
    return false;
  }

  /**
   * Whether runner `device` may reach chat `chat`'s room, or device
   * `target`'s as a client (the Worker's gate, runner-access.ts), and at
   * which revocation epoch.
   *
   * In any reach: its own chats and their delegates' (a chat it hosts or
   * whose parent it hosts), and the Cloud machines of its delegates. Those
   * carry no epoch. A `devices` reach also admits any live chat and any
   * device the person has (`knownDevice`), at the runner's epoch, recorded
   * so isolating the session can close it out (`setRunnerReach`).
   */
  private admitRunner(device: string, ask: { chat: string } | { target: string }): { ok: boolean; epoch?: number } {
    if ("chat" in ask) {
      const row = this.loadRow("chats", ask.chat);
      const host = chatHost(row);
      if (host === undefined) return { ok: false };
      const parent = parentOf(row);
      if (host === device || (parent !== undefined && chatHost(this.loadRow("chats", parent)) === device)) return { ok: true };
      if (this.runnerReach(device) === "isolated") return { ok: false };
    } else {
      if (this.delegatesTo(device, ask.target)) return { ok: true };
      if (this.runnerReach(device) === "isolated" || !this.knownDevice(ask.target)) return { ok: false };
    }
    const room = "chat" in ask ? `chat:${ask.chat}` : `device:${ask.target}`;
    this.sql.exec("INSERT OR IGNORE INTO runner_rooms (device, room) VALUES (?, ?)", device, room);
    return { ok: true, epoch: this.runnerEpoch(device) };
  }

  /**
   * Set runner `device`'s reach (its session's; only the CloudAccount calls
   * this). A change resends it everything it now sees, as a full state on
   * its next sync, and closes its registry sockets so that sync is now.
   * Isolating also bumps its epoch and closes it out of every room it was
   * admitted to through its `devices` reach (runner-revocation.ts), at most
   * [`MAX_DROPS_PER_CALL`] per call: a room stays recorded until its drop
   * lands, and an isolated runner gains no new ones, so calling again
   * finishes. Returns how many rooms are left.
   */
  private async setRunnerReach(userId: string, device: string, reach: RunnerReach): Promise<number> {
    if (this.runnerReach(device) !== reach) {
      if (reach === "isolated") {
        this.setMeta(runnerReachKey(device), reach);
        this.setMeta(runnerEpochKey(device), String(this.runnerEpoch(device) + 1));
      } else {
        this.sql.exec("DELETE FROM meta WHERE key = ?", runnerReachKey(device));
      }
      this.setMeta(runnerSentKey(device), JSON.stringify({ from: this.seq(), sent: 0 }));
      for (const socket of this.ctx.getWebSockets()) {
        if ((socket.deserializeAttachment() as SocketState | null)?.runner !== device) continue;
        try {
          socket.close(REACH_CHANGED, "this Cloud chat's reach changed");
        } catch {
          /* already gone */
        }
      }
    }
    if (reach !== "isolated") return 0;
    const drop: RunnerDrop = { device, epoch: this.runnerEpoch(device) };
    const rooms = [
      ...this.sql.exec<{ room: string }>(
        "SELECT room FROM runner_rooms WHERE device = ? LIMIT ?",
        device,
        MAX_DROPS_PER_CALL
      )
    ].map((raw) => raw.room);
    const results = await Promise.allSettled(rooms.map((room) => this.dropRunner(userId, room, drop)));
    rooms.forEach((room, i) => {
      if (results[i]?.status === "fulfilled") this.sql.exec("DELETE FROM runner_rooms WHERE device = ? AND room = ?", device, room);
      else console.warn("registry: closing a runner out of a room failed", room, String((results[i] as PromiseRejectedResult).reason));
    });
    return [...this.sql.exec<{ n: number }>("SELECT COUNT(*) AS n FROM runner_rooms WHERE device = ?", device)][0]?.n ?? 0;
  }

  /** Send one recorded room its drop. */
  private async dropRunner(userId: string, room: string, drop: RunnerDrop): Promise<void> {
    const [kind, id] = [room.slice(0, room.indexOf(":")), room.slice(room.indexOf(":") + 1)];
    const ns = kind === "chat" ? this.env.CHAT_ROOMS : this.env.DEVICE_ROOMS;
    const stub = ns.get(ns.idFromName(kind === "chat" ? `chat2/${id}` : `d2/${id}`));
    const reply = await stub.fetch(
      new Request(`https://room${RUNNER_DROP_PATH}`, {
        method: "POST",
        headers: { [AUTH_USER_HEADER]: userId, "content-type": "application/json" },
        body: JSON.stringify(drop)
      })
    );
    if (!reply.ok) throw new Error(`room ${reply.status}`);
  }

  /** A deleted session's runner: its reach, epoch and recorded rooms. */
  private forgetRunner(device: string): void {
    for (const key of [runnerReachKey(device), runnerEpochKey(device), runnerSentKey(device)]) {
      this.sql.exec("DELETE FROM meta WHERE key = ?", key);
    }
    this.sql.exec("DELETE FROM runner_rooms WHERE device = ?", device);
  }

  private rowsSince(cursor: number): Row[] {
    const out: Row[] = [];
    for (const raw of this.sql.exec(
      "SELECT kind, id, seq, deleted, del_hlc, fields, clocks FROM rows WHERE seq > ? ORDER BY seq",
      cursor
    )) {
      out.push({
        kind: raw.kind as string,
        id: raw.id as string,
        seq: raw.seq as number,
        deleted: (raw.deleted as number) === 1,
        ...(raw.del_hlc ? { delHlc: raw.del_hlc as string } : {}),
        fields: JSON.parse(raw.fields as string) as Row["fields"],
        clocks: JSON.parse(raw.clocks as string) as Row["clocks"]
      });
    }
    return out;
  }

  // ── HTTP surface (only reachable through the authed Worker; org membership
  //    and the per-user room name were enforced there) ──────────────────────

  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const userId = request.headers.get(AUTH_USER_HEADER);
    if (!userId) return json({ error: "unauthenticated" }, 401);
    const runner = request.headers.get(RUNNER_DEVICE_HEADER) || undefined;
    const runnerAccount = runner === undefined ? undefined : request.headers.get(RUNNER_ACCOUNT_HEADER) || undefined;
    // Defense in depth (the Worker refuses these too): a runner syncs rows
    // and nothing else — no stats (push targets, push log), no APNs target
    // registration (notification titles of every chat), no operator wipe.
    if (runner !== undefined && !["/ws", "/rows", "/push"].includes(url.pathname)) {
      return json({ error: "forbidden" }, 403);
    }

    if (url.pathname === "/ws") {
      // A runner's device identity is the verified one, never self-declared.
      const device = runner ?? url.searchParams.get("device") ?? "";
      const pair = new WebSocketPair();
      this.ctx.acceptWebSocket(pair[1]);
      const state: SocketState = {
        userId,
        device,
        ...(runner ? { runner } : {}),
        ...(runnerAccount ? { runnerAccount } : {})
      };
      pair[1].serializeAttachment(state);
      return new Response(null, { status: 101, webSocket: pair[0] });
    }

    if (url.pathname === "/stats" && request.method === "GET") {
      const rowCount = [...this.sql.exec("SELECT COUNT(*) AS n FROM rows")][0]
        ?.n as number;
      const tombstones = [
        ...this.sql.exec("SELECT COUNT(*) AS n FROM rows WHERE deleted = 1")
      ][0]?.n as number;
      return json({
        seq: this.seq(),
        gcFloor: this.gcFloor(),
        rowCount,
        tombstones,
        connectedSockets: this.ctx.getWebSockets().length,
        // The ONLY per-device attribution surface — kept from the 2026-08-05
        // incident tooling (SessionRoom's /stats pushOutcomes).
        pushOutcomes: this.mergedOutcomes(),
        lastBackupSeq: Number(this.getMeta("backupSeq") ?? "0"),
        lastGcAt: Number(this.getMeta("lastGcAt") ?? "0"),
        pushTargets: this.pushTargets().map((t) => ({ device: t.device, environment: t.environment, prefs: t.prefs })),
        pushConfigured: apnsConfig(this.env) !== undefined,
        pushLog: JSON.parse(this.getMeta("pushLog") ?? "[]") as PushLogEntry[],
        // Billed rows (index entries and alarms included) since this object
        // last started.
        writesSinceStart: this.sql.snapshot()
      });
    }

    // A phone registering (or updating) its APNs token and choices; DELETE on
    // sign-out or when the user turns notifications off.
    if (url.pathname === "/push-target") {
      const device = url.searchParams.get("device") ?? "";
      if (device === "") return json({ error: "bad_request", message: "device required" }, 400);
      if (request.method === "DELETE") {
        this.sql.exec("DELETE FROM push_targets WHERE device = ?", device);
        return json({ ok: true });
      }
      if (request.method === "POST") {
        let body: Record<string, unknown>;
        try {
          body = (await request.json()) as Record<string, unknown>;
        } catch {
          return json({ error: "bad_request", message: "malformed body" }, 400);
        }
        const token = typeof body.token === "string" ? body.token : "";
        const environment = body.environment === "sandbox" ? "sandbox" : body.environment === "production" ? "production" : undefined;
        if (!TOKEN_RE.test(token) || environment === undefined) {
          return json({ error: "bad_request", message: "token and environment required" }, 400);
        }
        this.sql.exec(
          "INSERT INTO push_targets (device, token, environment, prefs, updated_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT(device) DO UPDATE SET token = excluded.token, environment = excluded.environment, prefs = excluded.prefs, updated_at = excluded.updated_at",
          device,
          token,
          environment,
          JSON.stringify(parsePrefs(body.prefs)),
          Date.now()
        );
        return json({ ok: true });
      }
    }

    if (url.pathname === "/rows" && request.method === "GET") {
      // Pull over plain HTTPS: with `?since=` this is the WS hello's exact
      // delta answer (same full/gcFloor rules); without it, the original
      // full-table repair read. `?device=&beat=1` doubles as a presence
      // beat so an HTTP-only client stays visible to socket peers.
      const sinceRaw = url.searchParams.get("since");
      const sinceNum = sinceRaw === null ? NaN : Number(sinceRaw);
      const cursor = Number.isInteger(sinceNum) && sinceNum >= 0 ? sinceNum : null;
      const device = runner ?? url.searchParams.get("device") ?? "";
      if (device !== "" && url.searchParams.get("beat") === "1") {
        this.recordPresence(device, Date.now(), undefined);
      }
      // `?caps=live`: the puller applies `live` itself (the hello's twin).
      const live = (url.searchParams.get("caps") ?? "").split(",").includes(CAP_LIVE);
      const seq = this.seq();
      const gcFloor = this.gcFloor();
      const full = this.runnerBehind(runner, cursor, cursor === null || cursor < gcFloor || cursor > seq);
      const rows = this.visible(full || cursor === null ? this.rowsSince(0) : this.rowsSince(cursor), runner);
      return json({
        seq,
        full,
        gcFloor,
        rows: live ? rows : this.withLiveness(rows),
        presence: Object.fromEntries(this.presence),
        ...(live ? { live: Object.fromEntries(this.liveness), caps: [CAP_LIVE] } : {})
      });
    }

    // Who hosts this chat? (The chat relay and Cloud's delegate rows.) Only
    // reachable through the Worker, which asks the caller's own room.
    if (url.pathname === "/chat-host" && request.method === "GET") {
      const chat = url.searchParams.get("chat") ?? "";
      const row = this.loadRow("chats", chat);
      return json({
        deviceId: chatHost(row) ?? null,
        // Whether the id was ever used, tombstones included: a new delegate
        // must take a fresh id, never an existing (or deleted) chat's.
        known: row !== undefined
      });
    }

    // A Cloud session's reach (registry-runner.ts): set only by the person's
    // CloudAccount, never reachable through the Worker's routes, and refused
    // above to any runner. Answers how many rooms the runner is still to be
    // closed out of (call again until none).
    if (url.pathname === "/runner-reach" && request.method === "POST") {
      const body = (await request.json().catch(() => null)) as { device?: unknown; reach?: unknown } | null;
      const device = typeof body?.device === "string" ? body.device : "";
      if (!ID_RE.test(device) || !isRunnerReach(body?.reach)) return json({ error: "bad_request" }, 400);
      return json({ pending: await this.setRunnerReach(userId, device, body.reach) });
    }
    if (url.pathname === "/runner-forget" && request.method === "POST") {
      const body = (await request.json().catch(() => null)) as { device?: unknown } | null;
      const device = typeof body?.device === "string" ? body.device : "";
      if (!ID_RE.test(device)) return json({ error: "bad_request" }, 400);
      this.forgetRunner(device);
      return json({ ok: true });
    }

    // The Worker's gate for a runner reaching another chat's room or
    // another device's (runner-access.ts).
    if (url.pathname === "/runner-admit" && request.method === "GET") {
      const device = url.searchParams.get("device") ?? "";
      const chat = url.searchParams.get("chat");
      const target = url.searchParams.get("target");
      if (!ID_RE.test(device) || (chat === null) === (target === null)) return json({ error: "bad_request" }, 400);
      return json(this.admitRunner(device, chat !== null ? { chat } : { target: target! }));
    }

    if (url.pathname === "/push" && request.method === "POST") {
      // Push over plain HTTPS — the WS push's fallback twin for networks
      // where the upgrade never completes. Same validation, same atomic
      // apply, same rows broadcast to live sockets; the ack is the response
      // body. LWW clocks make replayed batches apply zero ops, so
      // at-least-once delivery (including 0-RTT/early-data replays) is safe.
      const device = runner ?? url.searchParams.get("device") ?? "";
      // Pre-read cap (the WS path gets this for free from MAX_FRAME_BYTES):
      // a legitimate batch is bounded well under this by MAX_BATCH_OPS ×
      // MAX_OP_BYTES; anything larger only burns this room's own CPU.
      const declared = Number(request.headers.get("content-length") ?? "0");
      if (declared > 2 * 1024 * 1024) return json({ error: "too_large" }, 413);
      let frame: Record<string, unknown>;
      try {
        frame = (await request.json()) as Record<string, unknown>;
      } catch {
        return json({ error: "bad_push", message: "malformed body" }, 400);
      }
      const outcome = this.applyPushBatch(device, frame, runner);
      if (!outcome.ok) return json({ error: outcome.code, message: outcome.message }, 400);
      return json({
        batch: outcome.batch,
        seq: outcome.seq,
        applied: outcome.applied,
        ...(outcome.rejected.length > 0 ? { rejected: outcome.rejected } : {})
      });
    }

    // Webhook trigger channels (webhooks.ts): internal-only routes reached
    // through the Worker after auth (management) or R2 token-index lookup
    // (resolve). Runner tokens are rejected at the Worker and here.
    if (url.pathname === "/webhooks" || url.pathname.startsWith("/webhooks/")) {
      if (runner !== undefined) return json({ error: "forbidden" }, 403);
      return this.handleWebhookInternal(request, url);
    }

    if (url.pathname === "/reset" && request.method === "POST") {
      // Operator wipe. Recovery is automatic and lossless: every client
      // detects `state.seq < cursor` on its next hello and re-seeds the table
      // from its local rows with their ORIGINAL clocks (registry-core
      // rowToSeedOp) — the ws4 repair recipe, built in.
      this.sql.exec("DELETE FROM rows");
      this.sql.exec("DELETE FROM meta");
      this.unflushedOutcomes.clear();
      this.flushAt = undefined;
      for (const ws of this.ctx.getWebSockets()) {
        try {
          ws.close(4410, "registry reset");
        } catch {
          /* already gone */
        }
      }
      return json({ ok: true });
    }

    return json({ error: "not found" }, 404);
  }

  // ── Webhook channels (private table; webhooks.ts) ────────────────────────

  private readWebhookChannel(id: string): { channel: StoredWebhookChannel; tokenHash: string } | undefined {
    const raw = [
      ...this.sql.exec(
        "SELECT id, name, agent_id, token, token_hash, enabled, created_at, updated_at, last_triggered_at, trigger_count FROM webhook_channels WHERE id = ?",
        id
      )
    ][0];
    if (!raw) return undefined;
    return {
      channel: {
        id: raw.id as string,
        name: raw.name as string,
        agentId: raw.agent_id as string,
        token: raw.token as string,
        enabled: (raw.enabled as number) === 1,
        createdAt: raw.created_at as number,
        updatedAt: raw.updated_at as number,
        lastTriggeredAt: (raw.last_triggered_at as number | null) ?? null,
        triggerCount: raw.trigger_count as number
      },
      tokenHash: raw.token_hash as string
    };
  }

  private lookupAgentRow(agentId: string): {
    id: string;
    name: string;
    deviceId: string;
    chatId: string;
    state: string;
  } | undefined {
    const row = this.loadRow("agents", agentId);
    if (!row || row.deleted) return undefined;
    const deviceId = typeof row.fields.deviceId === "string" ? row.fields.deviceId : "";
    const chatId = typeof row.fields.chatId === "string" ? row.fields.chatId : "";
    const name = typeof row.fields.name === "string" ? row.fields.name : "";
    const state = typeof row.fields.state === "string" ? row.fields.state : "active";
    if (!deviceId || !chatId) return undefined;
    return { id: row.id, name, deviceId, chatId, state };
  }

  private async handleWebhookInternal(request: Request, url: URL): Promise<Response> {
    const parts = url.pathname.split("/").filter(Boolean);

    if (parts.length === 1 && request.method === "GET") {
      const rows = [
        ...this.sql.exec(
          "SELECT id, name, agent_id, token, enabled, created_at, updated_at, last_triggered_at, trigger_count FROM webhook_channels ORDER BY created_at ASC, id ASC"
        )
      ];
      const channels: StoredWebhookChannel[] = rows.map((raw) => ({
        id: raw.id as string,
        name: raw.name as string,
        agentId: raw.agent_id as string,
        token: raw.token as string,
        enabled: (raw.enabled as number) === 1,
        createdAt: raw.created_at as number,
        updatedAt: raw.updated_at as number,
        lastTriggeredAt: (raw.last_triggered_at as number | null) ?? null,
        triggerCount: raw.trigger_count as number
      }));
      return json({ channels });
    }

    if (parts.length === 1 && request.method === "POST") {
      const body = (await request.json().catch(() => null)) as {
        id?: string;
        name?: string;
        agentId?: string;
        token?: string;
        tokenHash?: string;
      } | null;
      if (!body?.id || !body.name || !body.agentId || !body.token || !body.tokenHash) {
        return json({ error: "bad_request", message: "Missing channel fields." }, 400);
      }
      const count = [...this.sql.exec("SELECT count(*) AS n FROM webhook_channels")][0]?.n as number;
      if (count >= MAX_CHANNELS_PER_USER) {
        return json({ error: "limit_reached", message: `At most ${MAX_CHANNELS_PER_USER} webhook channels per account.` }, 409);
      }
      const agent = this.lookupAgentRow(body.agentId);
      if (!agent || agent.state === "archived") {
        return json({ error: "agent_not_found", message: "Select an active agent for this channel." }, 404);
      }
      const now = Date.now();
      this.sql.exec(
        "INSERT INTO webhook_channels (id, name, agent_id, token, token_hash, enabled, created_at, updated_at, last_triggered_at, trigger_count) VALUES (?, ?, ?, ?, ?, 1, ?, ?, NULL, 0)",
        body.id,
        body.name,
        body.agentId,
        body.token,
        body.tokenHash,
        now,
        now
      );
      const created = this.readWebhookChannel(body.id);
      return json({ channel: created!.channel }, 201);
    }

    if (parts.length === 2 && parts[1] === "resolve" && request.method === "POST") {
      const body = (await request.json().catch(() => null)) as { channelId?: string; tokenHash?: string } | null;
      if (!body?.channelId || !body.tokenHash) {
        return json({ error: "not_found", message: "Unknown webhook channel." }, 404);
      }
      const found = this.readWebhookChannel(body.channelId);
      if (!found || !timingSafeEqualHex(found.tokenHash, body.tokenHash)) {
        return json({ error: "not_found", message: "Unknown webhook channel." }, 404);
      }
      if (!found.channel.enabled) {
        return json({ error: "channel_disabled", message: "This webhook channel is disabled." }, 409);
      }
      const agent = this.lookupAgentRow(found.channel.agentId);
      if (!agent || agent.state === "archived") {
        return json({ error: "agent_unavailable", message: "The target agent is no longer available." }, 409);
      }
      if (agent.state === "paused") {
        return json({ error: "agent_paused", message: "The target agent is paused." }, 409);
      }
      const now = Date.now();
      this.sql.exec(
        "UPDATE webhook_channels SET last_triggered_at = ?, trigger_count = trigger_count + 1 WHERE id = ?",
        now,
        found.channel.id
      );
      return json({
        channel: { id: found.channel.id, name: found.channel.name },
        agent: { id: agent.id, name: agent.name, deviceId: agent.deviceId, chatId: agent.chatId }
      });
    }

    const channelId = parts[1];
    if (!channelId) return json({ error: "not_found" }, 404);

    if (parts.length === 3 && parts[2] === "rotate" && request.method === "POST") {
      const found = this.readWebhookChannel(channelId);
      if (!found) return json({ error: "not_found", message: "Webhook channel not found." }, 404);
      const body = (await request.json().catch(() => null)) as { token?: string; tokenHash?: string } | null;
      if (!body?.token || !body.tokenHash) {
        return json({ error: "bad_request", message: "Missing token." }, 400);
      }
      const now = Date.now();
      this.sql.exec(
        "UPDATE webhook_channels SET token = ?, token_hash = ?, updated_at = ? WHERE id = ?",
        body.token,
        body.tokenHash,
        now,
        channelId
      );
      const updated = this.readWebhookChannel(channelId);
      return json({ channel: updated!.channel, previousTokenHash: found.tokenHash });
    }

    if (parts.length === 2 && request.method === "PATCH") {
      const found = this.readWebhookChannel(channelId);
      if (!found) return json({ error: "not_found", message: "Webhook channel not found." }, 404);
      const body = (await request.json().catch(() => null)) as {
        name?: string;
        agentId?: string;
        enabled?: boolean;
      } | null;
      if (!body) return json({ error: "bad_request", message: "Invalid patch body." }, 400);
      const nextName = body.name ?? found.channel.name;
      const nextAgentId = body.agentId ?? found.channel.agentId;
      const nextEnabled = body.enabled ?? found.channel.enabled;
      if (body.agentId !== undefined && body.agentId !== found.channel.agentId) {
        const agent = this.lookupAgentRow(body.agentId);
        if (!agent || agent.state === "archived") {
          return json({ error: "agent_not_found", message: "Select an active agent for this channel." }, 404);
        }
      }
      const now = Date.now();
      this.sql.exec(
        "UPDATE webhook_channels SET name = ?, agent_id = ?, enabled = ?, updated_at = ? WHERE id = ?",
        nextName,
        nextAgentId,
        nextEnabled ? 1 : 0,
        now,
        channelId
      );
      const updated = this.readWebhookChannel(channelId);
      return json({ channel: updated!.channel });
    }

    if (parts.length === 2 && request.method === "DELETE") {
      const found = this.readWebhookChannel(channelId);
      if (!found) return json({ error: "not_found", message: "Webhook channel not found." }, 404);
      this.sql.exec("DELETE FROM webhook_channels WHERE id = ?", channelId);
      return json({ deleted: true, previousTokenHash: found.tokenHash });
    }

    return json({ error: "not_found" }, 404);
  }

  // ── WebSocket protocol ────────────────────────────────────────────────────

  async webSocketMessage(ws: WebSocket, message: ArrayBuffer | string): Promise<void> {
    if (typeof message !== "string") {
      ws.close(1003, "text frames only");
      return;
    }
    if (message.length > MAX_FRAME_BYTES) {
      ws.close(1009, "frame too large");
      return;
    }
    let frame: Record<string, unknown>;
    try {
      frame = JSON.parse(message) as Record<string, unknown>;
    } catch {
      ws.close(1002, "bad json");
      return;
    }
    const state = ws.deserializeAttachment() as SocketState;
    switch (frame.t) {
      case "hello":
        this.handleHello(ws, state, frame);
        return;
      case "push":
        this.handlePush(ws, state, frame);
        return;
      case "presence":
        this.handlePresence(ws, state, frame);
        return;
      case "live":
        this.handleLive(ws, state, frame);
        return;
      case "probe":
        send(ws, { t: "probe-ok", seq: this.seq() });
        return;
      default:
        send(ws, { t: "error", code: "bad_frame", message: `unknown frame: ${String(frame.t)}` });
    }
  }

  async webSocketClose(ws: WebSocket): Promise<void> {
    // Rows are written synchronously on push; only queued ephemera to drop.
    this.pendingBeats.delete(ws);
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    this.pendingBeats.delete(ws);
  }

  private handleHello(ws: WebSocket, state: SocketState, frame: Record<string, unknown>): void {
    const cursor = typeof frame.cursor === "number" && frame.cursor >= 0 ? frame.cursor : null;
    if (state.runner === undefined && typeof frame.device === "string" && frame.device.length > 0) {
      state.device = frame.device;
    }
    state.ready = true;
    if (Array.isArray(frame.caps)) {
      state.caps = frame.caps.filter((c): c is string => typeof c === "string").slice(0, 16);
    } else {
      delete state.caps;
    }
    ws.serializeAttachment(state);
    const seq = this.seq();
    const gcFloor = this.gcFloor();
    // A cursor from before the tombstone-GC horizon may have missed purged
    // deletes; a cursor AHEAD of the server means the server lost state (a
    // reset/wipe) — both force `full`, and the client reacts by replacing
    // (former) or re-seeding the server (latter; see registry.rs). So does a
    // Cloud machine's cursor from before it saw every row (runnerBehind).
    const full = this.runnerBehind(state.runner, cursor, cursor === null || cursor < gcFloor || cursor > seq);
    const rows = this.visible(full || cursor === null ? this.rowsSince(0) : this.rowsSince(cursor), state.runner);
    const live = hasCap(state, CAP_LIVE);
    send(ws, {
      t: "state",
      seq,
      full,
      gcFloor,
      // A capable client applies `live` itself; an older one gets the
      // liveness folded into the rows it is about to replace anyway.
      rows: live ? rows : this.withLiveness(rows),
      presence: Object.fromEntries(this.presence),
      ...(live ? { live: Object.fromEntries(this.liveness), caps: [CAP_LIVE] } : {})
    });
  }

  // ── ephemera: presence + liveness ─────────────────────────────────────────

  /** An engine's "these runs are still alive" beat: `{at, chats}`. Only
   * session rows that exist, are live and are hosted by the sender count;
   * anything else is dropped silently (a stale id, a row another device
   * owns). Never persisted, never a seq bump. */
  private handleLive(ws: WebSocket, state: SocketState, frame: Record<string, unknown>): void {
    if (!state.ready || state.device === "") return;
    const at = typeof frame.at === "number" && Number.isFinite(frame.at) ? frame.at : Date.now();
    if (!Array.isArray(frame.chats) || frame.chats.length > MAX_LIVE_CHATS) {
      send(ws, { t: "error", code: "bad_frame", message: "live: chats must be a short array" });
      return;
    }
    const rows: Row[] = [];
    for (const chat of frame.chats) {
      if (typeof chat !== "string") continue;
      const row = this.loadRow("sessions", chat);
      if (!row || row.deleted || row.fields.deviceId !== state.device) continue;
      rows.push(row);
    }
    if (rows.length === 0) return;
    const beat: LiveBeat = { at, chats: rows.map((row) => row.id) };
    this.liveness.set(state.device, beat);
    for (const socket of this.ctx.getWebSockets()) {
      if (socket === ws) continue;
      const socketState = socket.deserializeAttachment() as SocketState | null;
      if (!socketState?.ready) continue;
      const visible = this.visible(rows, socketState.runner);
      if (visible.length === 0) continue;
      if (hasCap(socketState, CAP_LIVE)) {
        this.queueBeat(socket, (pending) => {
          pending.live[state.device] = { at, chats: visible.map((row) => row.id) };
        });
      } else {
        // Pre-capability reader: the only thing it understands is a row.
        // `seq` is the current seq, which `apply_rows` accepts as a no-move.
        send(socket, { t: "rows", seq: this.seq(), rows: this.withLiveness(visible) });
      }
    }
  }

  /** `rows` with each session's `updatedAt` raised to its host's liveness
   * beat — what a pre-capability reader needs to see to keep "Working" lit.
   * Copies; stored rows and their clocks are untouched. */
  private withLiveness(rows: Row[]): Row[] {
    if (this.liveness.size === 0) return rows;
    return rows.map((row) => {
      if (row.kind !== "sessions" || row.deleted) return row;
      const beat = typeof row.fields.deviceId === "string" ? this.liveness.get(row.fields.deviceId) : undefined;
      if (!beat || !beat.chats.includes(row.id)) return row;
      const current = typeof row.fields.updatedAt === "number" ? row.fields.updatedAt : 0;
      if (current >= beat.at) return row;
      return { ...row, fields: { ...row.fields, updatedAt: beat.at } };
    });
  }

  /** Record a presence beat and relay it: queued into the next `beat` for
   * capable sockets, a 1:1 `presence` frame for older ones. `from` (the
   * sender's socket, if any) is skipped — its own beat is not news. */
  private recordPresence(device: string, at: number, from: WebSocket | undefined): void {
    this.presence.set(device, at);
    for (const socket of this.ctx.getWebSockets()) {
      if (socket === from) continue;
      const socketState = socket.deserializeAttachment() as SocketState | null;
      if (!socketState?.ready) continue;
      if (hasCap(socketState, CAP_LIVE)) {
        this.queueBeat(socket, (pending) => {
          pending.presence[device] = at;
        });
      } else {
        send(socket, { t: "presence", device, at });
      }
    }
  }

  private queueBeat(socket: WebSocket, add: (pending: PendingBeat) => void): void {
    let pending = this.pendingBeats.get(socket);
    if (!pending) {
      pending = { presence: {}, live: {} };
      this.pendingBeats.set(socket, pending);
    }
    add(pending);
    this.beatTimer ??= setTimeout(() => this.flushBeats(), BEAT_WINDOW_MS);
  }

  private flushBeats(): void {
    this.beatTimer = undefined;
    const pending = [...this.pendingBeats];
    this.pendingBeats.clear();
    for (const [socket, beat] of pending) {
      const state = socket.deserializeAttachment() as SocketState | null;
      if (!state?.ready) continue;
      send(socket, { t: "beat", presence: beat.presence, live: beat.live });
    }
  }

  private handlePush(ws: WebSocket, state: SocketState, frame: Record<string, unknown>): void {
    if (!state.ready) {
      this.recordPush(state.device, false);
      send(ws, { t: "error", code: "bad_push", message: "hello first / malformed push" });
      return;
    }
    const outcome = this.applyPushBatch(state.device, frame, state.runner);
    if (!outcome.ok) {
      send(ws, { t: "error", code: outcome.code, message: outcome.message });
      return;
    }
    // Skipped runner ops are reported like invalid ones (error frames the
    // client logs and counts); the ack still retires the batch.
    for (const rejected of outcome.rejected.slice(0, 20)) {
      send(ws, { t: "error", code: "not_owner", message: `${rejected.kind}/${rejected.id}: ${rejected.error}` });
    }
    send(ws, {
      t: "ack",
      batch: outcome.batch,
      seq: outcome.seq,
      applied: outcome.applied,
      ...(outcome.rejected.length > 0 ? { rejected: outcome.rejected } : {})
    });
  }

  /** Validate + atomically apply one op batch and broadcast merged rows to
   * every ready socket -- shared by the WS push and the HTTP `POST /push`
   * fallback. The caller delivers the ack/error on its own transport.
   * `runner` (a Cloud device) is ownership-checked (registry-runner.ts): its
   * refused ops are skipped and reported in `rejected`, the rest applies. */
  private applyPushBatch(
    device: string,
    frame: Record<string, unknown>,
    runner?: string
  ):
    | { ok: false; code: string; message: string }
    | { ok: true; batch: string; seq: number; applied: number; rejected: RejectedOp[] } {
    const batch = typeof frame.batch === "string" ? frame.batch : "";
    if (batch === "" || !Array.isArray(frame.ops)) {
      this.recordPush(device, false);
      return { ok: false, code: "bad_push", message: "malformed push" };
    }
    const ops = frame.ops as WireOp[];
    if (ops.length === 0 || ops.length > MAX_BATCH_OPS) {
      this.recordPush(device, false);
      return { ok: false, code: "bad_push", message: `batch of ${ops.length} ops` };
    }
    for (const op of ops) {
      const invalid = validateOp(op);
      if (invalid) {
        // Reject the WHOLE batch: batches are transactional (cascade deletes)
        // and a client that builds one bad op is a client bug to surface, not
        // to partially apply. Rejections are attributed per device on /stats.
        this.recordPush(device, false);
        return { ok: false, code: "invalid_op", message: `${op.kind}/${op.id}: ${invalid}` };
      }
    }

    // Apply atomically: DO events are single-threaded and SQLite writes in an
    // event commit together, so a mid-batch crash never persists half a batch.
    const nextSeq = this.seq() + 1;
    const touched = new Map<string, Row>();
    /** Each touched session row as it was before this batch. */
    const sessionsBefore = new Map<string, Row | undefined>();
    let applied = 0;
    const rejected: RejectedOp[] = [];
    // Its reach, and its delegates as the batch starts (registry-runner.ts).
    const reach = runner === undefined ? undefined : this.runnerReach(runner);
    const children = runner === undefined ? undefined : this.runnerScope(runner).children;
    for (const op of ops) {
      const key = `${op.kind} ${op.id}`;
      const before = touched.get(key) ?? this.loadRow(op.kind, op.id);
      if (runner !== undefined) {
        const refusal = runnerOpRefusal(runner, before, op, reach!, children);
        if (refusal !== null) {
          rejected.push({ kind: op.kind, id: op.id, error: refusal });
          continue;
        }
      }
      if (op.kind === "sessions" && !sessionsBefore.has(op.id)) sessionsBefore.set(op.id, before);
      const { row, changed } = applyOp(before, op);
      if (!changed || row === undefined) continue;
      applied += 1;
      row.seq = nextSeq;
      touched.set(key, row);
    }
    if (applied > 0) {
      // The rows are the only thing a push must store: their seq IS the new
      // head (see `seq`). One event's writes commit together.
      for (const row of touched.values()) {
        this.saveRow(row);
        // A device gone: so is its full-resync record (runnerBehind).
        if (row.kind === "devices" && row.deleted) this.sql.exec("DELETE FROM meta WHERE key = ?", runnerSentKey(row.id));
      }
      // Rollback gate: a release that reads the stored seq must find it
      // current in every room before it runs (see env.ts).
      if (this.env.REGISTRY_ROOM_WRITE_THROUGH === "1") this.setMeta("seq", String(nextSeq));
      // The backup deadline is a day out and the flush recordPush arms is
      // sooner; the flush re-arms the alarm for the backup.
      this.markBackupDirty();
    }
    this.recordPush(device, true);
    if (rejected.length > 0) this.recordPush(device, false);
    const seq = applied > 0 ? nextSeq : this.seq();
    if (applied > 0) {
      // Merged full rows to EVERY ready socket (sender included -- its op may
      // have lost LWW, and the merged row is the truth it must display).
      // Rows go out BEFORE the ack so the sender's authoritative state is
      // current by the time the ack retires its optimistic pending batch --
      // no between-frames flicker window.
      const rows = [...touched.values()];
      // Each runner's view once per batch (an isolated one's scope is a scan).
      const views = new Map<string, RunnerView>();
      for (const socket of this.ctx.getWebSockets()) {
        const socketState = socket.deserializeAttachment() as SocketState | null;
        if (!socketState?.ready) continue;
        const runner = socketState.runner;
        let view: RunnerView | undefined;
        if (runner !== undefined) {
          view = views.get(runner) ?? this.runnerView(runner);
          views.set(runner, view);
        }
        // A runner still gets the frame (possibly empty) so its cursor
        // advances with the room's seq.
        send(socket, { t: "rows", seq, rows: this.visible(rows, runner, view) });
      }
      this.notifySessions(sessionsBefore, touched);
    }
    return { ok: true, batch, seq, applied, rejected };
  }

  // ── push notifications ───────────────────────────────────────────────────

  private pushTargets(): PushTarget[] {
    return [...this.sql.exec("SELECT device, token, environment, prefs FROM push_targets")].map((raw) => ({
      device: raw.device as string,
      token: raw.token as string,
      environment: (raw.environment as string) === "sandbox" ? "sandbox" : "production",
      prefs: parsePrefs(JSON.parse(raw.prefs as string))
    }));
  }

  /** Session rows that changed in a batch → the desktop's notifications
   * (done / needs input / failed), sent to every registered phone after the
   * batch commits. Best effort: a failed delivery is logged, never retried. */
  private notifySessions(before: Map<string, Row | undefined>, touched: Map<string, Row>): void {
    if (before.size === 0) return;
    const now = Date.now();
    const notes: Notification[] = [];
    for (const [chatId, prev] of before) {
      const next = touched.get(`sessions ${chatId}`);
      if (!next) continue;
      const category = notificationFor(prev, next, now);
      if (category === null) continue;
      const chat = chatForNotification(touched.get(`chats ${chatId}`) ?? this.loadRow("chats", chatId));
      if (chat === null) continue;
      notes.push({ chatId, title: chat.title, category });
    }
    if (notes.length === 0) return;
    const targets = this.pushTargets();
    const config = apnsConfig(this.env);
    const log: PushLogEntry[] = [];
    const sends: Array<() => Promise<void>> = [];
    for (const note of notes) {
      for (const target of targets) {
        if (!target.prefs[note.category]) continue;
        const entry: PushLogEntry = { at: now, chatId: note.chatId, category: note.category, device: target.device, result: "pending" };
        log.push(entry);
        if (config === undefined) {
          entry.result = "not configured";
          continue;
        }
        sends.push(async () => {
          try {
            const r = await sendApns(config, target.environment, target.token, apnsPayload(note.chatId, note.title, note.category), note.chatId);
            entry.result = r.reason ? `${r.status} ${r.reason}` : String(r.status);
            if (isDeadToken(r)) {
              this.sql.exec("DELETE FROM push_targets WHERE device = ? AND token = ?", target.device, target.token);
            }
          } catch (err) {
            entry.result = `error ${(err as Error).message}`;
          }
        });
      }
    }
    if (targets.length === 0) {
      for (const note of notes) log.push({ at: now, chatId: note.chatId, category: note.category, device: "", result: "no targets" });
    }
    // One stored write per batch that notifies: with deliveries to make, the
    // entries go in once they carry their results.
    if (sends.length > 0) {
      this.ctx.waitUntil(Promise.all(sends.map((send) => send())).then(() => this.appendPushLog(log)));
    } else {
      this.appendPushLog(log);
    }
  }

  /** Keep the last few deliveries; `updated` entries (same objects, results
   * filled in after sending) replace their pending copies. */
  private appendPushLog(entries: PushLogEntry[]): void {
    const log = JSON.parse(this.getMeta("pushLog") ?? "[]") as PushLogEntry[];
    this.setMeta("pushLog", JSON.stringify([...log, ...entries].slice(-PUSH_LOG_MAX)));
  }

  private handlePresence(ws: WebSocket, state: SocketState, frame: Record<string, unknown>): void {
    if (!state.ready || state.device === "") return;
    const at = typeof frame.at === "number" ? frame.at : Date.now();
    this.recordPresence(state.device, at, ws);
  }

  /** Per-device attribution on /stats. An accepted push is counted in
   * memory and stored by the flush, so its count and `lastOkAt` are best
   * effort: an object evicted before its flush (an idle room hibernates
   * within seconds) loses them. A rejection, the signal the 2026-08-05
   * incident was debugged by, is rare and stored at once with the rest. */
  private recordPush(device: string, ok: boolean): void {
    const key = device === "" ? "(unknown)" : device;
    const entry = this.unflushedOutcomes.get(key) ?? { ok: 0, rejected: 0, lastOkAt: 0 };
    if (ok) {
      entry.ok += 1;
      entry.lastOkAt = Date.now();
    } else {
      entry.rejected += 1;
    }
    this.unflushedOutcomes.set(key, entry);
    if (ok) {
      this.armFlush();
    } else {
      this.setMeta("pushOutcomes", JSON.stringify(this.mergedOutcomes()));
      this.unflushedOutcomes.clear();
    }
  }

  /** Stored push counts plus the ones still in memory. */
  private mergedOutcomes(): Record<string, PushOutcome> {
    const outcomes = JSON.parse(this.getMeta("pushOutcomes") ?? "{}") as Record<string, PushOutcome>;
    for (const [key, delta] of this.unflushedOutcomes) {
      const entry = outcomes[key] ?? { ok: 0, rejected: 0, lastOkAt: 0 };
      entry.ok += delta.ok;
      entry.rejected += delta.rejected;
      entry.lastOkAt = Math.max(entry.lastOkAt, delta.lastOkAt);
      outcomes[key] = entry;
    }
    return outcomes;
  }

  /** Arm the bookkeeping flush unless it already is. */
  private armFlush(): void {
    if (this.flushAt !== undefined) return;
    this.flushAt = Date.now() + BOOKKEEPING_FLUSH_MS;
    void this.scheduleAlarm();
  }

  /** Store what pushes only kept in memory: the seq copy older releases
   * read, and the accepted-push counts. Each only when it changed. */
  private flushBookkeeping(): void {
    const head = this.seq();
    if (head !== Number(this.getMeta("seq") ?? "0")) this.setMeta("seq", String(head));
    if (this.unflushedOutcomes.size > 0) {
      this.setMeta("pushOutcomes", JSON.stringify(this.mergedOutcomes()));
      this.unflushedOutcomes.clear();
    }
    this.flushAt = undefined;
  }

  /** Mark the table for the nightly backup, once per backup cycle: the flag
   * and its deadline only clear together, so a room with both is already
   * marked. */
  private markBackupDirty(): void {
    if (this.getMeta("backupDirty") !== "1") this.setMeta("backupDirty", "1");
    if (this.getMeta("backupDue") === undefined) this.setMeta("backupDue", String(Date.now() + DAY_MS));
  }

  /** The one durable alarm serves the bookkeeping flush and the nightly
   * backup: arm it for whichever is due first, unless it already is. */
  private async scheduleAlarm(): Promise<void> {
    const backup =
      this.getMeta("backupDirty") === "1" ? Number(this.getMeta("backupDue") ?? Date.now() + DAY_MS) : Infinity;
    const next = Math.min(backup, this.flushAt ?? Infinity);
    if (!Number.isFinite(next)) return;
    const existing = await this.ctx.storage.getAlarm();
    if (existing !== null && existing <= next) return;
    this.sql.alarm();
    await this.ctx.storage.setAlarm(next);
  }

  /** The flush, and once a day the tombstone GC + R2 backup of the table. */
  async alarm(): Promise<void> {
    this.flushBookkeeping();
    const due = Number(this.getMeta("backupDue") ?? "0");
    // A room marked by a release before the deadline existed has no
    // deadline: its alarm was armed for the backup, so back up now.
    if (this.getMeta("backupDirty") === "1" && due <= Date.now()) await this.backup();
    // Idle: nothing re-arms, and the chain stops.
    await this.scheduleAlarm();
  }

  private async backup(): Promise<void> {
    // 1. Tombstone GC. Raising gcFloor to the purged rows' max seq forces a
    //    full resync for any cursor that might have missed a purged delete.
    const horizon = Date.now() - TOMBSTONE_RETAIN_MS;
    const horizonHlc = `${String(horizon).padStart(13, "0")}-`;
    let purgedMaxSeq = 0;
    for (const raw of this.sql.exec(
      "SELECT seq FROM rows WHERE deleted = 1 AND del_hlc < ?",
      horizonHlc
    )) {
      purgedMaxSeq = Math.max(purgedMaxSeq, raw.seq as number);
    }
    if (purgedMaxSeq > 0) {
      this.sql.exec("DELETE FROM rows WHERE deleted = 1 AND del_hlc < ?", horizonHlc);
      this.setMeta("gcFloor", String(Math.max(this.gcFloor(), purgedMaxSeq)));
      this.setMeta("lastGcAt", String(Date.now()));
    }

    // 2. Nightly R2 backup — monotonic by seq, so a wiped-and-reseeding room
    //    can never replace the last good copy with a hollow one.
    const seq = this.seq();
    if (seq > Number(this.getMeta("backupSeq") ?? "0")) {
      const rows = this.rowsSince(0);
      await this.env.BLOBS.put(
        `backup/registry/${this.ctx.id.toString()}/latest.json`,
        JSON.stringify({ seq, at: Date.now(), rows })
      );
      this.setMeta("backupSeq", String(seq));
    }
    this.setMeta("backupDirty", "0");
    this.sql.exec("DELETE FROM meta WHERE key = 'backupDue'");
  }
}

const hasCap = (state: SocketState, cap: string): boolean => state.caps?.includes(cap) ?? false;

const send = (ws: WebSocket, frame: Record<string, unknown>): void => {
  try {
    ws.send(JSON.stringify(frame));
  } catch {
    /* socket already gone; hibernation API cleans it up */
  }
};

const json = (value: unknown, status = 200): Response =>
  new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" }
  });
