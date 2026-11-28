import { describe, expect, it } from "vitest";
import type { Verified } from "./auth";
import { authenticate } from "./auth";
import type { Env } from "./env";
import { screenRelayPresence, screenRelayRoute } from "./screen-relay-room";

const user: Verified = { userId: "local", orgId: "local", kind: "user" };

function fakeRooms() {
  const seen: { name: string; url: string; headers: Headers }[] = [];
  const ns = {
    idFromName: (name: string) => name,
    get: (name: string) => ({
      fetch: async (request: Request) => {
        seen.push({ name, url: request.url, headers: request.headers });
        return new Response("ok");
      }
    })
  } as unknown as DurableObjectNamespace;
  return { env: { SCREEN_RELAY: ns } as Pick<Env, "SCREEN_RELAY">, seen };
}

const ws = (path: string, headers: Record<string, string> = {}) =>
  new Request(`https://edge${path}`, { headers: { upgrade: "websocket", ...headers } });

describe("screen relay route", () => {
  it("encodes presence as 0x10 + u32be viewer count", () => {
    expect([...screenRelayPresence(0)]).toEqual([0x10, 0, 0, 0, 0]);
    expect([...screenRelayPresence(258)]).toEqual([0x10, 0, 0, 1, 2]);
  });

  it("scopes the room to the verified caller and stamps identity", async () => {
    const { env, seen } = fakeRooms();
    const request = ws("/screen/s1/ws?role=viewer", { "x-zeron-auth-user": "spoofed", "x-zeron-room-kind": "workspace" });
    await screenRelayRoute(request, env, user, new URL(request.url));
    expect(seen[0].name).toBe("screen1/local/local/s1");
    expect(seen[0].url).toBe("https://screen-relay/ws?role=viewer");
    expect(seen[0].headers.get("x-zeron-auth-user")).toBe("local");
    expect(seen[0].headers.get("x-zeron-room-kind")).toBeNull();
  });

  it("ignores other paths and refuses bad requests", async () => {
    const { env } = fakeRooms();
    const route = (request: Request) => screenRelayRoute(request, env, user, new URL(request.url));
    expect(route(ws("/preview/org/ws"))).toBeUndefined();
    expect(route(ws("/screen/../ws?role=host"))).toBeUndefined();
    expect((route(ws("/screen/s1/ws?role=owner")) as Response).status).toBe(400);
    expect((route(new Request("https://edge/screen/s1/ws?role=host")) as Response).status).toBe(426);
  });

  it("needs a registered device's bearer under device keys", async () => {
    const env = { AUTH_MODE: "device-keys", DEVICE_AUTH_SECRET: "secret" } as Env;
    expect(await authenticate(env, ws("/screen/s1/ws?role=host"))).toBeUndefined();
    expect(await authenticate(env, ws("/screen/s1/ws?role=host", { authorization: "Bearer zd1.forged" }))).toBeUndefined();
  });
});
