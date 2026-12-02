import { describe, expect, it } from "vitest";
import { validateOp } from "../registry-core";
import { normalizeAgent, normalizeProject } from "./normalize";
import { agentChatRow, botRow, inboxSpaceRow, projectSpaceRow, stableJson, type SlotInfo } from "./rows";

const slot: SlotInfo = { slotId: "kabc1234", email: "me@cursor.test", createdAt: 1000 };
const agent = normalizeAgent({ id: "bc-1", name: "Fix it", status: "ACTIVE", url: "https://c/a", createdAt: "2026-01-01T00:00:00.000Z" })!;
const hlc = "0000000000001-000000-cursor-cloud";
const valid = (row: { kind: string; id: string; fields: Record<string, never> | object }) =>
  validateOp({ kind: row.kind, id: row.id, op: "upsert", set: row.fields as never, hlc });

describe("registry rows", () => {
  it("projects become spaces", () => {
    const project = normalizeProject({ id: "p1", name: "Proj", status: "ACTIVE", coordinatorAgentId: "bc-9", url: "https://c/p1", createdAt: "2026-01-01T00:00:00.000Z" })!;
    const row = projectSpaceRow(slot, project);
    expect(row).toMatchObject({
      kind: "spaces",
      id: "cursor-proj:kabc1234:p1",
      fields: {
        name: "Proj",
        provider: "cursor-cloud",
        cursorAccountSlot: "kabc1234",
        cursorAccountEmail: "me@cursor.test",
        cursorProjectId: "p1",
        cursorCoordinatorAgentId: "bc-9",
        cursorUrl: "https://c/p1",
        cursorStatus: "ACTIVE",
        deviceId: "cursor-cloud:kabc1234"
      }
    });
    expect(valid(row)).toBeNull();
  });

  it("the inbox space is named for the account (label over email)", () => {
    expect(inboxSpaceRow(slot)).toMatchObject({ id: "cursor-inbox:kabc1234", fields: { name: "Cursor Cloud (me@cursor.test)", provider: "cursor-cloud" } });
    expect(inboxSpaceRow({ ...slot, label: "Work" }).fields.name).toBe("Cursor Cloud (Work)");
    expect(valid(inboxSpaceRow(slot))).toBeNull();
  });

  it("agents become chats, with project role or none", () => {
    const coordinator = agentChatRow(slot, agent, { spaceId: "cursor-proj:kabc1234:p1", role: "coordinator", projectId: "p1" });
    expect(coordinator).toMatchObject({
      kind: "chats",
      id: "cursor-agent:kabc1234:bc-1",
      fields: { deviceId: "cursor-cloud:kabc1234", spaceId: "cursor-proj:kabc1234:p1", title: "Fix it", cursorAgentId: "bc-1", cursorRole: "coordinator", cursorStatus: "ACTIVE", cursorUrl: "https://c/a", archived: false, roomGen: 2 }
    });
    expect(valid(coordinator)).toBeNull();
    const plain = agentChatRow(slot, { ...agent, name: undefined, status: "ARCHIVED" }, { spaceId: "cursor-inbox:kabc1234" });
    expect(plain.fields).toMatchObject({ archived: true, cursorRole: null, title: "Agent bc-1" });
    expect(agentChatRow(slot, { ...agent, name: undefined }, { spaceId: "s", fallbackTitle: "Proj" }).fields.title).toBe("Proj");
  });

  it("bots become first-class bots rows", () => {
    const row = botRow(slot, { sessionId: "77", name: "Helper", description: "does things", status: "idle", createdAt: 5, updatedAt: 6 });
    expect(row).toEqual({
      kind: "bots",
      id: "cursor-bot:kabc1234:77",
      fields: {
        id: "cursor-bot:kabc1234:77",
        kind: "bots",
        name: "Helper",
        description: "does things",
        provider: "cursor-grokbot",
        deviceId: "cursor-cloud:kabc1234",
        accountSlot: "kabc1234",
        accountEmail: "me@cursor.test",
        botSessionId: "77",
        status: "idle",
        createdAt: 5,
        updatedAt: 6
      }
    });
    expect(valid(row)).toBeNull();
    expect(botRow(slot, { sessionId: "1", name: "n", status: "idle", createdAt: 1, updatedAt: 1 }).fields.description).toBeNull();
  });

  it("long names are clipped to a row-sized title, and the JSON is key-order independent", () => {
    expect(String(agentChatRow(slot, { ...agent, name: "x".repeat(500) }, { spaceId: "s" }).fields.title).length).toBe(200);
    expect(stableJson({ b: 1, a: 2 })).toBe(stableJson({ a: 2, b: 1 }));
  });
});
