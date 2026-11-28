/**
 * chat2 live relay batching and attachment (docs/ios-energy-profile-2026-11.md
 * F5): a streaming host's ~120 ms commits reach a `rows`-capable reader as
 * one frame per window, an older reader as one `row` per commit, and a
 * detached reader not at all until it attaches and asks. (Upstream's relay
 * layer is a different thing: chat-relay.workerd.test.ts.)
 */
import { describe, expect, it } from "vitest";
import { CAP_ROWS, decodeFrame, encodeFrame, FRAME, MAX_ROWS_PER_FRAME, type Frame } from "../../src/chat-frames";
import { RELAY_FLUSH_BYTES, RELAY_WINDOW_MS } from "../../src/chat-room";
import { call, newUser, userBearer } from "./cloud-helpers";

const rand = () => crypto.randomUUID().slice(0, 8);
const settle = (ms = RELAY_WINDOW_MS * 2) => new Promise((resolve) => setTimeout(resolve, ms));

interface Opts {
  caps?: string[];
  attached?: boolean;
}

/** A chat2 socket that records every frame (and its wire size). */
async function socket(bearer: string, chat: string, device: string, opts: Opts = {}) {
  const response = await call("GET", `/chat2/${chat}/ws?device=${device}`, bearer, undefined, { upgrade: "websocket" });
  expect(response.status).toBe(101);
  const ws = response.webSocket!;
  ws.accept();
  ws.binaryType = "arraybuffer";
  const frames: Frame[] = [];
  const bytes: number[] = [];
  ws.addEventListener("message", (event) => {
    const data = new Uint8Array(event.data as ArrayBuffer);
    frames.push(decodeFrame(data)!);
    bytes.push(data.byteLength);
  });
  const send = (type: (typeof FRAME)[keyof typeof FRAME], header: Record<string, unknown>, payload?: Uint8Array) => {
    const frame = encodeFrame(type, header, payload);
    ws.send(frame.buffer.slice(frame.byteOffset, frame.byteOffset + frame.byteLength) as ArrayBuffer);
  };
  send(FRAME.hello, {
    device,
    cursor: 0,
    ...(opts.caps ? { caps: opts.caps } : {}),
    ...(opts.attached === undefined ? {} : { attached: opts.attached })
  });
  await expect.poll(() => frames.some((f) => f.type === FRAME.state)).toBe(true);
  return {
    ws,
    device,
    frames,
    bytes,
    send,
    of: (type: number) => frames.filter((f) => f.type === type),
    sizeOf: (type: number) => bytes.filter((_, i) => frames[i]!.type === type),
    /** Row seqs seen, in arrival order, from both `row` and `rows` frames. */
    seqs: () =>
      frames.flatMap((f) =>
        f.type === FRAME.row
          ? [f.header.seq as number]
          : f.type === FRAME.rows
            ? (f.header.rows as Array<{ seq: number }>).map((r) => r.seq)
            : []
      ),
    close: () => ws.close()
  };
}

/** Split a `rows` frame back into its rows. */
const splitRows = (frame: Frame) => {
  const entries = frame.header.rows as Array<{ seq: number; device: string; batchId: string; len: number }>;
  let offset = 0;
  return entries.map((entry) => {
    const payload = frame.payload.subarray(offset, offset + entry.len);
    offset += entry.len;
    return { ...entry, payload };
  });
};

/** A row payload the size of a typical streamed Loro delta. */
const payload = (seq: number, size = 200) => new Uint8Array(size).fill(seq & 0xff);

describe("chat2 live rows", () => {
  it("batches commits for capable readers, relays one row per commit to older ones, and skips detached ones", async () => {
    const bearer = userBearer(newUser("relay"));
    const chat = `chat-${rand()}`;
    const host = await socket(bearer, chat, `mac-${rand()}`, { caps: [CAP_ROWS] });
    const phone = await socket(bearer, chat, `ios-${rand()}`, { caps: [CAP_ROWS] });
    const legacy = await socket(bearer, chat, `old-${rand()}`);
    const background = await socket(bearer, chat, `bg-${rand()}`, { caps: [CAP_ROWS], attached: false });

    const N = 5;
    for (let i = 1; i <= N; i++) host.send(FRAME.push, { batchId: `b${i}` }, payload(i));
    await expect.poll(() => host.of(FRAME.ack).length).toBe(N);
    await expect.poll(() => legacy.seqs().length, { timeout: 3000 }).toBe(N);
    await expect.poll(() => phone.seqs().length, { timeout: 3000 }).toBe(N);
    await settle();

    // Order and seq preserved on both shapes.
    const expected = Array.from({ length: N }, (_, i) => i + 1);
    expect(legacy.seqs()).toEqual(expected);
    expect(legacy.of(FRAME.row)).toHaveLength(N);
    expect(phone.seqs()).toEqual(expected);
    expect(phone.of(FRAME.row)).toEqual([]);
    const batched = phone.of(FRAME.rows);
    expect(batched.length).toBeLessThan(N);
    const rows = batched.flatMap(splitRows);
    expect(rows.map((r) => [r.seq, r.batchId, r.device, [...r.payload]])).toEqual(
      expected.map((seq) => [seq, `b${seq}`, host.device, [...payload(seq)]])
    );
    // Nothing for the detached socket; the host has its own bytes.
    expect(background.seqs()).toEqual([]);
    expect(host.seqs()).toEqual([]);

    // What batching buys is frames (each one a socket wake on the phone),
    // not bytes: the payloads are the same, and the per-row `len` roughly
    // cancels the saved frame headers.
    const legacyBytes = legacy.sizeOf(FRAME.row).reduce((a, b) => a + b, 0);
    const batchedBytes = phone.sizeOf(FRAME.rows).reduce((a, b) => a + b, 0);
    console.info(`chat2 relay of ${N} commits: ${legacy.of(FRAME.row).length} row frames ${legacyBytes} B vs ${batched.length} rows frame(s) ${batchedBytes} B`);
    expect(batchedBytes).toBeLessThan(legacyBytes * 1.1);

    // Attaching replays nothing by itself; the backfill the client asks for
    // closes the gap, and from then on relays flow.
    background.send(FRAME.attach, { attached: true });
    background.send(FRAME.rowsReq, { after: 0, excludeOwn: false });
    await expect.poll(() => background.of(FRAME.rowsDone).length).toBe(1);
    expect(background.seqs()).toEqual(expected);
    host.send(FRAME.push, { batchId: "b6" }, payload(6));
    await expect.poll(() => background.seqs().length, { timeout: 3000 }).toBe(N + 1);
    expect(background.of(FRAME.rows)).toHaveLength(1);
    // Detaching again drops it from the relay set.
    background.send(FRAME.attach, { attached: false });
    await settle(50);
    host.send(FRAME.push, { batchId: "b7" }, payload(7));
    await expect.poll(() => phone.seqs().length, { timeout: 3000 }).toBe(N + 2);
    await settle();
    expect(background.seqs()).toHaveLength(N + 1);
    for (const s of [host, phone, legacy, background]) s.close();
  });

  it("flushes a batch early when it is large, and ahead of the reader's own ack", async () => {
    const bearer = userBearer(newUser("relay"));
    const chat = `chat-${rand()}`;
    const host = await socket(bearer, chat, `mac-${rand()}`);
    const phone = await socket(bearer, chat, `ios-${rand()}`, { caps: [CAP_ROWS] });

    // Row-count flush: MAX_ROWS_PER_FRAME + 1 pushes → the first frame is
    // exactly MAX_ROWS_PER_FRAME rows, the rest wait for the window.
    const N = MAX_ROWS_PER_FRAME + 1;
    for (let i = 1; i <= N; i++) host.send(FRAME.push, { batchId: `c${i}` }, payload(i, 1));
    await expect.poll(() => phone.seqs().length, { timeout: 3000 }).toBe(N);
    expect(phone.of(FRAME.rows).map((f) => (f.header.rows as unknown[]).length)).toEqual([MAX_ROWS_PER_FRAME, 1]);
    expect(phone.seqs()).toEqual(Array.from({ length: N }, (_, i) => i + 1));

    // Byte flush: one commit past RELAY_FLUSH_BYTES goes out at once.
    const before = phone.of(FRAME.rows).length;
    host.send(FRAME.push, { batchId: "big" }, new Uint8Array(RELAY_FLUSH_BYTES + 1));
    await expect.poll(() => phone.of(FRAME.rows).length, { timeout: RELAY_WINDOW_MS / 2 }).toBe(before + 1);

    // Ack ordering: a relay queued for the phone goes out before the ack of
    // the phone's own push (which carries a later seq), so its cursor walks
    // instead of seeing a gap.
    host.send(FRAME.push, { batchId: "h-last" }, payload(1));
    await expect.poll(() => host.of(FRAME.ack).length).toBe(N + 2);
    phone.send(FRAME.push, { batchId: "p1" }, payload(2));
    await expect.poll(() => phone.of(FRAME.ack).length).toBe(1);
    const ackAt = phone.frames.findIndex((f) => f.type === FRAME.ack);
    const lastRelayAt = phone.frames.map((f) => f.type).lastIndexOf(FRAME.rows);
    expect(lastRelayAt).toBeLessThan(ackAt);
    expect(phone.seqs().at(-1)).toBe((phone.frames[ackAt]!.header.seq as number) - 1);
    for (const s of [host, phone]) s.close();
  });

  it("attaches a client from before the relay layer, whose attach frame is 0x0d", async () => {
    const bearer = userBearer(newUser("relay"));
    const chat = `chat-${rand()}`;
    const host = await socket(bearer, chat, `mac-${rand()}`);
    // The old capability name gets one `row` per commit, as any older reader.
    const old = await socket(bearer, chat, `old-${rand()}`, { caps: ["rows"], attached: false });

    host.send(FRAME.push, { batchId: "o1" }, payload(1));
    await expect.poll(() => host.of(FRAME.ack).length).toBe(1);
    await settle();
    expect(old.seqs()).toEqual([]);

    old.send(FRAME.announce, { attached: true });
    old.send(FRAME.rowsReq, { after: 0, excludeOwn: false });
    await expect.poll(() => old.of(FRAME.rowsDone).length).toBe(1);
    host.send(FRAME.push, { batchId: "o2" }, payload(2));
    await expect.poll(() => old.seqs().length, { timeout: 3000 }).toBe(2);
    expect(old.of(FRAME.error)).toEqual([]);
    expect(old.of(FRAME.rows)).toEqual([]);
    for (const s of [host, old]) s.close();
  });
});
