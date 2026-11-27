/**
 * AUTH_MODE=none `/health`: the fixed identity every caller gets, plus the
 * address other devices should dial when the one this edge was reached on
 * (often `localhost` on the machine running it) isn't reachable from a
 * phone. The desktop shows that address as a pairing QR.
 *
 * Also the one check AUTH_MODE=none makes on a request ([`selfhostRefusal`]):
 * with no bearer, being able to reach the port is the whole credential, and a
 * web page in the owner's browser can reach it too. AUTH_MODE=device-keys
 * keeps the check: no web page has business with this edge either way.
 *
 * With device keys configured (device-keys.ts) `/health` also carries
 * `edgePin`, which a device pairing from a QR code checks against the code's.
 */
import { authMode, selfhostIdentity } from "./auth";
import { edgePin } from "./device-keys";
import type { Env } from "./env";

/** Scheme + host + port only. Rejects non-http(s), credentials, empty host. */
export const parseOrigin = (raw: string): string | undefined => {
  try {
    const url = new URL(raw.trim());
    if (url.protocol !== "http:" && url.protocol !== "https:") return undefined;
    if (url.username || url.password) return undefined;
    if (!url.hostname) return undefined;
    return url.origin;
  } catch {
    return undefined;
  }
};

/** `PUBLIC_ORIGIN`, normalized; unset or unparseable is `undefined`. */
export const publicOriginFromEnv = (env: Env): string | undefined => {
  const raw = env.PUBLIC_ORIGIN?.trim();
  return raw ? parseOrigin(raw) : undefined;
};

export const selfhostHealth = (env: Env) => {
  const { userId, orgId } = selfhostIdentity(env);
  const publicOrigin = publicOriginFromEnv(env);
  return { ok: true, auth: "none" as const, userId, orgId, ...(publicOrigin ? { publicOrigin } : {}) };
};

/** `/health` of a self-hosted edge (AUTH_MODE=none or device-keys). Under
 * device-keys the identity is only handed to paired devices. */
export const selfhostHealthWithPin = async (env: Env) => {
  const pin = await edgePin(env);
  const pinned = pin ? { edgePin: pin } : {};
  if (authMode(env) === "device-keys") {
    const publicOrigin = publicOriginFromEnv(env);
    return { ok: true, auth: "device-keys" as const, ...(publicOrigin ? { publicOrigin } : {}), ...pinned };
  }
  return { ...selfhostHealth(env), ...pinned };
};

/** The hostname of a `Host` header value (`host[:port]`), as `URL` spells it. */
const hostnameOf = (host: string): string | undefined => {
  try {
    return new URL(`http://${host.trim()}`).hostname;
  } catch {
    return undefined;
  }
};

/**
 * `hostname` as `URL` normalizes it. An IP literal, or a name that only ever
 * resolves to this machine, cannot be pointed somewhere else by DNS.
 */
const isUnreboundable = (hostname: string): boolean =>
  hostname === "localhost" ||
  hostname.endsWith(".localhost") ||
  hostname.startsWith("[") ||
  /^\d+(\.\d+){3}$/.test(hostname);

/**
 * Why an AUTH_MODE=none edge refuses `request`, or `undefined` to serve it.
 * Zeron's own clients (engine, desktop, iOS) are native: they send no
 * `Origin` and dial the edge by its real address. A browser is the caller
 * that does neither:
 *
 * - any `Origin` header is a web page (every WebSocket upgrade and every
 *   CORS or non-GET cross-site request carries one), and this edge serves no
 *   pages of its own;
 * - a `Host` that is a DNS name other than `PUBLIC_ORIGIN`'s is how a
 *   rebinding page reaches a private address as "same-origin". IP literals
 *   and `localhost` are accepted: devices dial LAN and tailnet IPs directly.
 */
export const selfhostRefusal = (env: Env, request: Request): string | undefined => {
  const mode = authMode(env);
  if (mode !== "none" && mode !== "device-keys") return undefined;
  if (request.headers.has("origin")) return "this edge does not serve requests from web pages";
  const allowed = publicOriginFromEnv(env);
  const publicHostname = allowed && new URL(allowed).hostname;
  const header = request.headers.get("host");
  // The URL and the header agree unless something in front rewrote one.
  const hostnames = [new URL(request.url).hostname, ...(header === null ? [] : [hostnameOf(header)])];
  for (const hostname of hostnames) {
    if (hostname === undefined || !(isUnreboundable(hostname) || hostname === publicHostname)) {
      return `host ${JSON.stringify(hostname ?? header)} is not this edge: dial it by IP address or localhost, or set PUBLIC_ORIGIN to the name devices use`;
    }
  }
  return undefined;
};
