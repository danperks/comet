import { SELF } from "cloudflare:test";
import { describe, expect, it } from "vitest";

/** Every binary frame a socket receives, buffered from the moment it is
 * accepted: the room may speak before a test starts listening. */
const inboxes = new WeakMap<WebSocket, { frames: Uint8Array[]; waiting?: (frame: Uint8Array) => void }>();
function listen(ws: WebSocket) {
  const inbox: { frames: Uint8Array[]; waiting?: (frame: Uint8Array) => void } = { frames: [] };
  inboxes.set(ws, inbox);
  // The test client gets Blobs; read them in arrival order.
  let order = Promise.resolve();
  ws.addEventListener("message", event => {
    const data = event.data as Blob | ArrayBuffer;
    order = order.then(async () => {
      const frame = new Uint8Array(data instanceof Blob ? await data.arrayBuffer() : data);
      const waiting = inbox.waiting;
      if (waiting) { inbox.waiting = undefined; waiting(frame); } else inbox.frames.push(frame);
    });
  });
}
function nextBinary(ws: WebSocket): Promise<Uint8Array> {
  const inbox = inboxes.get(ws)!;
  const queued = inbox.frames.shift();
  if (queued) return Promise.resolve(queued);
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("relay frame timed out")), 2000);
    inbox.waiting = frame => { clearTimeout(timeout); resolve(frame); };
  });
}
function closed(ws: WebSocket): Promise<number> {
  return new Promise(resolve => ws.addEventListener("close", event => resolve(event.code), { once: true }));
}
async function join(user: string, session: string, role: "host" | "viewer", org = "org") {
  const response = await SELF.fetch(`https://test/screen/${session}/ws?role=${role}`, {
    headers: { authorization: `Bearer ${user}@${org}`, upgrade: "websocket", "x-zeron-auth-user": "spoofed" }
  });
  expect(response.status).toBe(101);
  const ws = response.webSocket!;
  listen(ws);
  ws.accept();
  return ws;
}
const presence = (count: number) => {
  const frame = new Uint8Array(5);
  frame[0] = 0x10;
  new DataView(frame.buffer).setUint32(1, count);
  return frame;
};

describe("screen relay room on workerd", () => {
  it("refuses callers without a bearer and bad roles", async () => {
    const anonymous = await SELF.fetch("https://test/screen/s1/ws?role=viewer", { headers: { upgrade: "websocket" } });
    expect(anonymous.status).toBe(401);
    const badRole = await SELF.fetch("https://test/screen/s1/ws?role=admin", { headers: { authorization: "Bearer u@org", upgrade: "websocket" } });
    expect(badRole.status).toBe(400);
    const notUpgrade = await SELF.fetch("https://test/screen/s1/ws?role=host", { headers: { authorization: "Bearer u@org" } });
    expect(notUpgrade.status).toBe(426);
  });

  it("tells the host how many viewers it has, and relays bytes both ways", async () => {
    const user = crypto.randomUUID();
    const host = await join(user, "share", "host");
    expect(await nextBinary(host)).toEqual(presence(0));

    const joined = nextBinary(host);
    const viewer = await join(user, "share", "viewer");
    expect(await joined).toEqual(presence(1));

    // Viewer → host: a Hello control frame passes through untouched.
    const hello = new Uint8Array([0x01, 5, 116, 111, 107]);
    const atHost = nextBinary(host);
    viewer.send(hello);
    expect(await atHost).toEqual(hello);

    // Host → every viewer: a whole video frame.
    const second = await join(user, "share", "viewer");
    expect(await nextBinary(host)).toEqual(presence(2));
    const video = new Uint8Array([0x03, ...new Array(64).fill(7)]);
    const atFirst = nextBinary(viewer);
    const atSecond = nextBinary(second);
    host.send(video);
    expect(await atFirst).toEqual(video);
    expect(await atSecond).toEqual(video);

    // A socket may not forge presence.
    const forged = closed(second);
    second.send(presence(99));
    expect(await forged).toBe(1008);
    expect(await nextBinary(host)).toEqual(presence(1));

    const left = nextBinary(host);
    viewer.close(1000, "done");
    expect(await left).toEqual(presence(0));
    host.close();
  });

  it("keeps other accounts out of a share and closes viewers when the host leaves", async () => {
    const user = crypto.randomUUID();
    const host = await join(user, "mine", "host");
    await nextBinary(host);
    // Same session id, another user: a different room, so the host sees no one.
    const stranger = await join(`${user}-other`, "mine", "viewer");
    const viewer = await join(user, "mine", "viewer");
    expect(await nextBinary(host)).toEqual(presence(1));

    const viewerClosed = closed(viewer);
    host.close(1000, "share over");
    expect(await viewerClosed).toBe(1001);
    stranger.close();
  });

  it("replaces a stale host without dropping viewers", async () => {
    const user = crypto.randomUUID();
    const first = await join(user, "again", "host");
    await nextBinary(first);
    const viewer = await join(user, "again", "viewer");
    await nextBinary(first);
    const replaced = closed(first);
    const second = await join(user, "again", "host");
    expect(await nextBinary(second)).toEqual(presence(1));
    expect(await replaced).toBe(1000);
    const frame = new Uint8Array([0x02, 4, 0, 0, 0, 0, 0, 0, 0, 1]);
    const atViewer = nextBinary(viewer);
    second.send(frame);
    expect(await atViewer).toEqual(frame);
    viewer.close();
    second.close();
  });
});
