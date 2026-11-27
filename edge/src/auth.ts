/**
 * Edge auth: verify WorkOS AuthKit access-token JWTs (jose against the WorkOS
 * JWKS) before any DO forwarding or R2 access. WebSocket upgrades carry the
 * token as `?token=` (WS clients cannot always set headers); plain requests
 * use `Authorization: Bearer`.
 *
 * Workspace rooms (`ws/{orgId}`) authorize on the token's WorkOS organization
 * claim (`org_id`, present when the session was refreshed scoped to an org):
 * membership = claim equals the room's orgId.
 *
 * Runner JWTs (the Cloud device's bearer, runner-token.ts) are accepted
 * alongside WorkOS JWTs and come back as `kind: "runner"` with the device id
 * they were minted for; runner-policy.ts decides what a runner may not do.
 *
 * AUTH_MODE=none (self-host): no bearer required. The edge is a single-tenant
 * trust boundary — every caller is the fixed user+org from `SELFHOST_USER_ID`
 * / `SELFHOST_ORG_ID` (default `local`/`local`). Anyone who can reach the
 * port is that user, so this mode belongs on a private network. The Worker
 * turns browsers away first (`selfhostRefusal`, selfhost.ts).
 *
 * AUTH_MODE=device-keys (self-host): the same single identity, but only for a
 * caller presenting a live `zd1.*` bearer of a registered, unrevoked device
 * (device-keys.ts). With `DEVICE_AUTH_SECRET` set, an AUTH_MODE=none edge
 * also checks a `zd1.*` bearer when one is sent (setting `pairedDeviceId`)
 * and still serves callers without one: the transition to device-keys.
 */
import { createRemoteJWKSet, jwtVerify } from "jose";
import { TOKEN_PREFIX, verifyDeviceToken } from "./device-keys";
import type { Env } from "./env";
import { claimsRunnerIssuer, parseDevRunnerBearer, verifyRunnerJwt } from "./runner-token";

export interface Verified {
  readonly userId: string;
  readonly sessionId?: string;
  /** WorkOS `org_id` claim — the org the caller's session is scoped to. */
  readonly orgId?: string;
  /** `user` = a WorkOS session; `runner` = a Cloud device's runner JWT. */
  readonly kind: "user" | "runner";
  /** Runners only: the device the token was minted for (`dev` claim) —
   * a Cloud session device. */
  readonly deviceId?: string;
  /** Runners only: the account's logical Cloud device (`cld` claim). */
  readonly accountDeviceId?: string;
  /** Self-host only: the registered device whose `zd1.*` bearer this was. */
  readonly pairedDeviceId?: string;
}

export type AuthMode = "workos" | "dev" | "none" | "device-keys";

/** Normalized `AUTH_MODE`; anything unrecognized is treated as `workos`. */
export const authMode = (env: Env): AuthMode => {
  const mode = (env.AUTH_MODE ?? "workos").trim().toLowerCase();
  return mode === "dev" || mode === "none" || mode === "device-keys" ? mode : "workos";
};

/** The single identity every caller gets under AUTH_MODE=none. */
export const selfhostIdentity = (env: Env): Verified => {
  const userId = (env.SELFHOST_USER_ID ?? "local").trim() || "local";
  const orgId = (env.SELFHOST_ORG_ID ?? "local").trim() || "local";
  return { userId, orgId, kind: "user" };
};

const jwksCache = new Map<string, ReturnType<typeof createRemoteJWKSet>>();

const getJwks = (url: string) => {
  let jwks = jwksCache.get(url);
  if (!jwks) {
    jwks = createRemoteJWKSet(new URL(url));
    jwksCache.set(url, jwks);
  }
  return jwks;
};

export const bearerFromRequest = (request: Request): string | undefined => {
  const header = request.headers.get("authorization");
  if (header?.toLowerCase().startsWith("bearer ")) return header.slice(7).trim();
  const url = new URL(request.url);
  return url.searchParams.get("token") ?? undefined;
};

export const verifyToken = async (env: Env, token: string): Promise<Verified | undefined> => {
  const mode = authMode(env);
  if (mode === "none") {
    // Open to whoever can reach the process; a device bearer, when sent and
    // valid, only adds which device it is.
    const device = token?.startsWith(TOKEN_PREFIX) ? await verifyDeviceToken(env, token) : undefined;
    return device ?? selfhostIdentity(env);
  }
  if (mode === "device-keys") return token ? verifyDeviceToken(env, token) : undefined;
  if (!token) return undefined;
  // Runner JWTs are checked first and exclusively against our own key: a
  // token claiming our issuer never falls through to the WorkOS path (or to
  // dev mode's "the bearer is the user id").
  if (env.RUNNER_JWT_PUBLIC_KEY && claimsRunnerIssuer(token)) {
    const runner = await verifyRunnerJwt(env.RUNNER_JWT_PUBLIC_KEY, token);
    return runner && { ...runner, kind: "runner" };
  }
  if (mode === "dev") {
    // Dev mode mirrors the old apps/server: the bearer string IS the user id.
    // `userId@orgId` additionally carries a fake org claim so workspace-room
    // membership is exercisable locally (smoke tests), and
    // `runner:{userId}@{orgId}:{deviceId}` acts as that user's Cloud runner.
    if (token.startsWith("runner:")) {
      const runner = parseDevRunnerBearer(token);
      return runner && { ...runner, kind: "runner" };
    }
    const at = token.indexOf("@");
    if (at > 0) return { userId: token.slice(0, at), orgId: token.slice(at + 1), kind: "user" };
    return { userId: token, kind: "user" };
  }
  const issuer =
    env.WORKOS_ISSUER ?? `https://api.workos.com/user_management/${env.WORKOS_CLIENT_ID}`;
  const jwksUrl = env.WORKOS_JWKS_URL ?? `https://api.workos.com/sso/jwks/${env.WORKOS_CLIENT_ID}`;
  try {
    const { payload } = await jwtVerify(token, getJwks(jwksUrl), { issuer });
    if (typeof payload.sub !== "string" || payload.sub.length === 0) return undefined;
    return {
      userId: payload.sub,
      sessionId: typeof payload.sid === "string" ? payload.sid : undefined,
      orgId: typeof payload.org_id === "string" ? payload.org_id : undefined,
      kind: "user"
    };
  } catch {
    return undefined;
  }
};

export const authenticate = async (env: Env, request: Request): Promise<Verified | undefined> => {
  const token = bearerFromRequest(request);
  if (authMode(env) === "none") return verifyToken(env, token ?? "");
  if (!token) return undefined;
  return verifyToken(env, token);
};
