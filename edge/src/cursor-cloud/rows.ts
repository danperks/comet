/**
 * Cursor Cloud objects as RegistryRoom rows (pure; account-do.ts pushes them).
 *
 *   project          → `spaces`  `cursor-proj:<slot>:<projectId>`
 *   project's agents → `chats`   `cursor-agent:<slot>:<agentId>` (coordinator | worker)
 *   standalone agent → `chats`   in the account's `cursor-inbox:<slot>` space
 *   bot              → `bots`    `cursor-bot:<slot>:<sessionId>`
 *
 * Every row names its host as the virtual device `cursor-cloud:<slot>`; no
 * engine hosts it, the edge owns it. Field values are never `undefined`
 * (absent = `null`, a clocked clear) so a row's JSON is stable and a re-sync
 * of unchanged data pushes nothing.
 */
import type { FieldValue } from "../registry-core";
import type { CursorAgent, CursorProject } from "./normalize";

export const PROVIDER = "cursor-cloud";
export const BOT_PROVIDER = "cursor-grokbot";

export type RowKind = "spaces" | "chats" | "bots";
export type Fields = Record<string, FieldValue>;

export interface DesiredRow {
  kind: RowKind;
  id: string;
  fields: Fields;
}

/** What a row needs to know about the account it belongs to. */
export interface SlotInfo {
  slotId: string;
  email?: string;
  label?: string;
  createdAt: number;
}

export interface BotInfo {
  sessionId: string;
  name: string;
  description?: string;
  status: string;
  createdAt: number;
  updatedAt: number;
}

export const deviceIdOf = (slotId: string): string => `cursor-cloud:${slotId}`;
export const projectSpaceId = (slotId: string, projectId: string): string => `cursor-proj:${slotId}:${projectId}`;
export const inboxSpaceId = (slotId: string): string => `cursor-inbox:${slotId}`;
export const agentChatId = (slotId: string, agentId: string): string => `cursor-agent:${slotId}:${agentId}`;
export const botRowId = (slotId: string, sessionId: string): string => `cursor-bot:${slotId}:${sessionId}`;

const MAX_TITLE = 200;
const clip = (text: string): string => (text.length > MAX_TITLE ? `${text.slice(0, MAX_TITLE - 1)}…` : text);

export const accountName = (slot: SlotInfo): string => slot.label || slot.email || slot.slotId;

export const projectSpaceRow = (slot: SlotInfo, project: CursorProject): DesiredRow => ({
  kind: "spaces",
  id: projectSpaceId(slot.slotId, project.id),
  fields: {
    id: projectSpaceId(slot.slotId, project.id),
    deviceId: deviceIdOf(slot.slotId),
    path: `cursor-cloud://project/${project.id}`,
    name: clip(project.name ?? `Project ${project.id.slice(-6)}`),
    gitDetected: false,
    createdAt: project.createdAt,
    provider: PROVIDER,
    cursorAccountSlot: slot.slotId,
    cursorAccountEmail: slot.email ?? null,
    cursorProjectId: project.id,
    cursorCoordinatorAgentId: project.coordinatorAgentId ?? null,
    cursorUrl: project.url ?? null,
    cursorStatus: project.status
  }
});

export const inboxSpaceRow = (slot: SlotInfo): DesiredRow => ({
  kind: "spaces",
  id: inboxSpaceId(slot.slotId),
  fields: {
    id: inboxSpaceId(slot.slotId),
    deviceId: deviceIdOf(slot.slotId),
    path: `cursor-cloud://inbox/${slot.slotId}`,
    name: clip(`Cursor Cloud (${accountName(slot)})`),
    gitDetected: false,
    createdAt: slot.createdAt,
    provider: PROVIDER,
    cursorAccountSlot: slot.slotId,
    cursorAccountEmail: slot.email ?? null
  }
});

export interface ChatRowOptions {
  spaceId: string;
  /** Set for a project's agents; standalone agents have none. */
  role?: "coordinator" | "worker";
  projectId?: string;
  /** Used when the agent itself has no name. */
  fallbackTitle?: string;
}

export const agentChatRow = (slot: SlotInfo, agent: CursorAgent, options: ChatRowOptions): DesiredRow => ({
  kind: "chats",
  id: agentChatId(slot.slotId, agent.id),
  fields: {
    id: agentChatId(slot.slotId, agent.id),
    deviceId: deviceIdOf(slot.slotId),
    spaceId: options.spaceId,
    title: clip(agent.name ?? options.fallbackTitle ?? `Agent ${agent.id.slice(-6)}`),
    archived: agent.status === "ARCHIVED",
    createdAt: agent.createdAt,
    roomGen: 2,
    provider: PROVIDER,
    cursorAccountSlot: slot.slotId,
    cursorAgentId: agent.id,
    cursorProjectId: options.projectId ?? null,
    cursorRole: options.role ?? null,
    cursorStatus: agent.status,
    cursorUrl: agent.url ?? null
  }
});

export const botRow = (slot: SlotInfo, bot: BotInfo): DesiredRow => ({
  kind: "bots",
  id: botRowId(slot.slotId, bot.sessionId),
  fields: {
    id: botRowId(slot.slotId, bot.sessionId),
    kind: "bots",
    name: clip(bot.name),
    description: bot.description ?? null,
    provider: BOT_PROVIDER,
    deviceId: deviceIdOf(slot.slotId),
    accountSlot: slot.slotId,
    accountEmail: slot.email ?? null,
    botSessionId: bot.sessionId,
    status: bot.status,
    createdAt: bot.createdAt,
    updatedAt: bot.updatedAt
  }
});

/** Canonical JSON (sorted keys): the comparison key for "did this row change". */
export const stableJson = (fields: Fields): string =>
  JSON.stringify(Object.fromEntries(Object.entries(fields).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))));
