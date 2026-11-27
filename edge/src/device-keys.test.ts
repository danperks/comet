import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { authenticate } from "./auth";
import { b64urlEncode } from "./cloud/crypto";
import {
  REGISTRY_KEY,
  edgePin,
  handleDeviceRoute,
  mintDeviceToken,
  readRegistry,
  signedMessage,
  updateRegistry,
  verifyDeviceToken
} from "./device-keys";
import type { Env } from "./env";

/** R2 enough for the registry: get/put with etag preconditions. Every call
 * yields first, so concurrent read-modify-writes really interleave. */
class FakeBucket {
  private object?: { body: string; etag: string };
  private version = 0;
  puts = 0;
  async get(key: string) {
    await Promise.resolve();
    if (key !== REGISTRY_KEY || !this.object) return null;
    const { body, etag } = this.object;
    return { etag, json: async () => JSON.parse(body) };
  }
  async put(key: string, body: string, options?: { onlyIf?: { etagMatches?: string; etagDoesNotMatch?: string } }) {
    await Promise.resolve();
    const onlyIf = options?.onlyIf;
    if (onlyIf?.etagDoesNotMatch === "*" && this.object) return null;
    if (onlyIf?.etagMatches !== undefined && onlyIf.etagMatches !== this.object?.etag) return null;
    this.puts++;
    this.object = { body, etag: `e${++this.version}` };
    return { key, etag: this.object.etag };
  }
}

const ORIGIN = "https://zeron.example";
const SECRET = "s3cret-device-auth";
const BOOT = "boot-token-123";

const makeEnv = (vars: Partial<Env> = {}): Env =>
  ({
    WORKOS_CLIENT_ID: "",
    AUTH_MODE: "device-keys",
    DEVICE_AUTH_SECRET: SECRET,
    BOOTSTRAP_TOKEN: BOOT,
    PUBLIC_ORIGIN: ORIGIN,
    SELFHOST_USER_ID: "dan",
    SELFHOST_ORG_ID: "home",
    BLOBS: new FakeBucket() as unknown as R2Bucket,
    ...vars
  }) as Env;

interface Device {
  deviceId: string;
  publicKey: string;
  sign(message: string): Promise<string>;
}

const newDevice = async (deviceId = `dk-${crypto.randomUUID().slice(0, 8)}`): Promise<Device> => {
  const pair = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as CryptoKeyPair;
  const raw = new Uint8Array((await crypto.subtle.exportKey("raw", pair.publicKey)) as ArrayBuffer);
  return {
    deviceId,
    // Standard base64, as the Rust clients send it.
    publicKey: btoa(String.fromCharCode(...raw)),
    sign: async (message) => {
      const sig = new Uint8Array(await crypto.subtle.sign({ name: "Ed25519" }, pair.privateKey, new TextEncoder().encode(message)));
      return btoa(String.fromCharCode(...sig));
    }
  };
};

const call = async (env: Env, method: string, path: string, body?: unknown, headers: Record<string, string> = {}) => {
  const request = new Request(`${ORIGIN}${path}`, {
    method,
    headers: { "content-type": "application/json", ...headers },
    body: body === undefined ? undefined : JSON.stringify(body)
  });
  const response = await handleDeviceRoute(request, env, new URL(request.url), authenticate);
  if (!response) return { status: 0, body: undefined as never };
  return { status: response.status, body: (await response.json()) as Record<string, unknown> };
};

const bootstrap = (env: Env, device: Device) =>
  call(env, "POST", "/v1/devices/bootstrap", { deviceId: device.deviceId, name: "Mac", platform: "macos", publicKey: device.publicKey }, { "x-bootstrap-token": BOOT });

const nonce = () => b64urlEncode(crypto.getRandomValues(new Uint8Array(16)));

const tokenRequest = async (device: Device, overrides: { nonce?: string; timestamp?: number; origin?: string } = {}) => {
  const n = overrides.nonce ?? nonce();
  const timestamp = overrides.timestamp ?? Math.floor(Date.now() / 1000);
  const origin = overrides.origin ?? ORIGIN;
  return { deviceId: device.deviceId, nonce: n, timestamp, origin, signature: await device.sign(signedMessage(n, timestamp, origin)) };
};

const exchange = async (env: Env, device: Device) => {
  const reply = await call(env, "POST", "/v1/devices/token", await tokenRequest(device));
  expect(reply.status).toBe(200);
  return reply.body.accessToken as string;
};

describe("edgePin", () => {
  it("is the first 16 hex of SHA-256 of the secret", async () => {
    const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(SECRET)));
    const hex = [...digest].map((b) => b.toString(16).padStart(2, "0")).join("");
    expect(await edgePin(makeEnv())).toBe(hex.slice(0, 16));
    expect(await edgePin(makeEnv({ DEVICE_AUTH_SECRET: undefined }))).toBeUndefined();
  });
});

describe("bootstrap", () => {
  it("needs the bootstrap token", async () => {
    const env = makeEnv();
    const device = await newDevice();
    const body = { deviceId: device.deviceId, name: "Mac", platform: "macos", publicKey: device.publicKey };
    expect((await call(env, "POST", "/v1/devices/bootstrap", body)).status).toBe(401);
    expect((await call(env, "POST", "/v1/devices/bootstrap", body, { "x-bootstrap-token": "nope" })).status).toBe(401);
    const ok = await bootstrap(env, device);
    expect(ok.status).toBe(200);
    expect(ok.body).toMatchObject({ deviceId: device.deviceId, userId: "dan", orgId: "home", edgePin: await edgePin(env) });
  });

  it("is off without a BOOTSTRAP_TOKEN", async () => {
    const env = makeEnv({ BOOTSTRAP_TOKEN: undefined });
    expect((await bootstrap(env, await newDevice())).status).toBe(401);
  });

  it("rejects a key that isn't 32 bytes", async () => {
    const env = makeEnv();
    const reply = await call(env, "POST", "/v1/devices/bootstrap", { deviceId: "d1", name: "x", platform: "x", publicKey: btoa("short") }, { "x-bootstrap-token": BOOT });
    expect(reply.status).toBe(400);
  });
});

describe("token exchange", () => {
  let env: Env;
  let device: Device;
  beforeEach(async () => {
    env = makeEnv();
    device = await newDevice();
    expect((await bootstrap(env, device)).status).toBe(200);
  });

  it("mints a zd1 bearer for a signed challenge and records lastSeenAt", async () => {
    const reply = await call(env, "POST", "/v1/devices/token", await tokenRequest(device));
    expect(reply.status).toBe(200);
    expect(reply.body.accessToken).toMatch(/^zd1\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/);
    expect(reply.body).toMatchObject({ userId: "dan", orgId: "home" });
    expect(reply.body.expiresAt as number).toBeGreaterThan(Date.now() / 1000 + 290);
    expect(await verifyDeviceToken(env, reply.body.accessToken as string)).toEqual({
      userId: "dan",
      orgId: "home",
      kind: "user",
      pairedDeviceId: device.deviceId
    });
    const { registry } = await readRegistry(env.BLOBS);
    expect(registry.devices[device.deviceId].lastSeenAt).toBeTypeOf("number");
  });

  it("rejects a signature by another key", async () => {
    const other = await newDevice(device.deviceId);
    const reply = await call(env, "POST", "/v1/devices/token", await tokenRequest(other));
    expect(reply).toMatchObject({ status: 401, body: { error: "bad_signature" } });
  });

  it("rejects a replayed nonce", async () => {
    const request = await tokenRequest(device);
    expect((await call(env, "POST", "/v1/devices/token", request)).status).toBe(200);
    expect(await call(env, "POST", "/v1/devices/token", request)).toMatchObject({ status: 401, body: { error: "replayed" } });
  });

  it("allows 120s of clock skew and no more", async () => {
    const now = Math.floor(Date.now() / 1000);
    expect((await call(env, "POST", "/v1/devices/token", await tokenRequest(device, { timestamp: now - 110 }))).status).toBe(200);
    expect((await call(env, "POST", "/v1/devices/token", await tokenRequest(device, { timestamp: now + 110 }))).status).toBe(200);
    expect(await call(env, "POST", "/v1/devices/token", await tokenRequest(device, { timestamp: now - 130 }))).toMatchObject({
      status: 401,
      body: { error: "clock_skew" }
    });
    expect((await call(env, "POST", "/v1/devices/token", await tokenRequest(device, { timestamp: now + 130 }))).status).toBe(401);
  });

  it("binds the signature to this edge's origin", async () => {
    expect(await call(env, "POST", "/v1/devices/token", await tokenRequest(device, { origin: "https://evil.example" }))).toMatchObject({
      status: 401,
      body: { error: "wrong_origin" }
    });
  });

  it("refuses unknown devices", async () => {
    const stranger = await newDevice();
    expect(await call(env, "POST", "/v1/devices/token", await tokenRequest(stranger))).toMatchObject({
      status: 401,
      body: { error: "unknown_device" }
    });
  });

  it("revocation fails the next bearer check and the next exchange", async () => {
    const bearer = await exchange(env, device);
    expect(await verifyDeviceToken(env, bearer)).toBeDefined();
    const revoked = await call(env, "POST", "/v1/devices/revoke", { deviceId: device.deviceId }, { "x-bootstrap-token": BOOT });
    expect(revoked.status).toBe(200);
    expect(await verifyDeviceToken(env, bearer)).toBeUndefined();
    expect((await call(env, "POST", "/v1/devices/token", await tokenRequest(device))).status).toBe(401);
  });

  it("rejects a tampered or foreign bearer", async () => {
    const bearer = await exchange(env, device);
    const [prefix, payload, sig] = bearer.split(".");
    expect(await verifyDeviceToken(env, `${prefix}.${payload}x.${sig}`)).toBeUndefined();
    expect(await verifyDeviceToken(makeEnv({ DEVICE_AUTH_SECRET: "other", BLOBS: env.BLOBS }), bearer)).toBeUndefined();
  });

  describe("expiry", () => {
    afterEach(() => vi.useRealTimers());
    it("bearers last five minutes", async () => {
      const now = Math.floor(Date.now() / 1000);
      const { accessToken } = await mintDeviceToken(env, device.deviceId, now);
      vi.useFakeTimers({ now: (now + 299) * 1000 });
      expect(await verifyDeviceToken(env, accessToken)).toBeDefined();
      vi.setSystemTime((now + 301) * 1000);
      expect(await verifyDeviceToken(env, accessToken)).toBeUndefined();
    });
  });
});

describe("pairing codes", () => {
  let env: Env;
  let admin: Device;
  let bearer: string;
  beforeEach(async () => {
    env = makeEnv();
    admin = await newDevice();
    await bootstrap(env, admin);
    bearer = await exchange(env, admin);
  });

  const mint = async () => {
    const reply = await call(env, "POST", "/v1/devices/codes", undefined, { authorization: `Bearer ${bearer}` });
    expect(reply.status).toBe(200);
    return reply.body;
  };

  const pair = async (code: string, device: Device) =>
    call(env, "POST", "/v1/devices/pair", { code, deviceId: device.deviceId, name: "iPhone", platform: "ios", publicKey: device.publicKey });

  it("needs a paired device or the bootstrap token to mint", async () => {
    expect((await call(env, "POST", "/v1/devices/codes")).status).toBe(401);
    expect((await call(env, "POST", "/v1/devices/codes", undefined, { authorization: "Bearer zd1.junk.junk" })).status).toBe(401);
    expect((await call(env, "POST", "/v1/devices/codes", undefined, { "x-bootstrap-token": BOOT })).status).toBe(200);
    const minted = await mint();
    expect(minted).toMatchObject({ edgePin: await edgePin(env), origin: ORIGIN });
    expect((minted.code as string).length).toBeGreaterThanOrEqual(43);
  });

  it("pairs a new device once per code", async () => {
    const { code } = await mint();
    const phone = await newDevice();
    const paired = await pair(code as string, phone);
    expect(paired).toMatchObject({ status: 200, body: { deviceId: phone.deviceId, userId: "dan", orgId: "home", edgePin: await edgePin(env) } });
    await exchange(env, phone);
    expect(await pair(code as string, await newDevice())).toMatchObject({ status: 401, body: { error: "invalid_code" } });
  });

  it("codes expire after ten minutes", async () => {
    const { code } = await mint();
    vi.useFakeTimers({ now: Date.now() + 601_000 });
    try {
      expect((await pair(code as string, await newDevice())).status).toBe(401);
    } finally {
      vi.useRealTimers();
    }
  });

  it("two devices racing one code: exactly one pairs", async () => {
    const { code } = await mint();
    const [a, b] = [await newDevice(), await newDevice()];
    const results = await Promise.all([pair(code as string, a), pair(code as string, b)]);
    expect(results.map((r) => r.status).sort()).toEqual([200, 401]);
    const { registry } = await readRegistry(env.BLOBS);
    expect([a, b].filter((d) => registry.devices[d.deviceId]).length).toBe(1);
  });

  it("racing exchanges with one nonce: exactly one bearer", async () => {
    const request = await tokenRequest(admin);
    const results = await Promise.all([1, 2, 3].map(() => call(env, "POST", "/v1/devices/token", request)));
    expect(results.map((r) => r.status).sort()).toEqual([200, 401, 401]);
  });

  it("won't take over another device's id or a revoked one", async () => {
    const { code } = await mint();
    expect((await pair(code as string, await newDevice(admin.deviceId))).body).toMatchObject({ error: "conflict" });
    const second = await mint();
    await call(env, "POST", "/v1/devices/revoke", { deviceId: admin.deviceId }, { "x-bootstrap-token": BOOT });
    const sameKey = { ...admin };
    expect((await pair(second.code as string, sameKey)).body).toMatchObject({ error: "revoked" });
  });

  it("lists devices for a paired caller", async () => {
    expect((await call(env, "GET", "/v1/devices")).status).toBe(401);
    const listed = await call(env, "GET", "/v1/devices", undefined, { authorization: `Bearer ${bearer}` });
    expect(listed.status).toBe(200);
    expect((listed.body.devices as { deviceId: string }[]).map((d) => d.deviceId)).toEqual([admin.deviceId]);
  });
});

describe("registry CAS", () => {
  it("retries a lost race and keeps both writes", async () => {
    const bucket = new FakeBucket() as unknown as R2Bucket;
    await Promise.all(
      ["a", "b", "c", "d"].map((code) =>
        updateRegistry(bucket, (registry, now) => {
          registry.codes[code] = now + 60;
          return { ok: true, result: undefined };
        })
      )
    );
    const { registry } = await readRegistry(bucket);
    expect(Object.keys(registry.codes).sort()).toEqual(["a", "b", "c", "d"]);
  });
});

describe("routing", () => {
  it("is off for workos edges and for an open edge without a secret", async () => {
    expect((await call(makeEnv({ AUTH_MODE: "workos" }), "POST", "/v1/devices/token", {})).status).toBe(0);
    expect((await call(makeEnv({ AUTH_MODE: "none", DEVICE_AUTH_SECRET: undefined }), "POST", "/v1/devices/token", {})).status).toBe(0);
  });

  it("device-keys without a secret says so", async () => {
    expect((await call(makeEnv({ DEVICE_AUTH_SECRET: undefined }), "POST", "/v1/devices/token", {})).status).toBe(503);
  });

  it("an open edge with a secret serves the routes (transition)", async () => {
    const env = makeEnv({ AUTH_MODE: "none" });
    const device = await newDevice();
    expect((await bootstrap(env, device)).status).toBe(200);
    await exchange(env, device);
    // Being able to reach an open edge isn't enough to manage its devices.
    expect((await call(env, "POST", "/v1/devices/codes")).status).toBe(401);
  });
});
