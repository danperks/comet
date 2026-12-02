/**
 * Pure translators from the Cursor Cloud API's wire shapes to Zeron's own:
 * /v1 agents, projects, runs, models, environments; /v0 conversation
 * messages; /v1 SSE stream frames; /v0/grokbot entries and turn status.
 *
 * Defensive on purpose: upstream shapes grow fields, and a malformed item is
 * skipped (or reads as "unknown"), never a thrown 500 for a whole list.
 */

type Json = Record<string, unknown>;

const isObject = (value: unknown): value is Json => typeof value === "object" && value !== null && !Array.isArray(value);
const str = (value: unknown): string | undefined => (typeof value === "string" && value !== "" ? value : undefined);
const num = (value: unknown): number | undefined => (typeof value === "number" && Number.isFinite(value) ? value : undefined);
const ms = (value: unknown): number | undefined => {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value === "string") {
    const parsed = Date.parse(value);
    return Number.isNaN(parsed) ? undefined : parsed;
  }
  return undefined;
};

/** The items of a list response: `{items}` (or a bare array). */
export const itemsOf = (raw: unknown): unknown[] => {
  if (Array.isArray(raw)) return raw;
  if (isObject(raw) && Array.isArray(raw.items)) return raw.items;
  return [];
};

/** The next page's cursor of a list response, if there is one. */
export const nextCursorOf = (raw: unknown): string | undefined => (isObject(raw) ? str(raw.nextCursor) : undefined);

// ── identity ────────────────────────────────────────────────────────────────

export interface CursorIdentity {
  apiKeyName: string;
  email?: string;
  createdAt?: number;
}

export const normalizeMe = (raw: unknown): CursorIdentity | undefined => {
  if (!isObject(raw)) return undefined;
  const apiKeyName = str(raw.apiKeyName);
  if (!apiKeyName) return undefined;
  const email = str(raw.userEmail);
  const createdAt = ms(raw.createdAt);
  return { apiKeyName, ...(email ? { email } : {}), ...(createdAt === undefined ? {} : { createdAt }) };
};

// ── agents, projects, runs ──────────────────────────────────────────────────

export type CursorLifecycle = "ACTIVE" | "IDLE" | "ARCHIVED";

export interface CursorAgent {
  id: string;
  name?: string;
  status: CursorLifecycle;
  url?: string;
  repos: { url: string; startingRef?: string; prUrl?: string }[];
  createdAt: number;
  updatedAt: number;
  latestRunId?: string;
  metadata?: Record<string, string>;
}

const lifecycle = (value: unknown): CursorLifecycle => (value === "ARCHIVED" || value === "IDLE" ? value : "ACTIVE");

export const normalizeAgent = (raw: unknown): CursorAgent | undefined => {
  if (!isObject(raw)) return undefined;
  const id = str(raw.id);
  if (!id) return undefined;
  const repos = Array.isArray(raw.repos)
    ? raw.repos.flatMap((r): CursorAgent["repos"] => {
        if (!isObject(r) || !str(r.url)) return [];
        return [{ url: r.url as string, ...(str(r.startingRef) ? { startingRef: r.startingRef as string } : {}), ...(str(r.prUrl) ? { prUrl: r.prUrl as string } : {}) }];
      })
    : [];
  const createdAt = ms(raw.createdAt) ?? 0;
  return {
    id,
    ...(str(raw.name) ? { name: raw.name as string } : {}),
    status: lifecycle(raw.status),
    ...(str(raw.url) ? { url: raw.url as string } : {}),
    repos,
    createdAt,
    updatedAt: ms(raw.updatedAt) ?? createdAt,
    ...(str(raw.latestRunId) ? { latestRunId: raw.latestRunId as string } : {}),
    ...(isObject(raw.metadata) ? { metadata: raw.metadata as Record<string, string> } : {})
  };
};

export interface CursorProject {
  id: string;
  name?: string;
  status: "ACTIVE" | "ARCHIVED";
  coordinatorAgentId?: string;
  url?: string;
  createdAt: number;
  updatedAt: number;
}

export const normalizeProject = (raw: unknown): CursorProject | undefined => {
  if (!isObject(raw)) return undefined;
  const id = str(raw.id);
  if (!id) return undefined;
  const createdAt = ms(raw.createdAt) ?? 0;
  return {
    id,
    ...(str(raw.name) ? { name: raw.name as string } : {}),
    status: raw.status === "ARCHIVED" ? "ARCHIVED" : "ACTIVE",
    ...(str(raw.coordinatorAgentId) ? { coordinatorAgentId: raw.coordinatorAgentId as string } : {}),
    ...(str(raw.url) ? { url: raw.url as string } : {}),
    createdAt,
    updatedAt: ms(raw.updatedAt) ?? createdAt
  };
};

export type CursorRunStatus = "CREATING" | "RUNNING" | "WAITING_FOR_BACKGROUND_WORK" | "FINISHED" | "ERROR" | "CANCELLED" | "EXPIRED";

export interface CursorRun {
  id: string;
  agentId?: string;
  status: CursorRunStatus;
  /** Whether more output is still to come. */
  active: boolean;
  createdAt?: number;
  updatedAt?: number;
  durationMs?: number;
  result?: string;
  error?: { code: string; message: string };
  git?: { branches: { repoUrl: string; branch?: string; prUrl?: string }[] };
}

const RUN_STATUSES = new Set<string>(["CREATING", "RUNNING", "WAITING_FOR_BACKGROUND_WORK", "FINISHED", "ERROR", "CANCELLED", "EXPIRED"]);
const runStatus = (value: unknown): CursorRunStatus => (typeof value === "string" && RUN_STATUSES.has(value) ? (value as CursorRunStatus) : "RUNNING");
/** Statuses a run still produces output in. */
export const isActiveRunStatus = (status: CursorRunStatus): boolean => status === "CREATING" || status === "RUNNING" || status === "WAITING_FOR_BACKGROUND_WORK";

export const normalizeRun = (raw: unknown): CursorRun | undefined => {
  if (!isObject(raw)) return undefined;
  const id = str(raw.id) ?? str(raw.runId);
  if (!id) return undefined;
  const status = runStatus(raw.status);
  const error = isObject(raw.error) && str(raw.error.message) ? { code: str(raw.error.code) ?? "error", message: raw.error.message as string } : undefined;
  const git = isObject(raw.git) && Array.isArray(raw.git.branches)
    ? {
        branches: raw.git.branches.flatMap((b) =>
          isObject(b) && str(b.repoUrl)
            ? [{ repoUrl: b.repoUrl as string, ...(str(b.branch) ? { branch: b.branch as string } : {}), ...(str(b.prUrl) ? { prUrl: b.prUrl as string } : {}) }]
            : []
        )
      }
    : undefined;
  return {
    id,
    ...(str(raw.agentId) ? { agentId: raw.agentId as string } : {}),
    status,
    active: isActiveRunStatus(status),
    ...(ms(raw.createdAt) === undefined ? {} : { createdAt: ms(raw.createdAt) }),
    ...(ms(raw.updatedAt) === undefined ? {} : { updatedAt: ms(raw.updatedAt) }),
    ...(num(raw.durationMs) === undefined ? {} : { durationMs: num(raw.durationMs) }),
    ...(str(raw.result) ? { result: raw.result as string } : {}),
    ...(error ? { error } : {}),
    ...(git ? { git } : {})
  };
};

export const normalizeRuns = (raw: unknown): CursorRun[] => itemsOf(raw).flatMap((r) => normalizeRun(r) ?? []);

/** The run in a create-agent / create-run / create-project response. */
export const runOf = (raw: unknown): CursorRun | undefined => (isObject(raw) ? normalizeRun(raw.run) : undefined);

// ── models & environments ───────────────────────────────────────────────────

export interface CursorModel {
  id: string;
  displayName: string;
  description?: string;
  aliases?: string[];
  parameters?: unknown[];
  variants?: unknown[];
}

export const normalizeModels = (raw: unknown): CursorModel[] =>
  itemsOf(raw).flatMap((m): CursorModel[] => {
    if (!isObject(m)) return [];
    const id = str(m.id);
    if (!id) return [];
    return [
      {
        id,
        displayName: str(m.displayName) ?? id,
        ...(str(m.description) ? { description: m.description as string } : {}),
        ...(Array.isArray(m.aliases) ? { aliases: m.aliases.filter((a): a is string => typeof a === "string") } : {}),
        ...(Array.isArray(m.parameters) ? { parameters: m.parameters } : {}),
        ...(Array.isArray(m.variants) ? { variants: m.variants } : {})
      }
    ];
  });

export interface CursorEnvironment {
  id: string;
  name?: string;
  [field: string]: unknown;
}

/** Environments keep their upstream fields (they are catalog data, not secrets) under a stable `id`. */
export const normalizeEnvironments = (raw: unknown): CursorEnvironment[] =>
  itemsOf(raw).flatMap((e): CursorEnvironment[] => {
    if (!isObject(e)) return [];
    const id = str(e.id) ?? str(e.name);
    if (!id) return [];
    return [{ ...e, id }];
  });

// ── /v0 conversation ────────────────────────────────────────────────────────

export interface CursorMessage {
  id: string;
  role: "user" | "assistant";
  text: string;
}

/** `{id, messages: [{id, type: user_message|assistant_message, text}]}` → ordered messages. */
export const normalizeConversation = (raw: unknown): CursorMessage[] => {
  const messages = isObject(raw) && Array.isArray(raw.messages) ? raw.messages : [];
  return messages.flatMap((m, index): CursorMessage[] => {
    if (!isObject(m)) return [];
    const text = typeof m.text === "string" ? m.text : "";
    if (text.trim() === "") return [];
    const type = m.type;
    const role = type === "user_message" || m.role === "user" ? "user" : type === "assistant_message" || m.role === "assistant" ? "assistant" : undefined;
    if (!role) return [];
    return [{ id: str(m.id) ?? `m${index}`, role, text }];
  });
};

// ── /v1 SSE stream ──────────────────────────────────────────────────────────

export interface SseFrame {
  event: string;
  id?: string;
  data: string;
}

/**
 * Incremental parser for `text/event-stream`: feed chunks, get the complete
 * frames so far. Handles CRLF, multi-line `data:`, comments, and a frame split
 * across chunks.
 */
export class SseParser {
  private buffer = "";
  private event = "";
  private id: string | undefined;
  private data: string[] = [];

  push(chunk: string): SseFrame[] {
    this.buffer += chunk;
    const frames: SseFrame[] = [];
    for (;;) {
      const newline = this.buffer.search(/\r\n|\r|\n/);
      if (newline < 0) break;
      const terminator = this.buffer.startsWith("\r\n", newline) ? 2 : 1;
      // A lone trailing CR may be the first half of CRLF: wait for more.
      if (this.buffer[newline] === "\r" && terminator === 1 && newline === this.buffer.length - 1) break;
      const line = this.buffer.slice(0, newline);
      this.buffer = this.buffer.slice(newline + terminator);
      if (line === "") {
        if (this.data.length > 0 || this.event !== "") {
          frames.push({ event: this.event || "message", ...(this.id === undefined ? {} : { id: this.id }), data: this.data.join("\n") });
        }
        this.event = "";
        this.data = [];
        continue;
      }
      if (line.startsWith(":")) continue;
      const colon = line.indexOf(":");
      const field = colon < 0 ? line : line.slice(0, colon);
      const value = colon < 0 ? "" : line.slice(colon + 1).replace(/^ /, "");
      if (field === "event") this.event = value;
      else if (field === "data") this.data.push(value);
      else if (field === "id") this.id = value;
    }
    return frames;
  }
}

export type CursorStreamFrame =
  | { type: "status"; agentId?: string; runId?: string; status: string; state: string; cursor?: string }
  | { type: "assistant"; text: string; cursor?: string }
  | { type: "thinking"; text: string; cursor?: string }
  | {
      type: "tool";
      callId: string;
      name: string;
      status: "running" | "completed";
      targetAgentId?: string;
      args?: unknown;
      result?: unknown;
      truncated?: { args?: boolean; result?: boolean };
      cursor?: string;
    }
  | { type: "interaction"; update: unknown; cursor?: string }
  | { type: "result"; runId?: string; status: string; text?: string; durationMs?: number; error?: { code: string; message: string }; cursor?: string }
  | { type: "heartbeat"; cursor?: string }
  | { type: "error"; code: string; message: string; cursor?: string }
  | { type: "done"; cursor?: string };

/** A coarse state a UI can switch on, from a run status. */
export const stateOfStatus = (status: string): string => {
  switch (status) {
    case "CREATING":
      return "starting";
    case "RUNNING":
      return "running";
    case "WAITING_FOR_BACKGROUND_WORK":
      return "waiting";
    case "FINISHED":
      return "finished";
    case "ERROR":
      return "error";
    case "CANCELLED":
      return "cancelled";
    case "EXPIRED":
      return "expired";
    default:
      return "unknown";
  }
};

/** One SSE frame → Zeron's frame; `undefined` for frames Zeron has no use for. */
export const normalizeStreamFrame = (frame: SseFrame): CursorStreamFrame | undefined => {
  let data: unknown = {};
  if (frame.data !== "") {
    try {
      data = JSON.parse(frame.data);
    } catch {
      return undefined;
    }
  }
  const d = isObject(data) ? data : {};
  const cursor = frame.id ? { cursor: frame.id } : {};
  switch (frame.event) {
    case "status": {
      const status = str(d.status) ?? "RUNNING";
      return { type: "status", ...(str(d.agentId) ? { agentId: d.agentId as string } : {}), ...(str(d.runId) ? { runId: d.runId as string } : {}), status, state: stateOfStatus(status), ...cursor };
    }
    case "assistant":
      return typeof d.text === "string" ? { type: "assistant", text: d.text, ...cursor } : undefined;
    case "thinking":
      return typeof d.text === "string" ? { type: "thinking", text: d.text, ...cursor } : undefined;
    case "tool_call": {
      const callId = str(d.callId);
      const name = str(d.name);
      if (!callId || !name) return undefined;
      return {
        type: "tool",
        callId,
        name,
        status: d.status === "completed" ? "completed" : "running",
        ...(str(d.targetAgentId) ? { targetAgentId: d.targetAgentId as string } : {}),
        ...(d.args === undefined ? {} : { args: d.args }),
        ...(d.result === undefined ? {} : { result: d.result }),
        ...(isObject(d.truncated) ? { truncated: d.truncated as { args?: boolean; result?: boolean } } : {}),
        ...cursor
      };
    }
    case "interaction_update":
      return { type: "interaction", update: data, ...cursor };
    case "result": {
      const status = str(d.status) ?? "FINISHED";
      const error = isObject(d.error) && str(d.error.message) ? { code: str(d.error.code) ?? "error", message: d.error.message as string } : undefined;
      return {
        type: "result",
        ...(str(d.runId) ? { runId: d.runId as string } : {}),
        status,
        ...(str(d.text) ? { text: d.text as string } : {}),
        ...(num(d.durationMs) === undefined ? {} : { durationMs: num(d.durationMs) }),
        ...(error ? { error } : {}),
        ...cursor
      };
    }
    case "heartbeat":
      return { type: "heartbeat", ...cursor };
    case "error":
      return { type: "error", code: str(d.code) ?? "error", message: str(d.message) ?? "The stream failed.", ...cursor };
    case "done":
      return { type: "done", ...cursor };
    default:
      return undefined;
  }
};

/** A Zeron stream frame as an SSE chunk for the client: id = the resume cursor. */
export const encodeStreamFrame = (frame: CursorStreamFrame): string =>
  `${frame.cursor ? `id: ${frame.cursor.replace(/[\r\n]/g, "")}\n` : ""}event: ${frame.type}\ndata: ${JSON.stringify(frame)}\n\n`;

// ── /v0/grokbot ─────────────────────────────────────────────────────────────

export interface CursorBotSession {
  id: string;
  name?: string;
  createdAt?: number;
  /** Where the entries cursor stands (decimal string: sequence numbers exceed 2^53). */
  latestUpdatedSeq?: string;
}

export const normalizeBotSession = (raw: unknown): CursorBotSession | undefined => {
  if (!isObject(raw)) return undefined;
  const id = typeof raw.id === "number" || typeof raw.id === "string" ? String(raw.id) : "";
  if (!/^\d{1,19}$/.test(id)) return undefined;
  const seq = typeof raw.latestUpdatedSeq === "string" || typeof raw.latestUpdatedSeq === "number" ? String(raw.latestUpdatedSeq) : undefined;
  return {
    id,
    ...(str(raw.name) ? { name: raw.name as string } : {}),
    ...(num(raw.createdAtMs) === undefined ? {} : { createdAt: num(raw.createdAtMs) }),
    ...(seq ? { latestUpdatedSeq: seq } : {})
  };
};

export interface CursorBotEntry {
  seq: string;
  updatedSeq: string;
  kind: string;
  role?: string;
  text?: string;
  createdAt?: number;
}

export interface CursorBotTurn {
  idle: boolean;
  inFlight: boolean;
  queued: number;
  /** `running` while a turn is in flight, `queued` with messages waiting, else `idle`. */
  state: "idle" | "running" | "queued";
}

export interface CursorBotEntries {
  entries: CursorBotEntry[];
  /** Pass back as `afterUpdatedSeq` to read what follows. */
  cursor: string;
  turn: CursorBotTurn;
}

const seqString = (value: unknown): string | undefined =>
  typeof value === "string" && /^-?\d{1,19}$/.test(value) ? value : typeof value === "number" && Number.isSafeInteger(value) ? String(value) : undefined;

export const normalizeBotTurn = (raw: unknown): CursorBotTurn => {
  const t = isObject(raw) ? raw : {};
  const inFlight = t.inFlight === true;
  const queued = num(t.queued) ?? 0;
  // Unknown status reads as in flight upstream (keep polling): so do we.
  const idle = typeof t.idle === "boolean" ? t.idle : !inFlight && queued === 0;
  return { idle, inFlight, queued, state: inFlight ? "running" : queued > 0 ? "queued" : "idle" };
};

export const normalizeBotEntries = (raw: unknown, after?: string): CursorBotEntries => {
  const r = isObject(raw) ? raw : {};
  const entries = (Array.isArray(r.entries) ? r.entries : []).flatMap((e): CursorBotEntry[] => {
    if (!isObject(e)) return [];
    const seq = seqString(e.seq);
    const updatedSeq = seqString(e.updatedSeq);
    if (seq === undefined || updatedSeq === undefined) return [];
    return [
      {
        seq,
        updatedSeq,
        kind: str(e.kind) ?? "unknown",
        ...(str(e.role) ? { role: e.role as string } : {}),
        ...(typeof e.text === "string" ? { text: e.text } : {}),
        ...(num(e.createdAtMs) === undefined ? {} : { createdAt: num(e.createdAtMs) })
      }
    ];
  });
  return { entries, cursor: seqString(r.latestUpdatedSeq) ?? after ?? "-1", turn: normalizeBotTurn(r.turn) };
};
