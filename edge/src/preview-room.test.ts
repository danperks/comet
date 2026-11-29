import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AUTH_USER_HEADER, type Env } from "./env";
import { previewRoute } from "./preview-route";
import {
  MAX_RELAY_FRAME,
  PreviewRoom,
  RELAY_PAIR_TIMEOUT_MS,
  previewAdmits,
  previewCatalog,
  previewSignal,
} from "./preview-room";
const service = { id: "service", projectId: "project", projectName: "app", projectCwd: "/work/app", deviceId: "device", deviceName: "Laptop", hostname: "laptop.app.localhost", name: "Vite", cwd: "/work/app", port: 5173, pid: 123, startedAt: 1000, zeronOwned: true };

class FakeWebSocket {
  attachment: unknown;
  sent: Array<string | ArrayBuffer> = [];
  closed?: { code: number; reason: string };
  serializeAttachment(value: unknown) { this.attachment = structuredClone(value); }
  deserializeAttachment() { return this.attachment; }
  send(data: string | ArrayBuffer) {
    if (this.closed) throw new Error("closed");
    this.sent.push(data);
  }
  close(code = 1000, reason = "") { this.closed = { code, reason }; }
}

function createRoomHarness() {
  const sockets: FakeWebSocket[] = [];
  const catalog = new Map<string, string>();
  const relaySessions = new Map<string, { session: string; viewer: string; host: string; created_at: number }>();
  let alarmAt: number | null = null;
  const sql = {
    exec(query: string, ...args: unknown[]) {
      const q = query.trim();
      if (q.startsWith("CREATE TABLE")) return { toArray: () => [] };
      if (q.startsWith("DELETE FROM preview_catalog WHERE device = ?")) {
        catalog.delete(args[0] as string);
        return { toArray: () => [] };
      }
      if (q.startsWith("INSERT OR REPLACE INTO preview_catalog")) {
        catalog.set(args[0] as string, args[1] as string);
        return { toArray: () => [] };
      }
      if (q.startsWith("SELECT services FROM preview_catalog WHERE device = ?")) {
        const services = catalog.get(args[0] as string);
        return { toArray: () => (services ? [{ services }] : []) };
      }
      if (q.startsWith("DELETE FROM preview_relay_sessions WHERE created_at < ?")) {
        const cutoff = args[0] as number;
        for (const [key, row] of relaySessions) if (row.created_at < cutoff) relaySessions.delete(key);
        return { toArray: () => [] };
      }
      if (q.startsWith("DELETE FROM preview_relay_sessions WHERE session = ?")) {
        relaySessions.delete(args[0] as string);
        return { toArray: () => [] };
      }
      if (q.startsWith("SELECT COUNT(*) AS count FROM preview_relay_sessions")) {
        return { toArray: () => [{ count: relaySessions.size }] };
      }
      if (q.startsWith("SELECT session FROM preview_relay_sessions WHERE session = ?")) {
        const row = relaySessions.get(args[0] as string);
        return { toArray: () => (row ? [{ session: row.session }] : []) };
      }
      if (q.startsWith("SELECT viewer, host, created_at FROM preview_relay_sessions WHERE session = ?")) {
        const row = relaySessions.get(args[0] as string);
        return { toArray: () => (row ? [row] : []) };
      }
      if (q.startsWith("SELECT MIN(created_at) AS created_at FROM preview_relay_sessions")) {
        let min: number | null = null;
        for (const row of relaySessions.values()) min = min === null ? row.created_at : Math.min(min, row.created_at);
        return { toArray: () => [{ created_at: min }] };
      }
      if (q.startsWith("INSERT INTO preview_relay_sessions")) {
        const [session, viewer, host, created_at] = args as [string, string, string, number];
        relaySessions.set(session, { session, viewer, host, created_at });
        return { toArray: () => [] };
      }
      throw new Error(`Unhandled SQL in test harness: ${q}`);
    },
  };
  const state = {
    storage: {
      sql,
      setAlarm: async (ts: number) => { alarmAt = ts; },
    },
    setWebSocketAutoResponse: () => {},
    getWebSocketAutoResponseTimestamp: () => null,
    acceptWebSocket: (ws: FakeWebSocket) => { sockets.push(ws); },
    getWebSockets: () => sockets.filter(ws => !ws.closed),
  } as unknown as DurableObjectState;
  const origPair = (globalThis as Record<string, unknown>).WebSocketPair;
  const origPairReq = (globalThis as Record<string, unknown>).WebSocketRequestResponsePair;
  const origResponse = globalThis.Response;
  (globalThis as Record<string, unknown>).WebSocketPair = class {
    0 = new FakeWebSocket();
    1 = new FakeWebSocket();
  };
  (globalThis as Record<string, unknown>).WebSocketRequestResponsePair = class {
    constructor(public request: string, public response: string) {}
  };
  // Node's Response rejects status 101; return a minimal Response-like object for upgrades.
  globalThis.Response = class extends origResponse {
    private _status?: number;
    private _ws: WebSocket | null = null;
    constructor(body?: BodyInit | null, init?: ResponseInit & { webSocket?: WebSocket | null }) {
      if (init?.status === 101) {
        super(null, { status: 200 });
        this._status = 101;
        this._ws = init.webSocket ?? null;
      } else {
        super(body, init);
      }
    }
    override get status(): number { return this._status ?? super.status; }
    override get webSocket(): WebSocket | null { return this._ws; }
  } as unknown as typeof Response;
  const room = new PreviewRoom(state, {} as Env);
  return {
    room,
    sockets,
    relaySessions,
    getAlarm: () => alarmAt,
    restore() {
      (globalThis as Record<string, unknown>).WebSocketPair = origPair;
      (globalThis as Record<string, unknown>).WebSocketRequestResponsePair = origPairReq;
      globalThis.Response = origResponse;
    },
    async connectSignal(device: string) {
      const res = await room.fetch(new Request(`https://preview/ws?device=${device}`, {
        headers: { [AUTH_USER_HEADER]: "user-1", upgrade: "websocket" },
      }));
      expect(res.status).toBe(101);
      return sockets[sockets.length - 1];
    },
    async connectRelay(session: string, role: string, device: string, headers: Record<string, string> = {}) {
      const res = await room.fetch(new Request(`https://preview/relay?session=${session}&role=${role}&device=${device}`, {
        headers: { [AUTH_USER_HEADER]: "user-1", upgrade: "websocket", ...headers },
      }));
      return { res, ws: res.status === 101 ? sockets[sockets.length - 1] : undefined };
    },
  };
}

describe("preview coordinator admission", () => {
  it("accepts bounded service metadata and strips extra fields", () => {
    expect(previewCatalog([{ ...service, body: "not application traffic" }], "device")).toEqual([service]);
    expect(previewCatalog([{ ...service, chatId: "chat" }], "device")).toEqual([{ ...service, chatId: "chat" }]);
    for (const change of [{ deviceId: "spoofed" }, { hostname: "example.com" }, { hostname: "x.y.localhost.evil.test" }, { port: 0 }, { pid: -1 }, { cwd: "x".repeat(4097) }, { chatId: 7 }, { chatId: "x".repeat(129) }]) expect(previewCatalog([{ ...service, ...change }], "device")).toBeUndefined();
    expect(previewCatalog([service, service], "device")).toBeUndefined();
    expect(previewCatalog(Array(257).fill(service), "device")).toBeUndefined();
  });
  it("only relays pairing, relay requests, and authenticated SDP/ICE, never proxy frames", () => {
    const sdp = "v=0\r\na=fingerprint:sha-256 AA:BB\r\na=candidate:1 1 udp 1 127.0.0.1 1234 typ host\r\n";
    expect(previewSignal({ kind: "offer", session: "pair", sdp: { type: "offer", sdp }, body: "ignored" })).toEqual({ kind: "offer", session: "pair", sdp: { type: "offer", sdp } });
    expect(previewSignal({ kind: "connect", session: "pair" })).toEqual({ kind: "connect", session: "pair" });
    expect(previewSignal({ kind: "relay", session: "rel-1" })).toEqual({ kind: "relay", session: "rel-1" });
    for (const value of [{ kind: "DATA", session: "pair" }, { kind: "relay", session: "rel-1", sdp: { type: "offer", sdp } }, { kind: "offer", session: "pair", sdp: { type: "answer", sdp } }, { kind: "offer", session: "pair", sdp: { type: "offer", sdp: "HTTP/1.1 200 OK" } }]) expect(previewSignal(value)).toBeUndefined();
  });
  it("admits a device finishing a provider sign-in past the device limit", () => {
    expect(previewAdmits(15, false, false)).toBe(true);
    expect(previewAdmits(16, false, false)).toBe(false);
    expect(previewAdmits(16, true, false)).toBe(true);
    expect(previewAdmits(16, false, true)).toBe(true);
    expect(previewAdmits(63, false, true)).toBe(true);
    expect(previewAdmits(64, false, true)).toBe(false);
  });
});

describe("preview WSS relay fallback", () => {
  let harness: ReturnType<typeof createRoomHarness>;
  beforeEach(() => { harness = createRoomHarness(); });
  afterEach(() => { harness.restore(); vi.useRealTimers(); });

  it("pairs viewer and host relay sockets and forwards binary frames bidirectionally", async () => {
    const viewerSig = await harness.connectSignal("iphone");
    const hostSig = await harness.connectSignal("dan-srv");
    hostSig.sent.length = 0;

    await harness.room.webSocketMessage(
      viewerSig as unknown as WebSocket,
      JSON.stringify({ type: "signal", to: "dan-srv", signal: { kind: "relay", session: "sess-1" } })
    );
    expect(JSON.parse(hostSig.sent[0] as string)).toEqual({
      type: "signal",
      from: "iphone",
      signal: { kind: "relay", session: "sess-1" },
    });

    const { res: vRes, ws: viewerRelay } = await harness.connectRelay("sess-1", "viewer", "iphone");
    expect(vRes.status).toBe(101);
    expect(viewerRelay!.sent).toEqual([]);

    const { res: hRes, ws: hostRelay } = await harness.connectRelay("sess-1", "host", "dan-srv");
    expect(hRes.status).toBe(101);
    expect(viewerRelay!.sent).toEqual(["ready"]);
    expect(hostRelay!.sent).toEqual(["ready"]);
    expect(harness.relaySessions.size).toBe(0);

    const reqFrame = new Uint8Array([1, 0, 0, 0, 1, 0x70, 0x72]).buffer;
    const respFrame = new Uint8Array([9, 0, 0, 0, 1]).buffer;
    await harness.room.webSocketMessage(viewerRelay as unknown as WebSocket, reqFrame);
    expect(hostRelay!.sent[1]).toBe(reqFrame);
    await harness.room.webSocketMessage(hostRelay as unknown as WebSocket, respFrame);
    expect(viewerRelay!.sent[1]).toBe(respFrame);
  });

  it("rejects unauthorized, wrong-session, wrong-device, duplicate-role, and oversized frames", async () => {
    const viewerSig = await harness.connectSignal("iphone");
    await harness.connectSignal("dan-srv");

    // Missing auth header.
    const noAuth = await harness.room.fetch(new Request("https://preview/relay?session=s1&role=viewer&device=iphone", {
      headers: { upgrade: "websocket" },
    }));
    expect(noAuth.status).toBe(401);

    // Unknown session.
    const unknown = await harness.connectRelay("no-such-session", "viewer", "iphone");
    expect(unknown.res.status).toBe(404);

    await harness.room.webSocketMessage(
      viewerSig as unknown as WebSocket,
      JSON.stringify({ type: "signal", to: "dan-srv", signal: { kind: "relay", session: "sess-2" } })
    );

    // Wrong device claiming viewer or host role.
    expect((await harness.connectRelay("sess-2", "viewer", "intruder")).res.status).toBe(403);
    expect((await harness.connectRelay("sess-2", "host", "iphone")).res.status).toBe(403);

    const { ws: viewerRelay } = await harness.connectRelay("sess-2", "viewer", "iphone");
    // Duplicate viewer role.
    expect((await harness.connectRelay("sess-2", "viewer", "iphone")).res.status).toBe(409);

    const { ws: hostRelay } = await harness.connectRelay("sess-2", "host", "dan-srv");
    // Oversized binary frame drops sender and closes peer.
    await harness.room.webSocketMessage(
      viewerRelay as unknown as WebSocket,
      new Uint8Array(MAX_RELAY_FRAME + 1).buffer
    );
    expect(viewerRelay!.closed?.code).toBe(1009);
    expect(hostRelay!.closed?.code).toBe(1001);
  });

  it("propagates disconnect and cleans up pending relay slots on timeout", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-11-29T00:00:00Z"));
    const viewerSig = await harness.connectSignal("iphone");
    await harness.connectSignal("dan-srv");

    // 1. Disconnect propagation after pairing.
    await harness.room.webSocketMessage(
      viewerSig as unknown as WebSocket,
      JSON.stringify({ type: "signal", to: "dan-srv", signal: { kind: "relay", session: "sess-close" } })
    );
    const { ws: viewerRelay } = await harness.connectRelay("sess-close", "viewer", "iphone");
    const { ws: hostRelay } = await harness.connectRelay("sess-close", "host", "dan-srv");
    await harness.room.webSocketClose(viewerRelay as unknown as WebSocket);
    expect(hostRelay!.closed?.code).toBe(1001);

    // 2. Unpaired relay slot expires via alarm after RELAY_PAIR_TIMEOUT_MS.
    await harness.room.webSocketMessage(
      viewerSig as unknown as WebSocket,
      JSON.stringify({ type: "signal", to: "dan-srv", signal: { kind: "relay", session: "sess-timeout" } })
    );
    const { ws: waiting } = await harness.connectRelay("sess-timeout", "viewer", "iphone");
    vi.advanceTimersByTime(RELAY_PAIR_TIMEOUT_MS + 1000);
    await harness.room.alarm();
    expect(waiting!.closed?.code).toBe(1000);
    expect(harness.relaySessions.size).toBe(0);
  });

  it("enforces org and role checks in previewRoute", async () => {
    const stub = { fetch: vi.fn(async () => new Response("ok")) };
    const env = { PREVIEW_ROOMS: { idFromName: (n: string) => n, get: () => stub } } as unknown as Pick<Env, "PREVIEW_ROOMS">;

    const wrongOrg = await previewRoute(
      new Request("https://edge/preview/other/relay?session=s1&role=viewer&device=iphone", { headers: { upgrade: "websocket" } }),
      env,
      { kind: "user", userId: "u1", orgId: "org1" } as never
    );
    expect(wrongOrg!.status).toBe(403);

    const runnerAsViewer = await previewRoute(
      new Request("https://edge/preview/org1/relay?session=s1&role=viewer&device=cloud-1", { headers: { upgrade: "websocket" } }),
      env,
      { kind: "runner", userId: "u1", orgId: "org1", deviceId: "cloud-1" } as never
    );
    expect(runnerAsViewer!.status).toBe(403);

    const badRole = await previewRoute(
      new Request("https://edge/preview/org1/relay?session=s1&role=admin&device=iphone", { headers: { upgrade: "websocket" } }),
      env,
      { kind: "user", userId: "u1", orgId: "org1" } as never
    );
    expect(badRole!.status).toBe(400);
  });
});
