import { describe, expect, it } from "vitest";
import { matchRoute } from "./paths";

const m = (method: string, path: string) => matchRoute(method, path.split("/").filter(Boolean));

describe("cursor-cloud routes", () => {
  it("matches every documented route", () => {
    expect(m("GET", "accounts")).toEqual({ name: "accounts.list" });
    expect(m("POST", "accounts")).toEqual({ name: "accounts.add" });
    expect(m("DELETE", "accounts/kabc1234")).toEqual({ name: "accounts.remove", slotId: "kabc1234" });
    expect(m("POST", "sync")).toEqual({ name: "sync" });
    expect(m("GET", "models")).toEqual({ name: "models" });
    expect(m("GET", "environments")).toEqual({ name: "environments" });
    expect(m("POST", "projects")).toEqual({ name: "projects.create" });
    expect(m("POST", "agents")).toEqual({ name: "agents.create" });
    for (const [action, method] of [["transcript", "GET"], ["stream", "GET"], ["send", "POST"], ["steer", "POST"], ["cancel", "POST"]] as const) {
      expect(m(method, `agents/kabc1234/bc-1/${action}`)).toEqual({ name: `agents.${action}`, slotId: "kabc1234", agentId: "bc-1" });
    }
    expect(m("GET", "bots")).toEqual({ name: "bots.list" });
    expect(m("POST", "bots")).toEqual({ name: "bots.create" });
    expect(m("DELETE", "bots/kabc1234/4000000000000000001")).toEqual({ name: "bots.remove", slotId: "kabc1234", botId: "4000000000000000001" });
    for (const [action, method] of [["entries", "GET"], ["send", "POST"], ["interrupt", "POST"]] as const) {
      expect(m(method, `bots/kabc1234/77/${action}`)).toEqual({ name: `bots.${action}`, slotId: "kabc1234", botId: "77" });
    }
  });

  it("answers 'method' for a real path under the wrong verb, undefined for the rest", () => {
    expect(m("PUT", "accounts")).toBe("method");
    expect(m("GET", "sync")).toBe("method");
    expect(m("GET", "agents/kabc1234/bc-1/send")).toBe("method");
    expect(m("GET", "bots/kabc1234/77")).toBe("method");
    expect(m("GET", "")).toBeUndefined();
    expect(m("GET", "nope")).toBeUndefined();
    expect(m("GET", "agents/kabc1234/bc-1/explode")).toBeUndefined();
    expect(m("GET", "agents/kabc1234/bc-1")).toBeUndefined();
    expect(m("DELETE", "accounts/NOT-A-SLOT")).toBeUndefined();
    expect(m("GET", "agents/kabc1234/a%2Fb/stream")).toBeUndefined();
    expect(m("GET", "bots/kabc1234/abc/entries")).toBeUndefined();
    expect(m("POST", "accounts/kabc1234/extra")).toBeUndefined();
  });
});
