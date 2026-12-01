/**
 * Webhook trigger channels: wake Zeron Agents from external HTTP requests.
 *
 * Management routes (user bearer, never Cloud runner tokens):
 *   GET    /webhooks              — list the caller's channels
 *   POST   /webhooks              — { name, agentId } → 201 { channel }
 *   PATCH  /webhooks/:channelId   — { name?, agentId?, enabled? } → 200 { channel }
 *   POST   /webhooks/:channelId/rotate — rotate the secret token → 200 { channel }
 *   DELETE /webhooks/:channelId   — delete the channel & invalidate its token
 *
 * Public trigger route (pre-bearer — authenticated solely by the 256-bit
 * unguessable `zwh_…` secret token that identifies both webhook and channel):
 *   POST   /webhooks/:token       — trigger the channel with the request body
 *   POST   /webhooks/trigger      — same, token in Authorization: Bearer or X-Webhook-Token
 *
 * Storage model:
 * - Authoritative per-user rows live in the user's `RegistryRoom` SQLite table
 *   (`webhook_channels`, private to that room like `push_targets`, right beside
 *   the `agents` rows so target-agent validation happens atomically in one DO).
 * - A lightweight lookup pointer lives in `BLOBS` R2 at
 *   `webhooks/by-hash/<sha256(token)>` → `{ orgId, userId, channelId }`, so
 *   public trigger requests route directly to the owner's `RegistryRoom` without
 *   embedding user/org ids in the URL or needing a new DO class/migration.
 * - `RegistryRoom` is always authoritative: a stale R2 pointer can never fire a
 *   deleted, rotated, or disabled channel.
 */
import type { Verified } from "./auth";
import { autoWakeCloudDevice } from "./cloud/routes";
import { AUTH_USER_HEADER, type Env } from "./env";
import { json, jsonError, readJsonBody } from "./http";
import { readCapped } from "./read-capped";
import { publicOriginFromEnv } from "./selfhost";

export const WEBHOOK_TOKEN_PREFIX = "zwh_";
export const MAX_CHANNEL_NAME_CHARS = 60;
export const MAX_CHANNELS_PER_USER = 100;
export const MAX_WEBHOOK_BODY_BYTES = 128 * 1024;

const CHANNEL_ID_RE = /^[A-Za-z0-9_-]{1,128}$/;
const AGENT_ID_RE = /^[A-Za-z0-9_-]{1,128}$/;
const WEBHOOK_TOKEN_RE = /^zwh_[A-Za-z0-9_-]{32,128}$/;
const MAX_MANAGE_BODY_BYTES = 8 * 1024;
const INDEX_KEY_PREFIX = "webhooks/by-hash/";

/** Non-sensitive headers worth forwarding to the Agent alongside the payload. */
const FORWARDED_HEADERS = new Set([
  "content-type",
  "user-agent",
  "x-event-type",
  "x-webhook-event",
  "x-webhook-id",
  "x-github-event",
  "x-github-delivery",
  "x-gitlab-event",
  "x-linear-event",
  "x-linear-delivery",
  "x-vercel-signature",
  "x-sentry-hook-resource",
  "sentry-hook-resource",
  "x-stripe-event",
  "x-pagerduty-event"
]);

export interface StoredWebhookChannel {
  id: string;
  name: string;
  agentId: string;
  token: string;
  enabled: boolean;
  createdAt: number;
  updatedAt: number;
  lastTriggeredAt: number | null;
  triggerCount: number;
}

export interface WebhookChannelView extends StoredWebhookChannel {
  url: string;
}

interface TokenIndexRecord {
  orgId: string;
  userId: string;
  channelId: string;
}

interface ResolvedTrigger {
  channel: { id: string; name: string };
  agent: { id: string; name: string; deviceId: string; chatId: string };
}

/** 256 bits of CSPRNG entropy, base64url without padding, prefixed `zwh_`. */
export const generateWebhookToken = (): string => {
  const bytes = new Uint8Array(32);
  crypto.getRandomValues(bytes);
  let binary = "";
  for (let i = 0; i < bytes.length; i++) binary += String.fromCharCode(bytes[i]!);
  const encoded = btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  return `${WEBHOOK_TOKEN_PREFIX}${encoded}`;
};

export const sha256Hex = async (value: string): Promise<string> => {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(value));
  return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, "0")).join("");
};

/** Constant-time string compare for fixed-length hex digests. */
export const timingSafeEqualHex = (a: string, b: string): boolean => {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
};

export const isValidWebhookToken = (value: unknown): value is string =>
  typeof value === "string" && WEBHOOK_TOKEN_RE.test(value);

export const validateChannelName = (raw: unknown): { ok: true; name: string } | { ok: false; message: string } => {
  if (typeof raw !== "string") return { ok: false, message: "Channel name is required." };
  const name = raw.trim();
  if (name.length === 0) return { ok: false, message: "Channel name cannot be empty." };
  if ([...name].length > MAX_CHANNEL_NAME_CHARS) {
    return { ok: false, message: `Channel name must be at most ${MAX_CHANNEL_NAME_CHARS} characters.` };
  }
  for (const ch of name) {
    const code = ch.codePointAt(0) ?? 0;
    if (code < 0x20 || code === 0x7f) {
      return { ok: false, message: "Channel name cannot contain control characters." };
    }
  }
  return { ok: true, name };
};

export const webhookBaseOrigin = (env: Env, url: URL): string =>
  publicOriginFromEnv(env) ?? url.origin;

export const webhookUrl = (origin: string, token: string): string =>
  `${origin.replace(/\/+$/, "")}/webhooks/${token}`;

const withUrl = (origin: string, ch: StoredWebhookChannel): WebhookChannelView => ({
  ...ch,
  url: webhookUrl(origin, ch.token)
});

const indexKey = (tokenHash: string): string => `${INDEX_KEY_PREFIX}${tokenHash}`;

const writeTokenIndex = async (
  env: Env,
  tokenHash: string,
  record: TokenIndexRecord
): Promise<void> => {
  await env.BLOBS.put(indexKey(tokenHash), JSON.stringify(record), {
    httpMetadata: { contentType: "application/json" }
  });
};

const deleteTokenIndex = async (env: Env, tokenHash: string | undefined): Promise<void> => {
  if (!tokenHash) return;
  try {
    await env.BLOBS.delete(indexKey(tokenHash));
  } catch (err) {
    console.warn("webhooks: failed to delete old token index", String(err));
  }
};

const readTokenIndex = async (env: Env, tokenHash: string): Promise<TokenIndexRecord | undefined> => {
  const object = await env.BLOBS.get(indexKey(tokenHash));
  if (!object) return undefined;
  try {
    const parsed = (await object.json()) as Partial<TokenIndexRecord>;
    if (
      typeof parsed.orgId === "string" &&
      typeof parsed.userId === "string" &&
      typeof parsed.channelId === "string" &&
      parsed.orgId.length > 0 &&
      parsed.userId.length > 0 &&
      CHANNEL_ID_RE.test(parsed.channelId)
    ) {
      return { orgId: parsed.orgId, userId: parsed.userId, channelId: parsed.channelId };
    }
  } catch {
    /* corrupted pointer */
  }
  return undefined;
};

/** Extract a bounded, non-sensitive subset of request headers for the Agent. */
export const extractSafeHeaders = (headers: Headers): Record<string, string> => {
  const out: Record<string, string> = {};
  for (const name of FORWARDED_HEADERS) {
    const value = headers.get(name)?.trim();
    if (!value) continue;
    // Skip content-type here because it's already carried separately unless useful.
    if (name === "content-type") continue;
    out[name] = value.slice(0, 256);
  }
  return out;
};

const noStore = (value: unknown, status = 200): Response =>
  new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json", "cache-control": "no-store" }
  });

const registryCall = (
  env: Env,
  orgId: string,
  userId: string,
  method: string,
  path: string,
  body?: unknown
): Promise<Response> => {
  const stub = env.REGISTRY_ROOMS.get(env.REGISTRY_ROOMS.idFromName(`reg1/${orgId}/${userId}`));
  const headers = new Headers({ [AUTH_USER_HEADER]: userId });
  if (body !== undefined) headers.set("content-type", "application/json");
  return stub.fetch(
    new Request(`https://registry.internal${path}`, {
      method,
      headers,
      body: body !== undefined ? JSON.stringify(body) : undefined
    })
  );
};

const extractTriggerToken = (request: Request, parts: string[]): string | undefined => {
  // POST /webhooks/zwh_...
  if (parts.length === 2 && parts[1]!.startsWith(WEBHOOK_TOKEN_PREFIX)) {
    return parts[1]!;
  }
  // POST /webhooks/trigger with Authorization: Bearer zwh_... or X-Webhook-Token: zwh_...
  if (parts.length === 2 && parts[1] === "trigger") {
    const headerToken = request.headers.get("x-webhook-token")?.trim();
    if (headerToken) return headerToken;
    const authHeader = request.headers.get("authorization") ?? "";
    const bearer = authHeader.match(/^Bearer\s+(\S+)$/i)?.[1];
    if (bearer) return bearer;
    return "";
  }
  return undefined;
};

/**
 * Public pre-bearer trigger route:
 *   POST /webhooks/<token>   (token starts with `zwh_`)
 *   POST /webhooks/trigger   (token in `Authorization: Bearer` or `X-Webhook-Token`)
 *
 * Returns `undefined` for non-trigger paths (so authenticated management
 * routes like `GET /webhooks` or `DELETE /webhooks/:channelId` proceed to
 * bearer authentication).
 */
export const handleWebhookTriggerRoute = async (
  request: Request,
  env: Env,
  ctx: ExecutionContext,
  url: URL
): Promise<Response | undefined> => {
  const parts = url.pathname.split("/").filter(Boolean);
  if (parts[0] !== "webhooks" || parts.length !== 2) return undefined;
  const rawToken = extractTriggerToken(request, parts);
  if (rawToken === undefined) return undefined;

  if (request.method !== "POST") {
    return jsonError(405, "method_not_allowed", "Webhook triggers accept POST requests only.");
  }
  if (!isValidWebhookToken(rawToken)) {
    return jsonError(404, "not_found", "Unknown webhook channel.");
  }

  const rawBytes = await readCapped(request, MAX_WEBHOOK_BODY_BYTES);
  if (rawBytes === undefined) {
    return jsonError(413, "too_large", `Webhook payload exceeds ${MAX_WEBHOOK_BODY_BYTES} bytes.`);
  }
  const bodyText = new TextDecoder("utf-8").decode(rawBytes);

  const tokenHash = await sha256Hex(rawToken);
  const pointer = await readTokenIndex(env, tokenHash);
  if (!pointer) {
    return jsonError(404, "not_found", "Unknown webhook channel.");
  }

  const resolvedRes = await registryCall(env, pointer.orgId, pointer.userId, "POST", "/webhooks/resolve", {
    channelId: pointer.channelId,
    tokenHash
  });
  if (!resolvedRes.ok) {
    // Propagate clean status (404 invalid/deleted, 409 disabled/paused/unavailable).
    const payload = await resolvedRes.json().catch(() => ({ error: "not_found", message: "Unknown webhook channel." }));
    return json(payload, resolvedRes.status);
  }

  const resolved = (await resolvedRes.json()) as ResolvedTrigger;
  const deliveryId = crypto.randomUUID();
  const receivedAtMs = Date.now();
  const contentType = request.headers.get("content-type")?.trim().slice(0, 128) || undefined;
  const headers = extractSafeHeaders(request.headers);

  // If the target Agent runs on a sleeping Cloud device, wake it automatically.
  autoWakeCloudDevice(
    env,
    ctx,
    { userId: pointer.userId, orgId: pointer.orgId, kind: "user" },
    resolved.agent.deviceId,
    env.CLOUD_EDGE_URL ?? url.origin
  );

  const deviceStub = env.DEVICE_ROOMS.get(env.DEVICE_ROOMS.idFromName(`d2/${resolved.agent.deviceId}`));
  const triggerPayload = {
    deliveryId,
    channelId: resolved.channel.id,
    channelName: resolved.channel.name,
    agentId: resolved.agent.id,
    receivedAtMs,
    method: request.method,
    ...(contentType ? { contentType } : {}),
    headers,
    body: bodyText
  };
  const deliverRes = await deviceStub.fetch(
    new Request("https://device.internal/webhook", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        [AUTH_USER_HEADER]: pointer.userId
      },
      body: JSON.stringify(triggerPayload)
    })
  );

  if (!deliverRes.ok) {
    const err = (await deliverRes.json().catch(() => null)) as { error?: string; message?: string } | null;
    if (deliverRes.status === 404) {
      return jsonError(503, "host_offline", "The agent's host device has not connected yet.");
    }
    return jsonError(
      deliverRes.status >= 500 ? deliverRes.status : 503,
      err?.error ?? "delivery_failed",
      err?.message ?? "Could not enqueue webhook trigger on the agent's device."
    );
  }

  const deliverBody = (await deliverRes.json()) as { delivered?: boolean; queued?: boolean };
  return json(
    {
      ok: true,
      deliveryId,
      channelId: resolved.channel.id,
      agentId: resolved.agent.id,
      delivered: Boolean(deliverBody.delivered),
      queued: Boolean(deliverBody.queued)
    },
    202
  );
};

/**
 * Authenticated management routes (user bearer only; Cloud runner tokens are
 * rejected by `runnerRefusal` before reaching here):
 *   GET    /webhooks
 *   POST   /webhooks
 *   PATCH  /webhooks/:channelId
 *   POST   /webhooks/:channelId/rotate
 *   DELETE /webhooks/:channelId
 */
export const handleWebhookManageRoute = async (
  request: Request,
  env: Env,
  auth: Verified,
  url: URL
): Promise<Response | undefined> => {
  const parts = url.pathname.split("/").filter(Boolean);
  if (parts[0] !== "webhooks") return undefined;
  if (!auth.orgId) {
    return jsonError(403, "no_organization", "Select an organization before managing webhook channels.");
  }
  const orgId = auth.orgId;
  const origin = webhookBaseOrigin(env, url);

  // GET /webhooks | POST /webhooks
  if (parts.length === 1) {
    if (request.method === "GET") {
      const res = await registryCall(env, orgId, auth.userId, "GET", "/webhooks");
      if (!res.ok) return res;
      const body = (await res.json()) as { channels: StoredWebhookChannel[] };
      return noStore({ channels: body.channels.map((ch) => withUrl(origin, ch)) });
    }
    if (request.method === "POST") {
      const body = (await readJsonBody(request, MAX_MANAGE_BODY_BYTES)) as
        | { name?: unknown; agentId?: unknown }
        | undefined;
      if (!body || typeof body !== "object") {
        return jsonError(400, "bad_request", "Expected a JSON object with name and agentId.");
      }
      const checkedName = validateChannelName(body.name);
      if (!checkedName.ok) return jsonError(400, "invalid_name", checkedName.message);
      if (typeof body.agentId !== "string" || !AGENT_ID_RE.test(body.agentId)) {
        return jsonError(400, "invalid_agent", "A valid agentId is required.");
      }
      const id = crypto.randomUUID();
      const token = generateWebhookToken();
      const tokenHash = await sha256Hex(token);

      // Write the R2 pointer first so the token works the instant creation returns;
      // clean it up if RegistryRoom refuses (e.g. missing agent or cap hit).
      await writeTokenIndex(env, tokenHash, { orgId, userId: auth.userId, channelId: id });
      const res = await registryCall(env, orgId, auth.userId, "POST", "/webhooks", {
        id,
        name: checkedName.name,
        agentId: body.agentId,
        token,
        tokenHash
      });
      if (!res.ok) {
        await deleteTokenIndex(env, tokenHash);
        const err = await res.json().catch(() => ({ error: "failed", message: "Could not create channel." }));
        return json(err, res.status);
      }
      const created = (await res.json()) as { channel: StoredWebhookChannel };
      return noStore({ channel: withUrl(origin, created.channel) }, 201);
    }
    return jsonError(405, "method_not_allowed", "GET or POST only.");
  }

  const channelId = parts[1]!;
  if (!CHANNEL_ID_RE.test(channelId)) {
    return jsonError(400, "invalid_channel", "Invalid channel id.");
  }

  // POST /webhooks/:channelId/rotate
  if (parts.length === 3 && parts[2] === "rotate") {
    if (request.method !== "POST") return jsonError(405, "method_not_allowed", "POST only.");
    const token = generateWebhookToken();
    const tokenHash = await sha256Hex(token);
    await writeTokenIndex(env, tokenHash, { orgId, userId: auth.userId, channelId });
    const res = await registryCall(
      env,
      orgId,
      auth.userId,
      "POST",
      `/webhooks/${encodeURIComponent(channelId)}/rotate`,
      { token, tokenHash }
    );
    if (!res.ok) {
      await deleteTokenIndex(env, tokenHash);
      const err = await res.json().catch(() => ({ error: "failed", message: "Could not rotate token." }));
      return json(err, res.status);
    }
    const rotated = (await res.json()) as { channel: StoredWebhookChannel; previousTokenHash?: string };
    await deleteTokenIndex(env, rotated.previousTokenHash);
    return noStore({ channel: withUrl(origin, rotated.channel) });
  }

  if (parts.length !== 2) return undefined;

  // PATCH /webhooks/:channelId
  if (request.method === "PATCH") {
    const body = (await readJsonBody(request, MAX_MANAGE_BODY_BYTES)) as
      | { name?: unknown; agentId?: unknown; enabled?: unknown }
      | undefined;
    if (!body || typeof body !== "object") {
      return jsonError(400, "bad_request", "Expected a JSON object.");
    }
    const patch: { name?: string; agentId?: string; enabled?: boolean } = {};
    if (body.name !== undefined) {
      const checked = validateChannelName(body.name);
      if (!checked.ok) return jsonError(400, "invalid_name", checked.message);
      patch.name = checked.name;
    }
    if (body.agentId !== undefined) {
      if (typeof body.agentId !== "string" || !AGENT_ID_RE.test(body.agentId)) {
        return jsonError(400, "invalid_agent", "A valid agentId is required.");
      }
      patch.agentId = body.agentId;
    }
    if (body.enabled !== undefined) {
      if (typeof body.enabled !== "boolean") {
        return jsonError(400, "invalid_enabled", "enabled must be a boolean.");
      }
      patch.enabled = body.enabled;
    }
    const res = await registryCall(
      env,
      orgId,
      auth.userId,
      "PATCH",
      `/webhooks/${encodeURIComponent(channelId)}`,
      patch
    );
    if (!res.ok) {
      const err = await res.json().catch(() => ({ error: "failed", message: "Could not update channel." }));
      return json(err, res.status);
    }
    const updated = (await res.json()) as { channel: StoredWebhookChannel };
    return noStore({ channel: withUrl(origin, updated.channel) });
  }

  // DELETE /webhooks/:channelId
  if (request.method === "DELETE") {
    const res = await registryCall(
      env,
      orgId,
      auth.userId,
      "DELETE",
      `/webhooks/${encodeURIComponent(channelId)}`
    );
    if (!res.ok) {
      const err = await res.json().catch(() => ({ error: "failed", message: "Could not delete channel." }));
      return json(err, res.status);
    }
    const deleted = (await res.json()) as { deleted: boolean; previousTokenHash?: string };
    await deleteTokenIndex(env, deleted.previousTokenHash);
    return noStore({ deleted: true });
  }

  return jsonError(405, "method_not_allowed", "PATCH or DELETE only.");
};
