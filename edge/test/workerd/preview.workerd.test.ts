import { SELF, env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
function next(ws: WebSocket): Promise<Record<string, any>> {
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("signaling timed out")), 2000);
    ws.addEventListener("message", event => { clearTimeout(timeout); resolve(JSON.parse(event.data as string)); }, { once: true });
  });
}
async function connect(user: string, device: string, org = "org") {
  const response = await SELF.fetch(`https://test/preview/${org}/ws?device=${device}`, { headers: { authorization: `Bearer ${user}@${org}`, upgrade: "websocket", "x-zeron-auth-user": "spoofed" } });
  expect(response.status).toBe(101); const ws = response.webSocket!; ws.accept(); return ws;
}
function nextRaw(ws: WebSocket): Promise<string | ArrayBuffer> {
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("relay timed out")), 2000);
    ws.addEventListener("message", event => {
      clearTimeout(timeout);
      const data = event.data as string | Blob | ArrayBuffer;
      if (data instanceof Blob) {
        void data.arrayBuffer().then(resolve, reject);
      } else {
        resolve(data);
      }
    }, { once: true });
  });
}
function closed(ws: WebSocket): Promise<CloseEvent> {
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("close timed out")), 2000);
    ws.addEventListener("close", event => { clearTimeout(timeout); resolve(event); }, { once: true });
  });
}
async function connectRelay(user: string, session: string, role: string, device: string, org = "org") {
  const response = await SELF.fetch(
    `https://test/preview/${org}/relay?session=${session}&role=${role}&device=${device}`,
    { headers: { authorization: `Bearer ${user}@${org}`, upgrade: "websocket" } }
  );
  return response;
}
describe("authenticated preview coordination on workerd", () => {
  it("checks organization membership before routing", async () => {
    expect((await SELF.fetch("https://test/preview/foreign/ws?device=a", { headers: { authorization: "Bearer user@org", upgrade: "websocket" } })).status).toBe(403);
    expect((await SELF.fetch("https://test/preview/org/ws?device=a", { headers: { upgrade: "websocket" } })).status).toBe(401);
    expect((await SELF.fetch("https://test/preview/foreign/relay?session=s1&role=viewer&device=a", { headers: { authorization: "Bearer user@org", upgrade: "websocket" } })).status).toBe(403);
    expect((await SELF.fetch("https://test/preview/org/relay?session=s1&role=viewer&device=a", { headers: { upgrade: "websocket" } })).status).toBe(401);
  });
  it("stamps sender identity, isolates users, removes departed devices and rejects bytes", async () => {
    const user = crypto.randomUUID(); const a = await connect(user, "a");
    const aCatalog = next(a); const b = await connect(user, "b"); const bCatalog = next(b);
    expect((await aCatalog).device).toBe("b"); expect((await bCatalog).device).toBe("a");
    const other = await connect(`${user}-other`, "b");
    const received = next(b);
    a.send(JSON.stringify({ type: "signal", to: "b", from: "spoofed", signal: { kind: "connect", session: "session" } }));
    expect(await received).toEqual({ type: "signal", from: "a", signal: { kind: "connect", session: "session" } });
    const room = env.PREVIEW_ROOMS.get(env.PREVIEW_ROOMS.idFromName(`preview1/org/${user}`));
    await runInDurableObject(room, (_instance, state) => { expect(state.getWebSockets().length).toBe(2); });
    const gone = next(a); b.send(new Uint8Array([1,2,3]));
    // The close handshake completes before presence is removed.
    await new Promise<void>(resolve => b.addEventListener("close", () => resolve(), { once: true }));
    b.close(); expect((await gone).type).toBe("gone");
    a.close(); other.close();
  });
  it("pairs authenticated relay sockets, forwards binary frames, and propagates close", async () => {
    const user = crypto.randomUUID();
    const viewer = await connect(user, "iphone");
    const vCat = next(viewer);
    const host = await connect(user, "dan-srv");
    const hCat = next(host);
    await vCat; await hCat;

    // Unknown session rejected.
    expect((await connectRelay(user, "unknown", "viewer", "iphone")).status).toBe(404);

    const sig = next(host);
    viewer.send(JSON.stringify({ type: "signal", to: "dan-srv", signal: { kind: "relay", session: "rel-1" } }));
    expect(await sig).toEqual({ type: "signal", from: "iphone", signal: { kind: "relay", session: "rel-1" } });

    // Wrong device rejected.
    expect((await connectRelay(user, "rel-1", "viewer", "other")).status).toBe(403);

    const vResp = await connectRelay(user, "rel-1", "viewer", "iphone");
    expect(vResp.status).toBe(101);
    const vRelay = vResp.webSocket!; vRelay.accept();
    const vReady = nextRaw(vRelay);

    const hResp = await connectRelay(user, "rel-1", "host", "dan-srv");
    expect(hResp.status).toBe(101);
    const hRelay = hResp.webSocket!; hRelay.accept();
    const hReady = nextRaw(hRelay);

    expect(await vReady).toBe("ready");
    expect(await hReady).toBe("ready");

    const toHost = nextRaw(hRelay);
    vRelay.send(new Uint8Array([1, 2, 3, 4]));
    expect(new Uint8Array((await toHost) as ArrayBuffer)).toEqual(new Uint8Array([1, 2, 3, 4]));

    const toViewer = nextRaw(vRelay);
    hRelay.send(new Uint8Array([9, 8, 7]));
    expect(new Uint8Array((await toViewer) as ArrayBuffer)).toEqual(new Uint8Array([9, 8, 7]));

    const hostClosed = closed(hRelay);
    vRelay.close(1000, "done");
    expect((await hostClosed).code).toBe(1001);
    hRelay.close();
    viewer.close();
    host.close();
  });
});
