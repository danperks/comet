/**
 * Worker side of Cursor Cloud (docs: edge/src/cursor-cloud/account-do.ts):
 *
 *   GET|POST /cursor-cloud/{orgId}/accounts        list / add a Cursor API key
 *   DELETE   /cursor-cloud/{orgId}/accounts/{slotId}
 *   POST     /cursor-cloud/{orgId}/sync            {slotId?, force?}
 *   GET      /cursor-cloud/{orgId}/models|environments   [?slotId=&refresh=1]
 *   POST     /cursor-cloud/{orgId}/projects        {slotId?, …create project}
 *   POST     /cursor-cloud/{orgId}/agents          {slotId?, …create agent}
 *   GET      /cursor-cloud/{orgId}/agents/{slotId}/{agentId}/transcript
 *   GET      /cursor-cloud/{orgId}/agents/{slotId}/{agentId}/stream[?cursor=]   (SSE)
 *   POST     /cursor-cloud/{orgId}/agents/{slotId}/{agentId}/send|steer|cancel
 *   GET|POST /cursor-cloud/{orgId}/bots            list / create
 *   DELETE   /cursor-cloud/{orgId}/bots/{slotId}/{botId}[?remote=1]
 *   GET      /cursor-cloud/{orgId}/bots/{slotId}/{botId}/entries[?afterUpdatedSeq=&limit=]
 *   POST     /cursor-cloud/{orgId}/bots/{slotId}/{botId}/send|interrupt
 *
 * User bearers only, for their OWN org and user: every request lands on the
 * caller's `cursorcloud1/{orgId}/{userId}` DO, which holds their Cursor API
 * keys. Runner bearers are refused earlier (runner-policy.ts) and again here:
 * a Cloud sandbox runs arbitrary repository code and must never be able to
 * reach a person's Cursor keys.
 */
import type { Verified } from "../auth";
import {
  AUTH_ORG_HEADER,
  AUTH_USER_HEADER,
  CALLER_DEVICE_HEADER,
  ROOM_KIND_HEADER,
  RUNNER_ACCOUNT_HEADER,
  RUNNER_DEVICE_HEADER,
  RUNNER_EPOCH_HEADER,
  type Env
} from "../env";
import { jsonError } from "../http";
import { matchRoute } from "./paths";

const ID_RE = /^[A-Za-z0-9_-]{1,128}$/;

/** The DO name of a user's Cursor Cloud account. */
export const cursorCloudAccountName = (orgId: string, userId: string): string => `cursorcloud1/${orgId}/${userId}`;

export const handleCursorCloudRoute = async (
  request: Request,
  env: Pick<Env, "CURSOR_CLOUD">,
  auth: Verified,
  url: URL
): Promise<Response | undefined> => {
  const parts = url.pathname.split("/").filter(Boolean);
  if (parts[0] !== "cursor-cloud") return undefined;
  const orgId = parts[1];
  if (!orgId || !ID_RE.test(orgId)) return jsonError(404, "not_found", "Not found.");
  // User bearers, in their own org (as /registry and /workspace).
  if (auth.kind !== "user") return jsonError(403, "forbidden", "Cursor Cloud accounts belong to the person, not to a Cloud machine.");
  if (auth.orgId !== orgId) return jsonError(403, "forbidden", "Not your org.");

  const route = matchRoute(request.method, parts.slice(2));
  if (route === undefined) return jsonError(404, "not_found", "Not found.");
  if (route === "method") return jsonError(405, "method_not_allowed", "Method not allowed.");
  const ns = env.CURSOR_CLOUD;
  if (!ns) return jsonError(503, "unavailable", "Cursor Cloud is not available on this server.");

  // Forward with only the Worker-verified identity: no inbound bearer (the
  // DO never needs it), no spoofable Worker-controlled headers, and no
  // `?token=` credential in the query.
  const headers = new Headers(request.headers);
  for (const name of [ROOM_KIND_HEADER, RUNNER_DEVICE_HEADER, RUNNER_ACCOUNT_HEADER, RUNNER_EPOCH_HEADER, CALLER_DEVICE_HEADER, "authorization"]) {
    headers.delete(name);
  }
  headers.set(AUTH_USER_HEADER, auth.userId);
  headers.set(AUTH_ORG_HEADER, orgId);
  const target = new URL(request.url);
  target.pathname = `/${parts.slice(2).join("/")}`;
  target.searchParams.delete("token");
  const stub = ns.get(ns.idFromName(cursorCloudAccountName(orgId, auth.userId)));
  return stub.fetch(
    new Request(target.toString(), {
      method: request.method,
      headers,
      body: request.method === "GET" || request.method === "HEAD" ? undefined : request.body
    })
  );
};
