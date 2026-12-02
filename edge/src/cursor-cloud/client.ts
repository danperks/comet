/**
 * Typed client for the Cursor Cloud API (`https://api.cursor.com`): the /v1
 * Cloud Agents + Projects surface, the /v0 identity and conversation reads,
 * and the /v0/grokbot Bots (Grok Bot) sessions. One client per API key, used
 * only inside the account DO: the key leaves this module in exactly one
 * place, the `Authorization` header, and never in an error or a log line.
 *
 * Responses are returned as parsed JSON of unknown shape; normalize.ts turns
 * them into Zeron's shapes.
 */

export const DEFAULT_CURSOR_API_BASE = "https://api.cursor.com";

/** An upstream (or transport) failure, safe to show a user. */
export class CursorApiError extends Error {
  constructor(
    /** The HTTP status Zeron should answer with (upstream's, or 502/504 for transport). */
    readonly status: number,
    readonly code: string,
    message: string
  ) {
    super(message);
  }
}

export interface CursorClientOptions {
  apiKey: string;
  /** Default {@link DEFAULT_CURSOR_API_BASE}; tests point it at a fake. */
  baseUrl?: string;
  fetch?: typeof fetch;
  /** Per-call timeout for non-streaming calls (default 30s). */
  timeoutMs?: number;
}

type Json = Record<string, unknown>;
type Query = Record<string, string | number | boolean | undefined>;

const MAX_ERROR_MESSAGE = 300;
const GENERIC_BRACKET_MESSAGE = /^\[[^\]]+\](?:\s+Error)?$/i;

const extractDetail = (details: unknown): string | undefined => {
  if (!Array.isArray(details)) return undefined;
  for (const item of details) {
    if (typeof item !== "object" || item === null) continue;
    const debug = (item as { debug?: unknown }).debug;
    if (typeof debug !== "object" || debug === null) continue;
    const inner = (debug as { details?: unknown }).details;
    if (typeof inner !== "object" || inner === null) continue;
    const detail = (inner as { detail?: unknown }).detail;
    if (typeof detail === "string" && detail.trim() !== "") return detail;
  }
  return undefined;
};

export class CursorClient {
  private readonly apiKey: string;
  private readonly base: string;
  private readonly doFetch: typeof fetch;
  private readonly timeoutMs: number;

  constructor(options: CursorClientOptions) {
    this.apiKey = options.apiKey;
    this.base = (options.baseUrl ?? DEFAULT_CURSOR_API_BASE).replace(/\/+$/, "");
    this.doFetch = options.fetch ?? ((input, init) => fetch(input, init));
    this.timeoutMs = options.timeoutMs ?? 30_000;
  }

  // ── identity & catalog ───────────────────────────────────────────────────
  me = async (): Promise<Json> => {
    try {
      return await this.call("GET", "/v1/me");
    } catch (e) {
      if (e instanceof CursorApiError && e.code !== "cursor_key_rejected" && (e.status === 403 || e.status === 404)) {
        return this.call("GET", "/v0/me");
      }
      throw e;
    }
  };
  models = (): Promise<unknown> => this.call("GET", "/v1/models");
  environments = (): Promise<unknown> => this.call("GET", "/v1/environments");

  // ── projects ─────────────────────────────────────────────────────────────
  listProjects = (query: { cursor?: string; limit?: number; includeArchived?: boolean } = {}): Promise<Json> =>
    this.call("GET", "/v1/projects", { query });
  listProjectAgents = (projectId: string, query: { cursor?: string; limit?: number } = {}): Promise<Json> =>
    this.call("GET", `/v1/projects/${seg(projectId)}/agents`, { query });
  createProject = (body: Json): Promise<Json> => this.call("POST", "/v1/projects", { body });

  // ── agents ───────────────────────────────────────────────────────────────
  listAgents = (query: { cursor?: string; limit?: number; includeArchived?: boolean } = {}): Promise<Json> =>
    this.call("GET", "/v1/agents", { query });
  getAgent = (agentId: string): Promise<Json> => this.call("GET", `/v1/agents/${seg(agentId)}`);
  createAgent = (body: Json): Promise<Json> => this.call("POST", "/v1/agents", { body });
  conversation = (agentId: string): Promise<Json> => this.call("GET", `/v0/agents/${seg(agentId)}/conversation`);
  listRuns = (agentId: string, query: { cursor?: string; limit?: number } = {}): Promise<Json> =>
    this.call("GET", `/v1/agents/${seg(agentId)}/runs`, { query });
  /** Send a message: a new run on the agent. */
  createRun = (agentId: string, body: Json): Promise<Json> => this.call("POST", `/v1/agents/${seg(agentId)}/runs`, { body });
  steerRun = (agentId: string, runId: string, body: Json): Promise<Json> =>
    this.call("POST", `/v1/agents/${seg(agentId)}/runs/${seg(runId)}/steer`, { body });
  cancelRun = (agentId: string, runId: string): Promise<Json> =>
    this.call("POST", `/v1/agents/${seg(agentId)}/runs/${seg(runId)}/cancel`, { body: {} });

  /**
   * The agent's SSE stream, resumed after `cursor` (an event id from an
   * earlier frame). Returns the live response; the caller owns its body.
   * No timeout: the stream lives as long as the caller reads it.
   */
  async streamAgent(agentId: string, options: { cursor?: string; signal?: AbortSignal } = {}): Promise<Response> {
    const headers = this.headers({ accept: "text/event-stream" });
    if (options.cursor) headers.set("last-event-id", options.cursor);
    const res = await this.send("GET", `/v1/agents/${seg(agentId)}/stream`, { cursor: options.cursor }, headers, undefined, options.signal);
    if (!res.ok) throw await this.failure(res);
    if (!res.body) throw new CursorApiError(502, "upstream_invalid", "Cursor returned an empty stream.");
    return res;
  }

  // ── bots (Grok Bot) ──────────────────────────────────────────────────────
  /** Get-or-create by name; there is no list endpoint. */
  createBotSession = (body: { name: string; description?: string }): Promise<Json> => this.call("POST", "/v0/grokbot/sessions", { body });
  sendBotMessage = (sessionId: string, body: { text: string; messageId?: string }): Promise<Json> =>
    this.call("POST", `/v0/grokbot/sessions/${seg(sessionId)}/messages`, { body });
  botEntries = (sessionId: string, query: { afterUpdatedSeq?: string; limit?: number } = {}): Promise<Json> =>
    this.call("GET", `/v0/grokbot/sessions/${seg(sessionId)}/entries`, { query });
  interruptBot = (sessionId: string, body: { reason?: string } = {}): Promise<Json> =>
    this.call("POST", `/v0/grokbot/sessions/${seg(sessionId)}/interrupt`, { body });
  deleteBot = (sessionId: string): Promise<Json> => this.call("DELETE", `/v0/grokbot/sessions/${seg(sessionId)}`);

  // ── plumbing ─────────────────────────────────────────────────────────────

  private headers(extra: Record<string, string> = {}): Headers {
    // Basic base64(apiKey:) — the key's only exit.
    return new Headers({ authorization: `Basic ${btoa(`${this.apiKey}:`)}`, "user-agent": "zeron-edge", ...extra });
  }

  private async send(
    method: string,
    path: string,
    query: Query | undefined,
    headers: Headers,
    body: unknown,
    signal?: AbortSignal
  ): Promise<Response> {
    const url = new URL(this.base + path);
    for (const [key, value] of Object.entries(query ?? {})) {
      if (value !== undefined) url.searchParams.set(key, String(value));
    }
    if (body !== undefined) headers.set("content-type", "application/json");
    try {
      return await this.doFetch(url.toString(), {
        method,
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
        signal
      });
    } catch (e) {
      const timedOut = e instanceof Error && (e.name === "TimeoutError" || e.name === "AbortError");
      throw new CursorApiError(
        timedOut ? 504 : 502,
        timedOut ? "upstream_timeout" : "upstream_unreachable",
        timedOut ? "Cursor did not answer in time." : "Could not reach Cursor."
      );
    }
  }

  private async call(method: string, path: string, options: { query?: Query; body?: unknown } = {}): Promise<Json> {
    const res = await this.send(method, path, options.query, this.headers(), options.body, AbortSignal.timeout(this.timeoutMs));
    if (!res.ok) throw await this.failure(res);
    const text = await res.text().catch(() => "");
    if (text.trim() === "") return {};
    try {
      const parsed = JSON.parse(text) as unknown;
      // A bare array (some list endpoints) reads as {items}.
      return Array.isArray(parsed) ? { items: parsed } : ((parsed ?? {}) as Json);
    } catch {
      throw new CursorApiError(502, "upstream_invalid", "Cursor returned a response that is not JSON.");
    }
  }

  /** An upstream error as a {@link CursorApiError}: its own message, trimmed, key scrubbed. */
  private async failure(res: Response): Promise<CursorApiError> {
    let message = "";
    let code = "";
    try {
      const raw = (await res.json()) as unknown;
      if (typeof raw === "object" && raw !== null) {
        const body = raw as { error?: unknown; message?: unknown; code?: unknown; details?: unknown };
        const nested = typeof body.error === "object" && body.error !== null ? (body.error as { message?: unknown; code?: unknown }) : undefined;
        const topMessage = [nested?.message, body.message].find((m) => typeof m === "string") as string | undefined;
        const detail = extractDetail(body.details);
        const topGeneric = !topMessage || topMessage.trim() === "" || GENERIC_BRACKET_MESSAGE.test(topMessage.trim());
        message = (topGeneric && detail) || topMessage || (typeof body.error === "string" ? body.error : "") || "";
        code = ([nested?.code, body.code].find((c) => typeof c === "string") as string) ?? "";
      }
    } catch {
      /* not JSON */
    }
    message = this.scrub(message).slice(0, MAX_ERROR_MESSAGE) || `Cursor answered ${res.status}.`;
    // Never relay a 401: Zeron clients read it as "your Zeron session expired".
    // A rejected key is a 403 about the Cursor key.
    if (res.status === 401) return new CursorApiError(403, "cursor_key_rejected", message);
    const passthrough = new Map([
      [400, "bad_request"],
      [403, "forbidden"],
      [404, "not_found"],
      [409, "conflict"],
      [429, "rate_limited"]
    ]);
    const fallback = passthrough.get(res.status);
    return new CursorApiError(fallback ? res.status : 502, code || fallback || "upstream_error", message);
  }

  private scrub(text: string): string {
    return text.split(this.apiKey).join("[redacted]").split(btoa(`${this.apiKey}:`)).join("[redacted]");
  }
}

/** One path segment, encoded: an id from a request can never add a segment. */
const seg = (id: string): string => encodeURIComponent(id);
