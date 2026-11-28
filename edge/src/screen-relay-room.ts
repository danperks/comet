import type { Verified } from "./auth";
import { AUTH_USER_HEADER, ROOM_KIND_HEADER, type Env } from "./env";

/**
 * Screen-share relay (`GET /screen/:sessionId/ws?role=host|viewer`): the
 * fallback for a viewer whose direct QUIC dial cannot reach the host (5G
 * CGNAT, symmetric NAT, a firewall that drops inbound UDP). One host socket
 * and any number of viewer sockets per share; bytes only, in the screen
 * wire's relay framing (`zeron_screen_wire::RelayFrame`):
 *
 *   0x01 control · 0x02 datagram · 0x03 whole video frame — passed through
 *   0x10 u32be viewerCount — minted here, to the host only
 *
 * Host frames fan out to every viewer; viewer frames go to the host. The
 * host streams nothing while the count is zero, so a share whose viewers all
 * made it direct costs no relay bytes. The session token inside the frames
 * is the host's to check; this room only checks the edge bearer.
 */

const ID = /^[A-Za-z0-9_-]{1,128}$/;
/** A whole keyframe rides one message. */
const MAX_MESSAGE = 8 * 1024 * 1024;
const VIEWER_LIMIT = 8;
/** Presence frame tag (room → host). Never accepted from a socket. */
export const SCREEN_RELAY_PRESENCE = 0x10;
const IDLE_MS = 60_000;

type Role = "host" | "viewer";
type Attachment = { role: Role | ""; lastSeen: number };

export function screenRelayPresence(viewers: number): Uint8Array {
  const frame = new Uint8Array(5);
  frame[0] = SCREEN_RELAY_PRESENCE;
  new DataView(frame.buffer).setUint32(1, viewers >>> 0);
  return frame;
}

/** Route identity comes exclusively from verified claims: a share's room is
 * its owner's (`screen1/{org}/{user}/{session}`), so another account can
 * never join it, whatever session id it names. */
export function screenRelayRoute(
  request: Request,
  env: Pick<Env, "SCREEN_RELAY">,
  auth: Verified,
  url: URL
): Promise<Response> | Response | undefined {
  const parts = url.pathname.split("/").filter(Boolean);
  if (parts[0] !== "screen" || parts.length !== 3 || !ID.test(parts[1]) || parts[2] !== "ws") return;
  if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
    return new Response(JSON.stringify({ error: "expected websocket" }), { status: 426, headers: { "content-type": "application/json" } });
  }
  const role = url.searchParams.get("role");
  if (role !== "host" && role !== "viewer") return new Response("Invalid role", { status: 400 });
  const room = env.SCREEN_RELAY.get(env.SCREEN_RELAY.idFromName(`screen1/${auth.orgId ?? "-"}/${auth.userId}/${parts[1]}`));
  const headers = new Headers(request.headers);
  headers.delete(ROOM_KIND_HEADER);
  headers.set(AUTH_USER_HEADER, auth.userId);
  return room.fetch(new Request(`https://screen-relay/ws?role=${role}`, { method: request.method, headers }));
}

export class ScreenRelayRoom {
  constructor(private state: DurableObjectState, _env: Env) {
    state.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  async fetch(request: Request): Promise<Response> {
    if (!request.headers.get(AUTH_USER_HEADER)) return new Response("Unauthorized", { status: 401 });
    if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") return new Response("Expected WebSocket", { status: 426 });
    const role = new URL(request.url).searchParams.get("role");
    if (role !== "host" && role !== "viewer") return new Response("Invalid role", { status: 400 });
    if (role === "viewer" && this.sockets("viewer").length >= VIEWER_LIMIT) return new Response("Viewer limit reached", { status: 429 });
    if (role === "host") {
      // A reconnecting host replaces the stale one.
      for (const stale of this.sockets("host")) {
        stale.serializeAttachment({ ...this.info(stale), role: "" });
        try { stale.close(1000, "Host reconnected"); } catch { /* already closed */ }
      }
    }
    const [client, server] = Object.values(new WebSocketPair());
    this.state.acceptWebSocket(server);
    server.serializeAttachment({ role, lastSeen: Date.now() } satisfies Attachment);
    if (role === "host") this.send(server, screenRelayPresence(this.sockets("viewer").length));
    else this.presence();
    await this.state.storage.setAlarm(Date.now() + IDLE_MS / 2);
    return new Response(null, { status: 101, webSocket: client });
  }

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    const info = this.info(ws);
    if (!info?.role) return;
    if (typeof message === "string") { ws.close(1003, "Binary relay frames only"); return; }
    if (message.byteLength === 0 || message.byteLength > MAX_MESSAGE) { this.drop(ws, 1009, "Bad relay frame"); return; }
    if (new Uint8Array(message)[0] === SCREEN_RELAY_PRESENCE) { this.drop(ws, 1008, "Presence is the room's"); return; }
    info.lastSeen = Date.now(); ws.serializeAttachment(info);
    if (info.role === "host") {
      // A viewer that cannot take a frame is dropped, never waited on.
      for (const viewer of this.sockets("viewer")) {
        try { viewer.send(message); } catch { this.drop(viewer, 1011, "Viewer stalled"); }
      }
    } else {
      for (const host of this.sockets("host")) this.send(host, message);
    }
  }

  async webSocketClose(ws: WebSocket): Promise<void> { this.remove(ws); }
  async webSocketError(ws: WebSocket): Promise<void> { this.remove(ws); }

  async alarm(): Promise<void> {
    const now = Date.now();
    for (const ws of this.sockets()) {
      const info = this.info(ws);
      const pong = this.state.getWebSocketAutoResponseTimestamp(ws)?.getTime() ?? 0;
      if (now - Math.max(info.lastSeen, pong) > IDLE_MS) this.drop(ws, 1000, "Idle");
    }
    if (this.sockets().length) await this.state.storage.setAlarm(now + IDLE_MS / 2);
  }

  private sockets(role?: Role): WebSocket[] {
    return this.state.getWebSockets().filter(ws => {
      const info = this.info(ws);
      return info?.role && (!role || info.role === role);
    });
  }
  private info(ws: WebSocket): Attachment { return ws.deserializeAttachment() as Attachment; }
  private send(ws: WebSocket, frame: ArrayBuffer | Uint8Array): void {
    try { ws.send(frame); } catch { this.drop(ws, 1011, "Relay disconnected"); }
  }
  /** Forget `ws` (and tell the host its viewers changed) before closing it. */
  private drop(ws: WebSocket, code: number, reason: string): void {
    this.remove(ws);
    try { ws.close(code, reason); } catch { /* already closed */ }
  }
  private remove(ws: WebSocket): void {
    const info = this.info(ws);
    if (!info?.role) return;
    ws.serializeAttachment({ ...info, role: "" });
    if (info.role === "viewer") { this.presence(); return; }
    // The share's host is gone: its viewers have nothing left to watch.
    if (!this.sockets("host").length) {
      for (const viewer of this.sockets("viewer")) {
        viewer.serializeAttachment({ ...this.info(viewer), role: "" });
        try { viewer.close(1001, "Host left"); } catch { /* already closed */ }
      }
    }
  }
  private presence(): void {
    const frame = screenRelayPresence(this.sockets("viewer").length);
    for (const host of this.sockets("host")) this.send(host, frame);
  }
}
