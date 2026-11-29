import { AUTH_USER_HEADER, type Env } from "./env";

const ID = /^[A-Za-z0-9_-]{1,128}$/;
const HOST = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.localhost$/;
const MAX_MESSAGE = 1024 * 1024;
/** Maximum binary frame size forwarded over the WSS relay fallback (Mux frames are <= 8197 bytes). */
export const MAX_RELAY_FRAME = 256 * 1024;
/** How long an unpaired relay session waits for the second peer before expiring. */
export const RELAY_PAIR_TIMEOUT_MS = 15_000;
/** How long a paired relay socket may stay silent before the alarm reclaims it. */
export const RELAY_IDLE_MS = 60_000;
/** Maximum concurrent pending or active relay sessions in one user's room. */
const RELAY_SESSION_LIMIT = 16;

type SignalAttachment = {
  kind?: "signal";
  device: string;
  connection: string;
  connected: number;
  lastSeen: number;
  budgetAt: number;
  messages: number;
  /** A Cloud machine: publishes its own services, answers who contacted it. */
  publisher?: boolean;
  /** Publisher only: the devices that signaled it (the only ones it may answer). */
  peers?: string[];
};
type RelayAttachment = {
  kind: "relay";
  session: string;
  role: "host" | "viewer";
  device: string;
  connected: number;
  lastSeen: number;
  paired: boolean;
};
type Attachment = SignalAttachment | RelayAttachment;

/** Set by the Worker for runner bearers (stripped from every request first). */
export const PREVIEW_PUBLISHER_HEADER = "x-zeron-preview-publisher";
/** Set by the Worker when a user's device joins to finish a provider sign-in. */
export const PREVIEW_SIGN_IN_HEADER = "x-zeron-preview-sign-in";
/** Devices one user keeps in the room at once. */
const DEVICE_LIMIT = 16;
/** A sign-in's callback rides this room, so it gets in past
 * DEVICE_LIMIT (a user's idle Cloud machines and phones fill it) up to
 * this ceiling, which only bounds the object's resources. */
const SIGN_IN_DEVICE_LIMIT = 64;

/** Whether a device may join a room holding `connected` sockets. Its own
 * reconnect replaces its old socket and always gets in. */
export function previewAdmits(connected: number, reconnecting: boolean, signIn: boolean): boolean {
  return reconnecting || connected < (signIn ? SIGN_IN_DEVICE_LIMIT : DEVICE_LIMIT);
}
type Service = Record<string, string | number | boolean>;

export function previewCatalog(value: unknown, device: string): Service[] | undefined {
  if (!Array.isArray(value) || value.length > 256) return;
  const ids = new Set<string>();
  const output: Service[] = [];
  for (const item of value) {
    if (!item || typeof item !== "object" || Array.isArray(item)) return;
    const s = item as Record<string, unknown>;
    const strings = ["id", "projectId", "projectName", "projectCwd", "deviceId", "deviceName", "hostname", "name", "cwd"];
    if (!strings.every(k => typeof s[k] === "string" && (s[k] as string).length <= (k === "cwd" || k === "projectCwd" ? 4096 : 128))) return;
    if (s.deviceId !== device || !ID.test(s.id as string) || ids.has(s.id as string) || !HOST.test(s.hostname as string)) return;
    if (!Number.isInteger(s.port) || (s.port as number) < 1 || (s.port as number) > 65535 || !Number.isSafeInteger(s.pid) || (s.pid as number) < 1 || !Number.isSafeInteger(s.startedAt) || (s.startedAt as number) < 0 || typeof s.zeronOwned !== "boolean") return;
    if (s.chatId !== undefined && (typeof s.chatId !== "string" || s.chatId.length > 128)) return;
    ids.add(s.id as string);
    const clean: Service = {};
    for (const key of [...strings, "port", "pid", "startedAt", "zeronOwned"]) clean[key] = s[key] as string | number | boolean;
    if (s.chatId !== undefined) clean.chatId = s.chatId as string;
    output.push(clean);
  }
  return output;
}
export function previewSignal(value: unknown): object | undefined {
  if (!value || typeof value !== "object") return;
  const s = value as Record<string, unknown>;
  if (typeof s.session !== "string" || !ID.test(s.session)) return;
  if ((s.kind === "connect" || s.kind === "relay") && s.sdp === undefined) return { kind: s.kind, session: s.session };
  if ((s.kind !== "offer" && s.kind !== "answer") || !s.sdp || typeof s.sdp !== "object") return;
  const desc = s.sdp as Record<string, unknown>;
  if (desc.type !== s.kind || typeof desc.sdp !== "string" || desc.sdp.length > 65536 || !desc.sdp.startsWith("v=0\r\n") || !desc.sdp.includes("a=fingerprint:sha-256 ")) return;
  return { kind: s.kind, session: s.session, sdp: { type: desc.type, sdp: desc.sdp } };
}

/** One authenticated user's devices in one organization. Handles presence,
 * service metadata, SDP/ICE coordination, and authenticated WSS relay fallback
 * pairing when direct WebRTC cannot connect. */
export class PreviewRoom {
  constructor(private state: DurableObjectState, _env: Env) {
    state.storage.sql.exec("CREATE TABLE IF NOT EXISTS preview_catalog (device TEXT PRIMARY KEY, services TEXT NOT NULL)");
    state.storage.sql.exec("CREATE TABLE IF NOT EXISTS preview_relay_sessions (session TEXT PRIMARY KEY, viewer TEXT NOT NULL, host TEXT NOT NULL, created_at INTEGER NOT NULL)");
    state.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }
  async fetch(request: Request): Promise<Response> {
    if (!request.headers.get(AUTH_USER_HEADER)) return new Response("Unauthorized", { status: 401 });
    if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") return new Response("Expected WebSocket", { status: 426 });
    const url = new URL(request.url);
    if (url.pathname === "/relay") return this.fetchRelay(request, url);
    const device = url.searchParams.get("device") ?? "";
    if (!ID.test(device)) return new Response("Invalid device", { status: 400 });
    const existing = this.sockets().find(ws => this.signalInfo(ws).device === device);
    const signIn = request.headers.get(PREVIEW_SIGN_IN_HEADER) === "1";
    if (!previewAdmits(this.sockets().length, !!existing, signIn)) return new Response("Device limit reached", { status: 429 });
    if (existing) { existing.serializeAttachment({ ...this.signalInfo(existing), device: "" }); existing.close(1000, "Device reconnected"); }
    this.state.storage.sql.exec("DELETE FROM preview_catalog WHERE device = ?", device);
    const pair = new WebSocketPair();
    const [client, server] = Object.values(pair);
    this.state.acceptWebSocket(server);
    const now = Date.now();
    const publisher = request.headers.get(PREVIEW_PUBLISHER_HEADER) === "1";
    server.serializeAttachment({
      kind: "signal",
      device,
      connection: crypto.randomUUID(),
      connected: now,
      lastSeen: now,
      budgetAt: now,
      messages: 0,
      ...(publisher ? { publisher, peers: [] } : {})
    } satisfies SignalAttachment);
    this.broadcast({ type: "catalog", device, services: [] }, server);
    // A publisher never receives the other devices' services.
    for (const other of publisher ? [] : this.sockets()) {
      const peer = this.signalInfo(other).device;
      if (peer && peer !== device) this.send(server, { type: "catalog", device: peer, services: this.catalog(peer) });
    }
    await this.scheduleAlarm(now);
    return new Response(null, { status: 101, webSocket: client });
  }
  private async fetchRelay(request: Request, url: URL): Promise<Response> {
    const session = url.searchParams.get("session") ?? "";
    const role = url.searchParams.get("role") ?? "";
    const device = url.searchParams.get("device") ?? "";
    if (!ID.test(session)) return new Response("Invalid session", { status: 400 });
    if (role !== "host" && role !== "viewer") return new Response("Invalid role", { status: 400 });
    if (!ID.test(device)) return new Response("Invalid device", { status: 400 });
    const publisher = request.headers.get(PREVIEW_PUBLISHER_HEADER) === "1";
    if (publisher && role !== "host") return new Response("Forbidden", { status: 403 });
    const now = Date.now();
    const row = this.state.storage.sql
      .exec<{ viewer: string; host: string; created_at: number }>(
        "SELECT viewer, host, created_at FROM preview_relay_sessions WHERE session = ?",
        session
      )
      .toArray()[0];
    if (!row) return new Response("Unknown relay session", { status: 404 });
    if (now - row.created_at > RELAY_PAIR_TIMEOUT_MS) {
      this.state.storage.sql.exec("DELETE FROM preview_relay_sessions WHERE session = ?", session);
      for (const stale of this.relaySockets(session)) this.dropRelay(stale, 1000, "Relay pairing timed out");
      return new Response("Relay session expired", { status: 410 });
    }
    const expected = role === "viewer" ? row.viewer : row.host;
    if (expected !== device) return new Response("Forbidden", { status: 403 });
    const existing = this.relaySockets(session);
    if (existing.some(ws => this.relayInfo(ws).role === role)) {
      return new Response("Relay role already connected", { status: 409 });
    }
    if (this.relaySockets().length >= RELAY_SESSION_LIMIT * 2) {
      return new Response("Relay limit reached", { status: 429 });
    }
    const peer = existing.find(ws => this.relayInfo(ws).role !== role);
    const pair = new WebSocketPair();
    const [client, server] = Object.values(pair);
    this.state.acceptWebSocket(server);
    const paired = !!peer;
    server.serializeAttachment({
      kind: "relay",
      session,
      role,
      device,
      connected: now,
      lastSeen: now,
      paired,
    } satisfies RelayAttachment);
    if (peer) {
      peer.serializeAttachment({ ...this.relayInfo(peer), paired: true, lastSeen: now });
      this.state.storage.sql.exec("DELETE FROM preview_relay_sessions WHERE session = ?", session);
      try {
        peer.send("ready");
        server.send("ready");
      } catch {
        this.dropRelay(server, 1011, "Relay peer disconnected");
        return new Response(null, { status: 101, webSocket: client });
      }
    }
    await this.scheduleAlarm(now);
    return new Response(null, { status: 101, webSocket: client });
  }
  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    const raw = this.info(ws);
    if (!raw) return;
    if (raw.kind === "relay") {
      if (!raw.session) return;
      if (typeof message === "string") { this.dropRelay(ws, 1003, "Binary relay frames only"); return; }
      if (message.byteLength === 0 || message.byteLength > MAX_RELAY_FRAME) { this.dropRelay(ws, 1009, "Relay frame too large"); return; }
      if (!raw.paired) { this.dropRelay(ws, 1008, "Relay not paired"); return; }
      raw.lastSeen = Date.now(); ws.serializeAttachment(raw);
      const peer = this.relaySockets(raw.session).find(other => other !== ws);
      if (!peer) { this.dropRelay(ws, 1001, "Relay peer disconnected"); return; }
      try { peer.send(message); } catch { this.dropRelay(peer, 1011, "Relay peer stalled"); }
      return;
    }
    const info = raw;
    if (!info.device) return;
    if (typeof message !== "string" || new TextEncoder().encode(message).byteLength > MAX_MESSAGE) { ws.close(1008, "Signaling messages only"); return; }
    const now = Date.now();
    if (now - info.budgetAt > 10000) { info.budgetAt = now; info.messages = 0; }
    if (++info.messages > 120) { ws.close(1008, "Signaling rate exceeded"); return; }
    info.lastSeen = now; ws.serializeAttachment(info);
    let value: Record<string, unknown>;
    try { value = JSON.parse(message); } catch { ws.close(1008, "Invalid signaling JSON"); return; }
    if (!value || typeof value !== "object") { ws.close(1008, "Invalid signaling message"); return; }
    if (value.type === "catalog") {
      const services = previewCatalog(value.services, info.device);
      if (!services) { ws.close(1008, "Invalid preview catalog"); return; }
      this.state.storage.sql.exec("INSERT OR REPLACE INTO preview_catalog(device, services) VALUES (?, ?)", info.device, JSON.stringify(services));
      this.broadcast({ type: "catalog", device: info.device, services }, ws);
    } else if (value.type === "signal" && typeof value.to === "string" && ID.test(value.to) && value.to !== info.device) {
      const signal = previewSignal(value.signal) as { kind?: string; session?: string } | undefined;
      if (!signal) { ws.close(1008, "Invalid preview signaling"); return; }
      // A publisher only responds to a device that contacted it (an offer or
      // answer, whichever the pairing order asks of it); it never starts a
      // pairing or relay (a user's computer proxies its localhost services).
      if (info.publisher && (signal.kind === "connect" || signal.kind === "relay" || !(info.peers ?? []).includes(value.to))) {
        ws.close(1008, "A Cloud machine only answers preview requests");
        return;
      }
      const target = this.sockets().find(peer => this.signalInfo(peer).device === value.to);
      if (target) {
        if (signal.kind === "relay" && signal.session) {
          this.state.storage.sql.exec("DELETE FROM preview_relay_sessions WHERE created_at < ?", now - RELAY_PAIR_TIMEOUT_MS);
          const pending = this.state.storage.sql
            .exec<{ count: number }>("SELECT COUNT(*) AS count FROM preview_relay_sessions")
            .toArray()[0]?.count ?? 0;
          const activePairs = Math.ceil(this.relaySockets().length / 2);
          const exists = this.state.storage.sql
            .exec<{ session: string }>("SELECT session FROM preview_relay_sessions WHERE session = ?", signal.session)
            .toArray().length > 0 || this.relaySockets(signal.session).length > 0;
          if (exists || pending + activePairs >= RELAY_SESSION_LIMIT) {
            ws.close(1008, "Relay session limit reached");
            return;
          }
          this.state.storage.sql.exec(
            "INSERT INTO preview_relay_sessions(session, viewer, host, created_at) VALUES (?, ?, ?, ?)",
            signal.session,
            info.device,
            value.to,
            now
          );
          await this.scheduleAlarm(now);
        }
        const peer = this.signalInfo(target);
        if (peer.publisher && !(peer.peers ?? []).includes(info.device)) {
          target.serializeAttachment({ ...peer, peers: [...(peer.peers ?? []), info.device].slice(-32) });
        }
        this.send(target, { type: "signal", from: info.device, signal });
      } else this.send(ws, { type: "gone", device: value.to });
    } else { ws.close(1008, "Unsupported preview message"); }
  }
  async webSocketClose(ws: WebSocket): Promise<void> {
    if (this.info(ws)?.kind === "relay") this.removeRelay(ws);
    else await this.remove(ws);
  }
  async webSocketError(ws: WebSocket): Promise<void> {
    if (this.info(ws)?.kind === "relay") this.removeRelay(ws);
    else await this.remove(ws);
  }
  async alarm(): Promise<void> {
    const now = Date.now();
    for (const ws of this.sockets()) {
      const info = this.signalInfo(ws);
      const pong = this.state.getWebSocketAutoResponseTimestamp(ws)?.getTime() ?? 0;
      // Periodic reconnect obtains a fresh access token. A half-open device
      // disappears promptly, including after this object hibernates.
      if (now - Math.max(info.lastSeen, pong) > 45000 || now - info.connected > 15 * 60000) {
        await this.remove(ws); ws.close(1000, "Refresh device presence");
      }
    }
    for (const ws of this.relaySockets()) {
      const info = this.relayInfo(ws);
      const pong = this.state.getWebSocketAutoResponseTimestamp(ws)?.getTime() ?? 0;
      if (!info.paired && now - info.connected > RELAY_PAIR_TIMEOUT_MS) {
        this.dropRelay(ws, 1000, "Relay pairing timed out");
      } else if (now - Math.max(info.lastSeen, pong) > RELAY_IDLE_MS) {
        this.dropRelay(ws, 1000, "Relay idle");
      }
    }
    this.state.storage.sql.exec("DELETE FROM preview_relay_sessions WHERE created_at < ?", now - RELAY_PAIR_TIMEOUT_MS);
    await this.scheduleAlarm(now);
  }
  private async scheduleAlarm(now: number): Promise<void> {
    const pendingRow = this.state.storage.sql
      .exec<{ created_at: number }>("SELECT MIN(created_at) AS created_at FROM preview_relay_sessions")
      .toArray()[0];
    const hasPending = pendingRow?.created_at != null;
    const hasUnpaired = this.relaySockets().some(ws => !this.relayInfo(ws).paired);
    if (hasPending || hasUnpaired) {
      const earliest = hasPending ? pendingRow.created_at + RELAY_PAIR_TIMEOUT_MS : now + RELAY_PAIR_TIMEOUT_MS;
      await this.state.storage.setAlarm(Math.max(now + 1000, Math.min(now + RELAY_PAIR_TIMEOUT_MS, earliest)));
      return;
    }
    if (this.sockets().length > 0 || this.relaySockets().length > 0) {
      await this.state.storage.setAlarm(now + 30000);
    }
  }
  private catalog(device: string): Service[] {
    const row = this.state.storage.sql.exec<{ services: string }>("SELECT services FROM preview_catalog WHERE device = ?", device).toArray()[0];
    return row ? JSON.parse(row.services) as Service[] : [];
  }
  private sockets(): WebSocket[] {
    return this.state.getWebSockets().filter(ws => {
      const info = this.info(ws);
      return !!info && info.kind !== "relay" && !!info.device;
    });
  }
  private relaySockets(session?: string): WebSocket[] {
    return this.state.getWebSockets().filter(ws => {
      const info = this.info(ws);
      return !!info && info.kind === "relay" && !!info.session && (!session || info.session === session);
    });
  }
  private info(ws: WebSocket): Attachment | undefined { return ws.deserializeAttachment() as Attachment | undefined; }
  private signalInfo(ws: WebSocket): SignalAttachment { return ws.deserializeAttachment() as SignalAttachment; }
  private relayInfo(ws: WebSocket): RelayAttachment { return ws.deserializeAttachment() as RelayAttachment; }
  private send(ws: WebSocket, value: object): void { try { ws.send(JSON.stringify(value)); } catch { ws.close(1011, "Signaling disconnected"); } }
  /** To every device but `except`, never to a publisher (it sees no one's services or presence). */
  private broadcast(value: object, except: WebSocket): void {
    for (const ws of this.sockets()) if (ws !== except && !this.signalInfo(ws).publisher) this.send(ws, value);
  }
  private dropRelay(ws: WebSocket, code: number, reason: string): void {
    this.removeRelay(ws);
    try { ws.close(code, reason); } catch { /* already closed */ }
  }
  private removeRelay(ws: WebSocket): void {
    const info = this.info(ws);
    if (!info || info.kind !== "relay" || !info.session) return;
    const session = info.session;
    ws.serializeAttachment({ ...info, session: "" });
    this.state.storage.sql.exec("DELETE FROM preview_relay_sessions WHERE session = ?", session);
    for (const other of this.relaySockets(session)) {
      if (other === ws) continue;
      const otherInfo = this.relayInfo(other);
      other.serializeAttachment({ ...otherInfo, session: "" });
      try { other.close(1001, "Relay peer disconnected"); } catch { /* already closed */ }
    }
  }
  private async remove(ws: WebSocket): Promise<void> {
    const info = this.info(ws);
    if (!info || info.kind === "relay" || !info.device) return;
    const device = info.device; ws.serializeAttachment({ ...info, device: "" });
    this.state.storage.sql.exec("DELETE FROM preview_catalog WHERE device = ?", device);
    this.broadcast({ type: "gone", device }, ws);
  }
}
