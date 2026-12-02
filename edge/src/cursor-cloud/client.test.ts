import { describe, expect, it } from "vitest";
import { CursorApiError, CursorClient } from "./client";

const KEY = "cursor_secret_key_123";

const recorder = (respond: (url: URL, init: RequestInit) => Response) => {
  const calls: { url: URL; init: RequestInit; headers: Headers }[] = [];
  const fetchImpl = (async (input: string, init: RequestInit) => {
    const url = new URL(input);
    calls.push({ url, init, headers: new Headers(init.headers) });
    return respond(url, init);
  }) as unknown as typeof fetch;
  return { calls, client: new CursorClient({ apiKey: KEY, baseUrl: "https://cursor.test/", fetch: fetchImpl }) };
};
const ok = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

describe("CursorClient", () => {
  it("authenticates with Basic base64(key:) and targets /v1/me first", async () => {
    const { calls, client } = recorder(() => ok({ apiKeyName: "k" }));
    expect(await client.me()).toEqual({ apiKeyName: "k" });
    expect(calls).toHaveLength(1);
    expect(calls[0]!.url.toString()).toBe("https://cursor.test/v1/me");
    expect(calls[0]!.headers.get("authorization")).toBe(`Basic ${btoa(`${KEY}:`)}`);
  });

  it("falls back from /v1/me to /v0/me on 404 or 403, but never on 401 or 5xx", async () => {
    for (const status of [404, 403]) {
      const { calls, client } = recorder((url) =>
        url.pathname === "/v1/me"
          ? ok({ code: status === 403 ? "permission_denied" : "not_found", message: "[permission_denied] Error" }, status)
          : ok({ apiKeyName: "legacy-key", userEmail: "a@b.c" })
      );
      expect(await client.me()).toEqual({ apiKeyName: "legacy-key", userEmail: "a@b.c" });
      expect(calls.map((c) => c.url.pathname)).toEqual(["/v1/me", "/v0/me"]);
    }

    const rejected = recorder(() => ok({ error: "unauthorized", message: "bad key" }, 401));
    const err401 = (await rejected.client.me().catch((e) => e)) as CursorApiError;
    expect([err401.status, err401.code]).toEqual([403, "cursor_key_rejected"]);
    expect(rejected.calls.map((c) => c.url.pathname)).toEqual(["/v1/me"]);

    const outage = recorder(() => ok({ error: "boom" }, 500));
    const err500 = (await outage.client.me().catch((e) => e)) as CursorApiError;
    expect([err500.status, err500.code]).toEqual([502, "upstream_error"]);
    expect(outage.calls.map((c) => c.url.pathname)).toEqual(["/v1/me"]);
  });

  it("covers every endpoint with the right method, path, query and body", async () => {
    const { calls, client } = recorder(() => ok({}));
    await client.models();
    await client.environments();
    await client.listProjects({ cursor: "c", limit: 5, includeArchived: true });
    await client.listProjectAgents("p/1");
    await client.createProject({ name: "x" });
    await client.listAgents({ includeArchived: true });
    await client.getAgent("bc-1");
    await client.createAgent({ prompt: { text: "go" } });
    await client.conversation("bc-1");
    await client.listRuns("bc-1");
    await client.createRun("bc-1", { prompt: { text: "more" } });
    await client.steerRun("bc-1", "run-1", { prompt: { text: "left" } });
    await client.cancelRun("bc-1", "run-1");
    await client.createBotSession({ name: "n", description: "d" });
    await client.sendBotMessage("77", { text: "hi" });
    await client.botEntries("77", { afterUpdatedSeq: "-1", limit: 10 });
    await client.interruptBot("77", { reason: "stop" });
    await client.deleteBot("77");
    expect(calls.map((c) => `${c.init.method} ${c.url.pathname}${c.url.search}`)).toEqual([
      "GET /v1/models",
      "GET /v1/environments",
      "GET /v1/projects?cursor=c&limit=5&includeArchived=true",
      "GET /v1/projects/p%2F1/agents",
      "POST /v1/projects",
      "GET /v1/agents?includeArchived=true",
      "GET /v1/agents/bc-1",
      "POST /v1/agents",
      "GET /v0/agents/bc-1/conversation",
      "GET /v1/agents/bc-1/runs",
      "POST /v1/agents/bc-1/runs",
      "POST /v1/agents/bc-1/runs/run-1/steer",
      "POST /v1/agents/bc-1/runs/run-1/cancel",
      "POST /v0/grokbot/sessions",
      "POST /v0/grokbot/sessions/77/messages",
      "GET /v0/grokbot/sessions/77/entries?afterUpdatedSeq=-1&limit=10",
      "POST /v0/grokbot/sessions/77/interrupt",
      "DELETE /v0/grokbot/sessions/77"
    ]);
    expect(JSON.parse(calls[12]!.init.body as string)).toEqual({});
    expect(JSON.parse(calls[13]!.init.body as string)).toEqual({ name: "n", description: "d" });
  });

  it("streams with the resume cursor as ?cursor= and Last-Event-ID", async () => {
    const { calls, client } = recorder(() => new Response("id: 1\nevent: done\ndata: {}\n\n", { headers: { "content-type": "text/event-stream" } }));
    const res = await client.streamAgent("bc-1", { cursor: "e7" });
    expect(await res.text()).toContain("event: done");
    expect(calls[0]!.url.pathname).toBe("/v1/agents/bc-1/stream");
    expect(calls[0]!.url.searchParams.get("cursor")).toBe("e7");
    expect(calls[0]!.headers.get("last-event-id")).toBe("e7");
    expect(calls[0]!.headers.get("accept")).toBe("text/event-stream");
  });

  it("reads a bare array as {items} and an empty body as {}", async () => {
    expect(await recorder(() => ok([{ id: "a" }])).client.models()).toEqual({ items: [{ id: "a" }] });
    expect(await recorder(() => new Response(null, { status: 204 })).client.deleteBot("1")).toEqual({});
  });

  it("maps upstream failures and never relays a 401 or echoes the key", async () => {
    const run = async (status: number, body: unknown) => {
      try {
        await recorder(() => ok(body, status)).client.me();
      } catch (e) {
        return e as CursorApiError;
      }
      throw new Error("expected a failure");
    };
    const rejected = await run(401, { error: "unauthorized", message: `bad key ${KEY} / ${btoa(`${KEY}:`)}` });
    expect(rejected).toBeInstanceOf(CursorApiError);
    expect([rejected.status, rejected.code]).toEqual([403, "cursor_key_rejected"]);
    expect(rejected.message).not.toContain(KEY);
    expect(rejected.message).not.toContain(btoa(`${KEY}:`));
    expect(rejected.message).toContain("[redacted]");
    expect((await run(404, { error: { code: "agent_not_found", message: "no" } })).code).toBe("agent_not_found");
    expect((await run(429, {})).code).toBe("rate_limited");
    expect((await run(500, "boom")).status).toBe(502);
    expect((await run(500, "boom")).code).toBe("upstream_error");
    expect((await run(409, { message: "x".repeat(1000) })).message.length).toBe(300);

    // Cursor Connect/aiserver 403 permission_denied envelope: extract & scrub details[].debug.details.detail.
    const denied = await run(403, {
      code: "permission_denied",
      message: "[permission_denied] Error",
      details: [
        {
          type: "aiserver.v1.ErrorDetails",
          debug: {
            error: "ERROR_NOT_HIGH_ENOUGH_PERMISSIONS",
            details: {
              title: "Access Denied",
              detail: `Service tokens are not permitted for ${KEY} (${btoa(`${KEY}:`)})`
            }
          }
        }
      ]
    });
    expect([denied.status, denied.code]).toEqual([403, "permission_denied"]);
    expect(denied.message).toBe("Service tokens are not permitted for [redacted] ([redacted])");

    // Also prefers nested detail when top-level message is missing, capped at MAX_ERROR_MESSAGE.
    const missingMsg = await run(403, {
      code: "permission_denied",
      details: [{ debug: { details: { detail: "d".repeat(500) } } }]
    });
    expect(missingMsg.message).toBe("d".repeat(300));

    // Keeps a specific top-level message rather than replacing it with nested detail.
    const specificMsg = await run(403, {
      code: "permission_denied",
      message: "Specific top-level error",
      details: [{ debug: { details: { detail: "Nested detail" } } }]
    });
    expect(specificMsg.message).toBe("Specific top-level error");
  });

  it("reports transport failures without the key, and non-JSON bodies as upstream_invalid", async () => {
    const down = new CursorClient({ apiKey: KEY, fetch: (async () => { throw new TypeError(`connect failed for ${KEY}`); }) as unknown as typeof fetch });
    const error = (await down.me().catch((e) => e)) as CursorApiError;
    expect([error.status, error.code]).toEqual([502, "upstream_unreachable"]);
    expect(error.message).not.toContain(KEY);
    const html = recorder(() => new Response("<html>", { status: 200 })).client;
    expect(((await html.me().catch((e) => e)) as CursorApiError).code).toBe("upstream_invalid");
  });
});
