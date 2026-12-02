/**
 * The `/cursor-cloud/{orgId}/…` route table, as pure data: `routes.ts` (the
 * Worker) and `account-do.ts` (the Durable Object) both read the path with
 * `matchRoute`, so what the Worker admits is exactly what the DO serves.
 */

export const SLOT_RE = /^k[a-z0-9]{6,24}$/;
export const AGENT_ID_RE = /^[A-Za-z0-9_.-]{1,128}$/;
export const BOT_ID_RE = /^\d{1,19}$/;

export type Route =
  | { name: "accounts.list" }
  | { name: "accounts.add" }
  | { name: "accounts.remove"; slotId: string }
  | { name: "sync" }
  | { name: "models" }
  | { name: "environments" }
  | { name: "projects.create" }
  | { name: "agents.create" }
  | { name: "agents.transcript" | "agents.stream" | "agents.send" | "agents.steer" | "agents.cancel"; slotId: string; agentId: string }
  | { name: "bots.list" }
  | { name: "bots.create" }
  | { name: "bots.remove" | "bots.entries" | "bots.send" | "bots.interrupt"; slotId: string; botId: string };

const AGENT_ACTIONS = { transcript: "GET", stream: "GET", send: "POST", steer: "POST", cancel: "POST" } as const;
const BOT_ACTIONS = { entries: "GET", send: "POST", interrupt: "POST" } as const;

/**
 * `rest` = the path segments after `/cursor-cloud/{orgId}`. `undefined` when
 * nothing matches; `"method"` when the path exists under another method.
 */
export const matchRoute = (method: string, rest: readonly string[]): Route | undefined | "method" => {
  const [a, b, c, d] = rest;
  const only = (expected: string, route: Route): Route | "method" => (method === expected ? route : "method");
  const len = rest.length;

  if (a === "accounts") {
    if (len === 1) return method === "GET" ? { name: "accounts.list" } : method === "POST" ? { name: "accounts.add" } : "method";
    if (len === 2 && b && SLOT_RE.test(b)) return only("DELETE", { name: "accounts.remove", slotId: b });
    return undefined;
  }
  if (len === 1 && a === "sync") return only("POST", { name: "sync" });
  if (len === 1 && a === "models") return only("GET", { name: "models" });
  if (len === 1 && a === "environments") return only("GET", { name: "environments" });
  if (len === 1 && a === "projects") return only("POST", { name: "projects.create" });

  if (a === "agents") {
    if (len === 1) return only("POST", { name: "agents.create" });
    if (len === 4 && b && c && d && SLOT_RE.test(b) && AGENT_ID_RE.test(c) && d in AGENT_ACTIONS) {
      const action = d as keyof typeof AGENT_ACTIONS;
      return only(AGENT_ACTIONS[action], { name: `agents.${action}`, slotId: b, agentId: c });
    }
    return undefined;
  }

  if (a === "bots") {
    if (len === 1) return method === "GET" ? { name: "bots.list" } : method === "POST" ? { name: "bots.create" } : "method";
    if (len === 3 && b && c && SLOT_RE.test(b) && BOT_ID_RE.test(c)) return only("DELETE", { name: "bots.remove", slotId: b, botId: c });
    if (len === 4 && b && c && d && SLOT_RE.test(b) && BOT_ID_RE.test(c) && d in BOT_ACTIONS) {
      const action = d as keyof typeof BOT_ACTIONS;
      return only(BOT_ACTIONS[action], { name: `bots.${action}`, slotId: b, botId: c });
    }
    return undefined;
  }
  return undefined;
};
