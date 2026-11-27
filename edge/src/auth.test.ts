import { describe, expect, it } from "vitest";
import { authMode, authenticate, selfhostIdentity, verifyToken } from "./auth";
import { mintDeviceToken, updateRegistry } from "./device-keys";
import type { Env } from "./env";

const env = (vars: Partial<Env>): Env => ({ WORKOS_CLIENT_ID: "", AUTH_MODE: "workos", ...vars }) as Env;

describe("authMode", () => {
  it("normalizes case and whitespace", () => {
    expect(authMode(env({ AUTH_MODE: " None " }))).toBe("none");
    expect(authMode(env({ AUTH_MODE: "DEV" }))).toBe("dev");
  });

  it("treats anything unrecognized as workos", () => {
    expect(authMode(env({ AUTH_MODE: "" }))).toBe("workos");
    expect(authMode(env({ AUTH_MODE: "pair" }))).toBe("workos");
    expect(authMode(env({ AUTH_MODE: undefined as unknown as string }))).toBe("workos");
  });
});

describe("AUTH_MODE=none", () => {
  const open = env({ AUTH_MODE: "none" });

  it("defaults the identity to local/local", () => {
    expect(selfhostIdentity(open)).toEqual({ userId: "local", orgId: "local", kind: "user" });
  });

  it("honours SELFHOST_* overrides and ignores blanks", () => {
    expect(selfhostIdentity(env({ AUTH_MODE: "none", SELFHOST_USER_ID: " dan ", SELFHOST_ORG_ID: "home" }))).toEqual({
      userId: "dan",
      orgId: "home",
      kind: "user"
    });
    expect(selfhostIdentity(env({ AUTH_MODE: "none", SELFHOST_USER_ID: "  " }))).toEqual({
      userId: "local",
      orgId: "local",
      kind: "user"
    });
  });

  it("authenticates a request with no bearer at all", async () => {
    const request = new Request("https://edge.local/session/abc/ws");
    expect(await authenticate(open, request)).toEqual({ userId: "local", orgId: "local", kind: "user" });
  });

  it("ignores whatever bearer is presented", async () => {
    expect(await verifyToken(open, "someone@else")).toEqual({ userId: "local", orgId: "local", kind: "user" });
    const request = new Request("https://edge.local/tail/abc", {
      headers: { authorization: "Bearer not-a-jwt" }
    });
    expect(await authenticate(open, request)).toEqual({ userId: "local", orgId: "local", kind: "user" });
  });
});

/** In-memory R2 holding only the device registry. */
const memoryBucket = (): R2Bucket => {
  let stored: { body: string; etag: string } | undefined;
  let version = 0;
  return {
    get: async () => (stored ? { etag: stored.etag, json: async () => JSON.parse(stored!.body) } : null),
    put: async (_key: string, body: string) => {
      stored = { body, etag: `e${++version}` };
      return {};
    }
  } as unknown as R2Bucket;
};

const deviceEnv = (mode: string, blobs = memoryBucket()) =>
  env({ AUTH_MODE: mode, DEVICE_AUTH_SECRET: "secret", SELFHOST_USER_ID: "dan", SELFHOST_ORG_ID: "home", BLOBS: blobs });

/** Register `deviceId` straight into the registry and mint its bearer. */
const pairedBearer = async (target: Env, deviceId: string, revoked = false) => {
  await updateRegistry(target.BLOBS, (registry, now) => {
    registry.devices[deviceId] = { deviceId, name: "d", platform: "ios", publicKey: "k", createdAt: now, ...(revoked ? { revokedAt: now } : {}) };
    return { ok: true, result: undefined };
  });
  return (await mintDeviceToken(target, deviceId)).accessToken;
};

const withBearer = (token?: string, path = "/tail/abc") =>
  new Request(`https://edge.local${path}`, token ? { headers: { authorization: `Bearer ${token}` } } : {});

describe("AUTH_MODE=device-keys", () => {
  it("is a recognised mode", () => {
    expect(authMode(env({ AUTH_MODE: " Device-Keys " }))).toBe("device-keys");
  });

  it("requires a live device bearer on every authenticated route", async () => {
    const strict = deviceEnv("device-keys");
    expect(await authenticate(strict, withBearer())).toBeUndefined();
    expect(await authenticate(strict, withBearer("dan@home"))).toBeUndefined();
    expect(await authenticate(strict, withBearer("zd1.forged.sig"))).toBeUndefined();
    const bearer = await pairedBearer(strict, "phone");
    expect(await authenticate(strict, withBearer(bearer))).toEqual({ userId: "dan", orgId: "home", kind: "user", pairedDeviceId: "phone" });
    // WebSocket dials carry it as ?token=.
    expect(await authenticate(strict, withBearer(undefined, `/session/abc/ws?token=${bearer}`))).toMatchObject({ pairedDeviceId: "phone" });
  });

  it("refuses a revoked device's bearer", async () => {
    const strict = deviceEnv("device-keys");
    expect(await authenticate(strict, withBearer(await pairedBearer(strict, "lost", true)))).toBeUndefined();
  });

  it("refuses everything without a DEVICE_AUTH_SECRET", async () => {
    const bare = env({ AUTH_MODE: "device-keys", BLOBS: memoryBucket() });
    expect(await authenticate(bare, withBearer("zd1.a.b"))).toBeUndefined();
  });
});

describe("AUTH_MODE=none with DEVICE_AUTH_SECRET (transition)", () => {
  it("still serves callers without a bearer", async () => {
    expect(await authenticate(deviceEnv("none"), withBearer())).toEqual({ userId: "dan", orgId: "home", kind: "user" });
  });

  it("names the device behind a valid device bearer", async () => {
    const open = deviceEnv("none");
    const bearer = await pairedBearer(open, "mac");
    expect(await authenticate(open, withBearer(bearer))).toEqual({ userId: "dan", orgId: "home", kind: "user", pairedDeviceId: "mac" });
  });

  it("treats a bad or revoked device bearer as no bearer, not a refusal", async () => {
    const open = deviceEnv("none");
    const revoked = await pairedBearer(open, "old", true);
    expect(await authenticate(open, withBearer(revoked))).toEqual({ userId: "dan", orgId: "home", kind: "user" });
    expect(await authenticate(open, withBearer("zd1.forged.sig"))).toEqual({ userId: "dan", orgId: "home", kind: "user" });
  });
});

describe("AUTH_MODE=dev", () => {
  const dev = env({ AUTH_MODE: "dev" });

  it("still requires a bearer", async () => {
    expect(await authenticate(dev, new Request("https://edge.local/tail/abc"))).toBeUndefined();
  });

  it("parses user@org", async () => {
    expect(await verifyToken(dev, "alice@acme")).toEqual({ userId: "alice", orgId: "acme", kind: "user" });
    expect(await verifyToken(dev, "alice")).toEqual({ userId: "alice", kind: "user" });
  });
});
