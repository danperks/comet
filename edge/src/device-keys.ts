/**
 * Per-device Ed25519 keys for a self-hosted edge (`AUTH_MODE=device-keys`,
 * docs/SELFHOST.md). Each device holds its own key pair; the edge keeps the
 * public halves in one R2 object and hands a device a short-lived bearer
 * (`zd1.…`, HMAC-signed with `DEVICE_AUTH_SECRET`) once it signs a fresh
 * challenge. Revoking a device fails its next bearer check.
 *
 *   POST /v1/devices/bootstrap  X-Bootstrap-Token, { deviceId, name, platform, publicKey }
 *   POST /v1/devices/codes      device bearer | X-Bootstrap-Token → { code, expiresAt, edgePin, origin }
 *   POST /v1/devices/pair       { code, deviceId, name, platform, publicKey } → { deviceId, userId, orgId, edgePin }
 *   POST /v1/devices/token      { deviceId, nonce, timestamp, origin, signature } → { accessToken, expiresAt, userId, orgId }
 *   GET  /v1/devices            device bearer | X-Bootstrap-Token → { devices }
 *   POST /v1/devices/revoke     device bearer | X-Bootstrap-Token, { deviceId }
 *
 * `publicKey` is the raw 32-byte key and `signature` the 64-byte signature
 * over `${nonce}\n${timestamp}\n${origin}`, both base64 (standard or url).
 * Times are Unix seconds. bootstrap, pair and token are pre-bearer.
 *
 * Transition: with `DEVICE_AUTH_SECRET` set, an `AUTH_MODE=none` edge serves
 * these routes too, so devices can enroll before the edge starts requiring
 * them. `edgePin` (the first 16 hex of SHA-256 of the secret) lets a device
 * check it paired with the edge the QR code named.
 *
 * The registry (`device-keys/registry.json`) is rewritten with an etag
 * precondition, retried on conflict, so two requests redeeming one code (or
 * presenting one nonce) can't both win.
 */
import { authMode, selfhostIdentity, type Verified } from "./auth";
import { b64urlDecode, b64urlEncode, constantTimeEqual, randomCode, sha256B64url } from "./cloud/crypto";
import type { Env } from "./env";
import { json, jsonError, readJsonBody } from "./http";
import { parseOrigin, publicOriginFromEnv } from "./selfhost";

export const REGISTRY_KEY = "device-keys/registry.json";
export const TOKEN_PREFIX = "zd1.";
export const TOKEN_TTL_SECONDS = 5 * 60;
export const CODE_TTL_SECONDS = 10 * 60;
export const NONCE_TTL_SECONDS = 5 * 60;
export const MAX_SKEW_SECONDS = 120;
const CAS_ATTEMPTS = 8;
const MAX_BODY = 4096;
const DEVICE_ID_RE = /^[A-Za-z0-9_-]{1,128}$/;
const NONCE_RE = /^[A-Za-z0-9_-]{16,128}$/;

export interface DeviceRecord {
  deviceId: string;
  name: string;
  platform: string;
  /** Raw 32-byte Ed25519 public key, base64url without padding. */
  publicKey: string;
  createdAt: number;
  lastSeenAt?: number;
  revokedAt?: number;
}

export interface Registry {
  devices: Record<string, DeviceRecord>;
  /** SHA-256 (base64url) of each live pairing code → its expiry. */
  codes: Record<string, number>;
  /** `${deviceId}:${nonce}` → expiry. */
  nonces: Record<string, number>;
}

const nowSeconds = (): number => Math.floor(Date.now() / 1000);

/** The edge's secret, when device keys are configured at all. */
const secretOf = (env: Env): string | undefined => env.DEVICE_AUTH_SECRET?.trim() || undefined;

/** Device keys are on: the edge requires them, or serves them for the transition. */
export const deviceKeysEnabled = (env: Env): boolean => {
  const mode = authMode(env);
  return (mode === "device-keys" || mode === "none") && secretOf(env) !== undefined;
};

/** First 16 hex chars of SHA-256(`DEVICE_AUTH_SECRET`); `undefined` without one. */
export const edgePin = async (env: Env): Promise<string | undefined> => {
  const secret = secretOf(env);
  if (!secret) return undefined;
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(secret)));
  return [...digest.subarray(0, 8)].map((b) => b.toString(16).padStart(2, "0")).join("");
};

/** Base64 or base64url, padded or not → bytes. */
const decodeKeyBytes = (text: unknown): Uint8Array | undefined =>
  typeof text === "string" ? b64urlDecode(text.trim().replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "")) : undefined;

export const signedMessage = (nonce: string, timestamp: number, origin: string): string =>
  `${nonce}\n${timestamp}\n${origin}`;

// ── registry ────────────────────────────────────────────────────────────────

const emptyRegistry = (): Registry => ({ devices: {}, codes: {}, nonces: {} });

const prune = (registry: Registry, now: number): void => {
  for (const [key, expiresAt] of Object.entries(registry.codes)) if (expiresAt <= now) delete registry.codes[key];
  for (const [key, expiresAt] of Object.entries(registry.nonces)) if (expiresAt <= now) delete registry.nonces[key];
};

export const readRegistry = async (bucket: R2Bucket): Promise<{ registry: Registry; etag?: string }> => {
  const object = await bucket.get(REGISTRY_KEY);
  if (!object) return { registry: emptyRegistry() };
  const parsed = (await object.json()) as Partial<Registry>;
  return {
    registry: { devices: parsed.devices ?? {}, codes: parsed.codes ?? {}, nonces: parsed.nonces ?? {} },
    etag: object.etag
  };
};

/** What a registry change decided: write `registry` and answer `result`, or refuse. */
type Change<T> = { ok: true; result: T } | { ok: false; status: number; error: string; message: string };

export class RegistryConflict extends Error {}

/**
 * Read-modify-write under an etag precondition. `change` mutates the registry
 * it is given (pruned of expired codes and nonces) and is re-run on a fresh
 * copy whenever another writer got there first.
 */
export const updateRegistry = async <T>(bucket: R2Bucket, change: (registry: Registry, now: number) => Change<T>): Promise<Change<T>> => {
  for (let attempt = 0; attempt < CAS_ATTEMPTS; attempt++) {
    const { registry, etag } = await readRegistry(bucket);
    const now = nowSeconds();
    prune(registry, now);
    const decided = change(registry, now);
    if (!decided.ok) return decided;
    const written = await bucket.put(REGISTRY_KEY, JSON.stringify(registry), {
      onlyIf: etag === undefined ? { etagDoesNotMatch: "*" } : { etagMatches: etag },
      httpMetadata: { contentType: "application/json" }
    });
    if (written) return decided;
  }
  throw new RegistryConflict("device registry kept changing; try again");
};

// ── bearer tokens ───────────────────────────────────────────────────────────

interface TokenClaims {
  d: string;
  iat: number;
  exp: number;
}

const hmacKey = (secret: string) =>
  crypto.subtle.importKey("raw", new TextEncoder().encode(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);

const hmac = async (secret: string, data: string): Promise<string> =>
  b64urlEncode(new Uint8Array(await crypto.subtle.sign("HMAC", await hmacKey(secret), new TextEncoder().encode(data))));

export const mintDeviceToken = async (env: Env, deviceId: string, now = nowSeconds()): Promise<{ accessToken: string; expiresAt: number }> => {
  const secret = secretOf(env);
  if (!secret) throw new Error("DEVICE_AUTH_SECRET is not set");
  const claims: TokenClaims = { d: deviceId, iat: now, exp: now + TOKEN_TTL_SECONDS };
  const payload = b64urlEncode(new TextEncoder().encode(JSON.stringify(claims)));
  const signed = `${TOKEN_PREFIX}${payload}`;
  return { accessToken: `${signed}.${await hmac(secret, signed)}`, expiresAt: claims.exp };
};

/**
 * The device a `zd1.*` bearer was minted for, when its signature holds, it
 * hasn't expired, and that device is still registered and not revoked.
 */
export const verifyDeviceToken = async (env: Env, token: string): Promise<Verified | undefined> => {
  const secret = secretOf(env);
  if (!secret || !token.startsWith(TOKEN_PREFIX)) return undefined;
  const dot = token.lastIndexOf(".");
  if (dot <= TOKEN_PREFIX.length) return undefined;
  const signed = token.slice(0, dot);
  if (!constantTimeEqual(token.slice(dot + 1), await hmac(secret, signed))) return undefined;
  let claims: TokenClaims;
  try {
    const bytes = b64urlDecode(signed.slice(TOKEN_PREFIX.length));
    if (!bytes) return undefined;
    claims = JSON.parse(new TextDecoder().decode(bytes)) as TokenClaims;
  } catch {
    return undefined;
  }
  if (typeof claims.d !== "string" || typeof claims.exp !== "number" || claims.exp <= nowSeconds()) return undefined;
  const { registry } = await readRegistry(env.BLOBS);
  const device = registry.devices[claims.d];
  if (!device || device.revokedAt !== undefined) return undefined;
  return { ...selfhostIdentity(env), pairedDeviceId: device.deviceId };
};

// ── routes ──────────────────────────────────────────────────────────────────

interface DeviceFields {
  deviceId: string;
  name: string;
  platform: string;
  publicKey: string;
}

const deviceFields = (body: unknown): DeviceFields | undefined => {
  if (typeof body !== "object" || body === null) return undefined;
  const { deviceId, name, platform, publicKey } = body as Record<string, unknown>;
  if (typeof deviceId !== "string" || !DEVICE_ID_RE.test(deviceId)) return undefined;
  const raw = decodeKeyBytes(publicKey);
  if (raw?.length !== 32) return undefined;
  const text = (value: unknown, fallback: string) =>
    typeof value === "string" && value.trim() ? value.trim().slice(0, 128) : fallback;
  return { deviceId, name: text(name, deviceId), platform: text(platform, "unknown"), publicKey: b64urlEncode(raw) };
};

/** `X-Bootstrap-Token` equals `BOOTSTRAP_TOKEN` (compared as digests, in constant time). */
const bootstrapAuthorized = async (env: Env, request: Request): Promise<boolean> => {
  const expected = env.BOOTSTRAP_TOKEN?.trim();
  const presented = request.headers.get("x-bootstrap-token")?.trim();
  if (!expected || !presented) return false;
  return constantTimeEqual(await sha256B64url(presented), await sha256B64url(expected));
};

/** A paired device's bearer, or the operator's bootstrap token. */
const managerAuthorized = async (env: Env, request: Request, caller: Verified | undefined): Promise<boolean> =>
  caller?.pairedDeviceId !== undefined || (await bootstrapAuthorized(env, request));

/** The origins a device may have signed for: `PUBLIC_ORIGIN`, or the one it dialed. */
const acceptedOrigins = (env: Env, request: Request): Set<string> => {
  const origins = new Set<string>();
  const publicOrigin = publicOriginFromEnv(env);
  if (publicOrigin) origins.add(publicOrigin);
  origins.add(new URL(request.url).origin);
  const host = request.headers.get("host");
  if (host) {
    for (const scheme of ["http", "https"]) {
      const origin = parseOrigin(`${scheme}://${host}`);
      if (origin) origins.add(origin);
    }
  }
  return origins;
};

const fail = (status: number, error: string, message: string) => ({ ok: false as const, status, error, message });

const register = (registry: Registry, device: DeviceFields, now: number, allowRevoked: boolean) => {
  const existing = registry.devices[device.deviceId];
  if (existing?.revokedAt !== undefined && !allowRevoked) {
    return fail(409, "revoked", "That device id was revoked; pair with a new key.");
  }
  if (existing && existing.revokedAt === undefined && existing.publicKey !== device.publicKey && !allowRevoked) {
    return fail(409, "conflict", "Another key is registered under that device id.");
  }
  registry.devices[device.deviceId] = { ...device, createdAt: existing?.createdAt ?? now, lastSeenAt: existing?.lastSeenAt };
  return undefined;
};

const refuse = (change: { status: number; error: string; message: string }) =>
  jsonError(change.status, change.error, change.message);

/**
 * `/v1/devices/*`, or `undefined` for every other path. `authenticate` is the
 * Worker's bearer check (auth.ts), used by the routes that need a caller.
 */
export const handleDeviceRoute = async (
  request: Request,
  env: Env,
  url: URL,
  authenticate: (env: Env, request: Request) => Promise<Verified | undefined>
): Promise<Response | undefined> => {
  if (url.pathname !== "/v1/devices" && !url.pathname.startsWith("/v1/devices/")) return undefined;
  if (!deviceKeysEnabled(env)) {
    return authMode(env) === "device-keys"
      ? jsonError(503, "unconfigured", "AUTH_MODE=device-keys needs DEVICE_AUTH_SECRET.")
      : undefined;
  }
  const route = `${request.method} ${url.pathname}`;
  try {
    switch (route) {
      case "POST /v1/devices/bootstrap":
        return await bootstrap(request, env);
      case "POST /v1/devices/pair":
        return await pair(request, env);
      case "POST /v1/devices/token":
        return await token(request, env);
      case "POST /v1/devices/codes":
      case "GET /v1/devices":
      case "POST /v1/devices/revoke": {
        const caller = await authenticate(env, request);
        if (!(await managerAuthorized(env, request, caller))) {
          return jsonError(401, "unauthenticated", "Present a paired device's bearer or X-Bootstrap-Token.");
        }
        if (route === "POST /v1/devices/codes") return await mintCode(request, env);
        if (route === "GET /v1/devices") return await list(env);
        return await revoke(request, env);
      }
      default:
        return jsonError(404, "not_found", "No such device route.");
    }
  } catch (error) {
    if (error instanceof RegistryConflict) return jsonError(503, "busy", error.message);
    throw error;
  }
};

const bootstrap = async (request: Request, env: Env): Promise<Response> => {
  if (!(await bootstrapAuthorized(env, request))) return jsonError(401, "unauthenticated", "Bad or missing X-Bootstrap-Token.");
  const device = deviceFields(await readJsonBody(request, MAX_BODY));
  if (!device) return jsonError(400, "bad_request", "Need deviceId, name, platform and a raw 32-byte Ed25519 publicKey.");
  const change = await updateRegistry(env.BLOBS, (registry, now) => register(registry, device, now, true) ?? { ok: true, result: undefined });
  if (!change.ok) return refuse(change);
  const { userId, orgId } = selfhostIdentity(env);
  return json({ deviceId: device.deviceId, userId, orgId, edgePin: await edgePin(env) });
};

const mintCode = async (request: Request, env: Env): Promise<Response> => {
  const code = randomCode();
  const hash = await sha256B64url(code);
  const change = await updateRegistry(env.BLOBS, (registry, now) => {
    registry.codes[hash] = now + CODE_TTL_SECONDS;
    return { ok: true, result: registry.codes[hash] };
  });
  if (!change.ok) return refuse(change);
  const origin = publicOriginFromEnv(env) ?? new URL(request.url).origin;
  return json({ code, expiresAt: change.result, edgePin: await edgePin(env), origin });
};

const pair = async (request: Request, env: Env): Promise<Response> => {
  const body = await readJsonBody(request, MAX_BODY);
  const device = deviceFields(body);
  const code = (body as { code?: unknown } | undefined)?.code;
  if (!device || typeof code !== "string" || code.length < 16 || code.length > 256) {
    return jsonError(400, "bad_request", "Need code, deviceId, name, platform and a raw 32-byte Ed25519 publicKey.");
  }
  const hash = await sha256B64url(code.trim());
  const change = await updateRegistry(env.BLOBS, (registry, now) => {
    if (registry.codes[hash] === undefined) return fail(401, "invalid_code", "That pairing code is wrong, used or expired.");
    delete registry.codes[hash];
    return register(registry, device, now, false) ?? { ok: true, result: undefined };
  });
  if (!change.ok) return refuse(change);
  const { userId, orgId } = selfhostIdentity(env);
  return json({ deviceId: device.deviceId, userId, orgId, edgePin: await edgePin(env) });
};

const token = async (request: Request, env: Env): Promise<Response> => {
  const body = (await readJsonBody(request, MAX_BODY)) as Record<string, unknown> | undefined;
  const { deviceId, nonce, timestamp, origin, signature } = body ?? {};
  if (
    typeof deviceId !== "string" ||
    !DEVICE_ID_RE.test(deviceId) ||
    typeof nonce !== "string" ||
    !NONCE_RE.test(nonce) ||
    typeof timestamp !== "number" ||
    !Number.isSafeInteger(timestamp) ||
    typeof origin !== "string"
  ) {
    return jsonError(400, "bad_request", "Need deviceId, nonce, timestamp (Unix seconds), origin and signature.");
  }
  const sig = decodeKeyBytes(signature);
  if (sig?.length !== 64) return jsonError(400, "bad_request", "signature must be 64 bytes, base64.");
  if (Math.abs(nowSeconds() - timestamp) > MAX_SKEW_SECONDS) {
    return jsonError(401, "clock_skew", `timestamp is more than ${MAX_SKEW_SECONDS}s from the edge's clock.`);
  }
  if (!acceptedOrigins(env, request).has(parseOrigin(origin) ?? "")) {
    return jsonError(401, "wrong_origin", "The signature names another edge.");
  }
  const { registry } = await readRegistry(env.BLOBS);
  const known = registry.devices[deviceId];
  if (!known || known.revokedAt !== undefined) return jsonError(401, "unknown_device", "This device isn't registered, or was revoked.");
  if (!(await verifyRaw(known.publicKey, signedMessage(nonce, timestamp, origin), sig))) {
    return jsonError(401, "bad_signature", "The signature doesn't match this device's key.");
  }
  const change = await updateRegistry(env.BLOBS, (fresh, now) => {
    const device = fresh.devices[deviceId];
    if (!device || device.revokedAt !== undefined || device.publicKey !== known.publicKey) {
      return fail(401, "unknown_device", "This device isn't registered, or was revoked.");
    }
    const key = `${deviceId}:${nonce}`;
    if (fresh.nonces[key] !== undefined) return fail(401, "replayed", "That nonce was already used.");
    fresh.nonces[key] = now + NONCE_TTL_SECONDS;
    device.lastSeenAt = now;
    return { ok: true, result: undefined };
  });
  if (!change.ok) return refuse(change);
  const minted = await mintDeviceToken(env, deviceId);
  const { userId, orgId } = selfhostIdentity(env);
  return json({ ...minted, userId, orgId });
};

const verifyRaw = async (publicKey: string, message: string, signature: Uint8Array): Promise<boolean> => {
  const raw = b64urlDecode(publicKey);
  if (raw?.length !== 32) return false;
  try {
    const key = await crypto.subtle.importKey("raw", raw, { name: "Ed25519" }, false, ["verify"]);
    return await crypto.subtle.verify({ name: "Ed25519" }, key, signature, new TextEncoder().encode(message));
  } catch {
    return false;
  }
};

const list = async (env: Env): Promise<Response> => {
  const { registry } = await readRegistry(env.BLOBS);
  return new Response(JSON.stringify({ devices: Object.values(registry.devices) }), {
    headers: { "content-type": "application/json", "cache-control": "no-store" }
  });
};

const revoke = async (request: Request, env: Env): Promise<Response> => {
  const deviceId = ((await readJsonBody(request, MAX_BODY)) as { deviceId?: unknown } | undefined)?.deviceId;
  if (typeof deviceId !== "string" || !DEVICE_ID_RE.test(deviceId)) return jsonError(400, "bad_request", "Need deviceId.");
  const change = await updateRegistry(env.BLOBS, (registry, now) => {
    const device = registry.devices[deviceId];
    if (!device) return fail(404, "not_found", "No such device.");
    device.revokedAt ??= now;
    return { ok: true, result: device.revokedAt };
  });
  if (!change.ok) return refuse(change);
  return json({ deviceId, revokedAt: change.result });
};
