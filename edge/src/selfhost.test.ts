import { describe, expect, it } from "vitest";
import type { Env } from "./env";
import { parseOrigin, publicOriginFromEnv, selfhostHealth, selfhostHealthWithPin, selfhostRefusal } from "./selfhost";

const env = (vars: Partial<Env>): Env => ({ WORKOS_CLIENT_ID: "", AUTH_MODE: "none", ...vars }) as Env;

describe("parseOrigin", () => {
  it("keeps scheme, host and port only", () => {
    expect(parseOrigin(" https://zeron.example:8787/path?q=1 ")).toBe("https://zeron.example:8787");
    expect(parseOrigin("http://192.168.1.10:8787")).toBe("http://192.168.1.10:8787");
  });

  it("rejects credentials, other schemes and junk", () => {
    expect(parseOrigin("https://user:pass@evil.test")).toBeUndefined();
    expect(parseOrigin("javascript:alert(1)")).toBeUndefined();
    expect(parseOrigin("ftp://x")).toBeUndefined();
    expect(parseOrigin("192.168.1.10:8787")).toBeUndefined();
    expect(parseOrigin("")).toBeUndefined();
  });
});

describe("selfhost /health", () => {
  it("advertises the identity and no public origin by default", () => {
    expect(selfhostHealth(env({}))).toEqual({ ok: true, auth: "none", userId: "local", orgId: "local" });
  });

  it("advertises PUBLIC_ORIGIN normalized", () => {
    const health = selfhostHealth(
      env({ PUBLIC_ORIGIN: "http://mac.local:8787/", SELFHOST_USER_ID: "dan", SELFHOST_ORG_ID: "home" })
    );
    expect(health).toEqual({
      ok: true,
      auth: "none",
      userId: "dan",
      orgId: "home",
      publicOrigin: "http://mac.local:8787"
    });
  });

  it("drops a blank or invalid PUBLIC_ORIGIN", () => {
    expect(publicOriginFromEnv(env({ PUBLIC_ORIGIN: "  " }))).toBeUndefined();
    expect(publicOriginFromEnv(env({ PUBLIC_ORIGIN: "mac.local:8787" }))).toBeUndefined();
    expect(selfhostHealth(env({ PUBLIC_ORIGIN: "nope" }))).not.toHaveProperty("publicOrigin");
  });
});

describe("selfhost /health with device keys", () => {
  it("adds edgePin to an open edge without changing its auth (transition)", async () => {
    const health = await selfhostHealthWithPin(env({ DEVICE_AUTH_SECRET: "s" }));
    expect(health).toMatchObject({ ok: true, auth: "none", userId: "local", orgId: "local" });
    expect(health).toHaveProperty("edgePin", expect.stringMatching(/^[0-9a-f]{16}$/));
    expect(await selfhostHealthWithPin(env({}))).toEqual(selfhostHealth(env({})));
  });

  it("device-keys advertises its pin and origin, not the identity", async () => {
    const health = await selfhostHealthWithPin(env({ AUTH_MODE: "device-keys", DEVICE_AUTH_SECRET: "s", PUBLIC_ORIGIN: "https://zeron.example" }));
    expect(health).toEqual({ ok: true, auth: "device-keys", publicOrigin: "https://zeron.example", edgePin: expect.any(String) });
  });
});

describe("selfhostRefusal", () => {
  const open = env({});
  const published = env({ PUBLIC_ORIGIN: "https://zeron.example" });
  /** A request as workerd hands it over: the URL is built from the Host header. */
  const request = (url: string, headers: Record<string, string> = {}) =>
    new Request(url, { headers: { host: new URL(url).host, ...headers } });

  it("serves native clients on loopback, an IP address or PUBLIC_ORIGIN's host", () => {
    for (const url of [
      "http://localhost:8787/registry/local/ws",
      "http://127.0.0.1:8787/health",
      "http://[::1]:8787/tail/abc",
      "http://edge.localhost:8787/tail/abc",
      // A LAN address from the pairing QR, and a tailnet address.
      "http://192.168.1.10:8787/session/abc/ws",
      "http://10.0.0.1:20008/session/abc/ws",
      "http://[fd7a:115c:a1e0::1]:20008/session/abc/ws"
    ]) {
      expect(selfhostRefusal(open, request(url)), url).toBeUndefined();
      expect(selfhostRefusal(published, request(url)), url).toBeUndefined();
    }
    // Behind the reverse proxy, whichever Host it passes on.
    expect(selfhostRefusal(published, request("https://zeron.example/session/abc/ws"))).toBeUndefined();
    expect(selfhostRefusal(published, request("http://ZERON.example:8787/tail/abc"))).toBeUndefined();
    // The engine and the pairing QR send a bearer or `?token=`; still native.
    expect(
      selfhostRefusal(open, request("http://localhost:8787/tail/abc?token=x", { authorization: "Bearer local@local" }))
    ).toBeUndefined();
  });

  it("refuses anything a web page sends", () => {
    for (const origin of ["https://evil.example", "http://localhost:8787", "https://zeron.example", "null"]) {
      expect(selfhostRefusal(published, request("http://localhost:8787/registry/local/ws", { origin })), origin).toMatch(
        /web pages/
      );
    }
  });

  it("refuses a DNS name that is not PUBLIC_ORIGIN's", () => {
    // A rebinding page: its own name, resolved to the edge's address.
    expect(selfhostRefusal(open, request("http://evil.example:8787/registry/local/ws"))).toMatch(/"evil.example"/);
    expect(selfhostRefusal(published, request("http://evil.example/registry/local/ws"))).toMatch(/PUBLIC_ORIGIN/);
    expect(selfhostRefusal(published, request("http://zeron.example.evil.test/x"))).toBeDefined();
    expect(selfhostRefusal(published, request("http://notlocalhost/x"))).toBeDefined();
    // Not an IP address, whatever it looks like.
    expect(selfhostRefusal(open, request("http://127.0.0.1.evil.test/x"))).toBeDefined();
    // Other names for the edge need PUBLIC_ORIGIN.
    expect(selfhostRefusal(open, request("http://mac.local:8787/x"))).toBeDefined();
    expect(selfhostRefusal(env({ PUBLIC_ORIGIN: "http://mac.local:8787" }), request("http://mac.local:8787/x"))).toBeUndefined();
  });

  it("checks the Host header and the URL", () => {
    const rewritten = new Request("http://localhost:8787/x", { headers: { host: "evil.example" } });
    expect(selfhostRefusal(open, rewritten)).toMatch(/"evil.example"/);
    const forwarded = new Request("http://evil.example/x", { headers: { host: "localhost:8787" } });
    expect(selfhostRefusal(open, forwarded)).toMatch(/"evil.example"/);
    expect(selfhostRefusal(open, new Request("http://localhost:8787/x", { headers: { host: "a b" } }))).toBeDefined();
    expect(selfhostRefusal(open, new Request("http://localhost:8787/x"))).toBeUndefined();
  });

  it("still turns web pages away under device-keys", () => {
    const keyed = env({ AUTH_MODE: "device-keys", PUBLIC_ORIGIN: "https://zeron.example" });
    expect(selfhostRefusal(keyed, request("https://zeron.example/v1/devices/pair", { origin: "https://evil.example" }))).toMatch(/web pages/);
    expect(selfhostRefusal(keyed, request("https://zeron.example/v1/devices/pair"))).toBeUndefined();
  });

  it("leaves the token-checked modes alone", () => {
    for (const AUTH_MODE of ["workos", "dev"]) {
      const request = new Request("https://edge.zeron.sh/x", { headers: { origin: "https://app.example" } });
      expect(selfhostRefusal(env({ AUTH_MODE }), request)).toBeUndefined();
    }
  });
});
