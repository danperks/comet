/**
 * Registry ephemera on the wire (docs/ios-energy-profile-2026-11.md F4):
 * an engine's 15 s heartbeat is a `live` beat the room relays as a small
 * `beat` frame to clients that declared the capability, folds into a
 * synthesized `rows` frame for clients that did not, and never persists.
 */
import { describe, expect, it } from "vitest";
import { encodeHlc, type Op } from "../../src/registry-core";
import { BEAT_WINDOW_MS } from "../../src/registry-room";
import { call, newUser, userBearer } from "./cloud-helpers";

const rand = () => crypto.randomUUID().slice(0, 8);
let clock = 0;
const hlc = (device: string) => encodeHlc(Date.now(), clock++, device);
const upsert = (kind: string, id: string, set: Op["set"], device: string): Op => ({ kind, id, op: "upsert", set, hlc: hlc(device) });

type Frame = Record<string, unknown> & { t: string };
type WireRow = { kind: string; id: string; seq: number; deleted: boolean; fields: Record<string, unknown> };

/** A registry socket that records every frame (and its wire size). */
async function socket(bearer: string, device: string, caps?: string[]) {
  const response = await call("GET", `/registry/org1/ws?device=${device}`, bearer, undefined, { upgrade: "websocket" });
  expect(response.status).toBe(101);
  const ws = response.webSocket!;
  ws.accept();
  const frames: Frame[] = [];
  const bytes: number[] = [];
  ws.addEventListener("message", (event) => {
    frames.push(JSON.parse(event.data as string) as Frame);
    bytes.push((event.data as string).length);
  });
  ws.send(JSON.stringify({ t: "hello", device, ...(caps ? { caps } : {}) }));
  await expect.poll(() => frames.some((f) => f.t === "state")).toBe(true);
  const state = frames.find((f) => f.t === "state")!;
  return {
    ws,
    device,
    frames,
    bytes,
    state,
    of: (t: string) => frames.filter((f) => f.t === t),
    sizeOf: (t: string) => bytes.filter((_, i) => frames[i]!.t === t),
    send: (frame: Record<string, unknown>) => ws.send(JSON.stringify(frame)),
    close: () => ws.close()
  };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, BEAT_WINDOW_MS * 2));
const pull = async (bearer: string, query = "") =>
  (await (await call("GET", `/registry/org1/rows${query}`, bearer)).json()) as {
    seq: number; rows: WireRow[]; caps?: string[]; live?: Record<string, { at: number; chats: string[] }>;
  };

/** A user whose engine hosts one running chat. */
async function world() {
  const u = newUser("live");
  const bearer = userBearer(u);
  const engine = `mac-${rand()}`;
  const chat = `chat-${rand()}`;
  const startedAt = Date.now() - 60_000;
  const reply = await call("POST", `/registry/org1/push?device=${engine}`, bearer, {
    batch: `b-${rand()}`,
    ops: [
      upsert("devices", engine, { name: "MacBook" }, engine),
      upsert("chats", chat, { deviceId: engine, title: "Build it" }, engine),
      upsert("sessions", chat, {
        chatId: chat, deviceId: engine, status: "working", startedAt, updatedAt: startedAt,
        lastCompletedTurn: null, lastTurnOutcome: null, terminalActivity: null, runningSubagents: 0
      }, engine)
    ]
  });
  expect(reply.status).toBe(200);
  return { bearer, engine, chat, startedAt };
}

describe("liveness beats", () => {
  it("reach capable readers as a beat and older readers as a synthesized row, without touching the stored row", async () => {
    const { bearer, engine, chat, startedAt } = await world();
    const host = await socket(bearer, engine, ["live"]);
    const phone = await socket(bearer, `ios-${rand()}`, ["live"]);
    const legacy = await socket(bearer, `old-${rand()}`);
    expect(host.state.caps).toEqual(["live"]);
    expect(legacy.state.caps).toBeUndefined();
    const seqBefore = host.state.seq as number;

    const at = Date.now();
    host.send({ t: "live", at, chats: [chat] });

    await expect.poll(() => phone.of("beat").length, { timeout: 3000 }).toBe(1);
    expect(phone.of("beat")[0]).toEqual({ t: "beat", presence: {}, live: { [engine]: { at, chats: [chat] } } });
    await expect.poll(() => legacy.of("rows").length, { timeout: 3000 }).toBe(1);
    const synthesized = legacy.of("rows")[0] as { seq: number; rows: WireRow[] };
    expect(synthesized.seq).toBe(seqBefore);
    expect(synthesized.rows.map((r) => [r.kind, r.id, r.fields.updatedAt])).toEqual([["sessions", chat, at]]);
    // The host's own beat is not news to it.
    expect(host.of("beat")).toEqual([]);
    expect(host.of("rows")).toEqual([]);

    // Nothing persisted: seq unchanged, stored updatedAt unchanged; a
    // capable puller gets the beat alongside, an older one the fold.
    const capable = await pull(bearer, "?caps=live");
    expect(capable.seq).toBe(seqBefore);
    expect(capable.rows.find((r) => r.kind === "sessions")!.fields.updatedAt).toBe(startedAt);
    expect(capable.live).toEqual({ [engine]: { at, chats: [chat] } });
    expect(capable.caps).toEqual(["live"]);
    const older = await pull(bearer);
    expect(older.rows.find((r) => r.kind === "sessions")!.fields.updatedAt).toBe(at);
    expect(older.live).toBeUndefined();

    // The whole point: bytes. One heartbeat as a beat vs as the row it
    // used to be (the legacy frame is exactly that row).
    const beatBytes = phone.sizeOf("beat")[0]!;
    const rowBytes = legacy.sizeOf("rows")[0]!;
    console.info(`registry heartbeat: beat ${beatBytes} B vs row ${rowBytes} B`);
    expect(beatBytes * 3).toBeLessThan(rowBytes);

    // A late joiner sees the beat in its hello (capable) or folded (older).
    const late = await socket(bearer, `late-${rand()}`, ["live"]);
    expect(late.state.live).toEqual({ [engine]: { at, chats: [chat] } });
    const lateLegacy = await socket(bearer, `late-old-${rand()}`);
    expect((lateLegacy.state.rows as WireRow[]).find((r) => r.kind === "sessions")!.fields.updatedAt).toBe(at);
    for (const s of [host, phone, legacy, late, lateLegacy]) s.close();
  });

  it("only counts the sender's own live rows", async () => {
    const { bearer, engine, chat } = await world();
    const other = await socket(bearer, `other-${rand()}`, ["live"]);
    const phone = await socket(bearer, `ios-${rand()}`, ["live"]);
    // Another device cannot vouch for the engine's run; unknown chats and
    // junk are dropped silently.
    other.send({ t: "live", at: Date.now(), chats: [chat, "nope"] });
    await settle();
    expect(phone.of("beat")).toEqual([]);
    // Deleted rows do not come back to life through a beat.
    const host = await socket(bearer, engine, ["live"]);
    host.send({ t: "push", batch: `b-${rand()}`, ops: [{ kind: "sessions", id: chat, op: "delete", hlc: hlc(engine) }] });
    await expect.poll(() => host.of("ack").length).toBe(1);
    host.send({ t: "live", at: Date.now(), chats: [chat] });
    await settle();
    expect(phone.of("beat")).toEqual([]);
    // Too many chats is a malformed frame, not a crash.
    host.send({ t: "live", at: Date.now(), chats: Array.from({ length: 201 }, (_, i) => `c${i}`) });
    await expect.poll(() => host.of("error").length).toBe(1);
    for (const s of [other, phone, host]) s.close();
  });

  it("coalesces presence into one beat for capable readers and keeps 1:1 relays for older ones", async () => {
    const { bearer } = await world();
    const phone = await socket(bearer, `ios-${rand()}`, ["live"]);
    const legacy = await socket(bearer, `old-${rand()}`);
    const a = await socket(bearer, `a-${rand()}`, ["live"]);
    const b = await socket(bearer, `b-${rand()}`);
    const at = Date.now();
    a.send({ t: "presence", at });
    b.send({ t: "presence", at: at + 1 });
    await expect.poll(() => legacy.of("presence").length, { timeout: 3000 }).toBe(2);
    await expect.poll(() => phone.of("beat").length, { timeout: 3000 }).toBe(1);
    await settle();
    expect(phone.of("beat")).toHaveLength(1);
    expect(phone.of("beat")[0]!.presence).toEqual({ [a.device]: at, [b.device]: at + 1 });
    expect(phone.of("presence")).toEqual([]);
    // Senders never hear their own beat echoed.
    expect(a.of("beat").map((f) => Object.keys(f.presence as object))).toEqual([[b.device]]);
    for (const s of [phone, legacy, a, b]) s.close();
  });
});
