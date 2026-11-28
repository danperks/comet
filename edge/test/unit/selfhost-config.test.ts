/**
 * The self-host edge keeps its data on one disk and is upgraded by rebuilding
 * an image over it, so `wrangler.selfhost.jsonc` has to leave that data
 * readable by the image it replaces (docs/SELFHOST.md, "Upgrading").
 */
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const config = (name: string) => {
  const text = readFileSync(fileURLToPath(new URL(`../../${name}`, import.meta.url)), "utf8");
  // JSONC: drop `//` comments, keeping any `//` inside a string.
  return JSON.parse(text.replace(/("(?:[^"\\]|\\.)*")|\/\/.*$/gm, (_, quoted) => quoted ?? ""));
};

describe("wrangler.selfhost.jsonc", () => {
  const selfhost = config("wrangler.selfhost.jsonc");
  const hosted = config("wrangler.jsonc");

  it("stores each room's head on every push, so the previous image can be put back", () => {
    expect(selfhost.vars.CHAT_ROOM_WRITE_THROUGH).toBe("1");
    expect(selfhost.vars.REGISTRY_ROOM_WRITE_THROUGH).toBe("1");
  });

  it("leaves the relay layer off: an older edge cannot serve a room holding a relay queue", () => {
    expect(selfhost.vars.CHAT_RELAY_LAYER ?? "").toBe("");
  });

  it("has no login", () => {
    expect(selfhost.vars.AUTH_MODE).toBe("none");
    expect(selfhost.vars.WORKOS_CLIENT_ID).toBe("");
  });

  it("declares its room classes and their migrations as the hosted edge does", () => {
    type Binding = { name: string; class_name: string };
    const classes = selfhost.durable_objects.bindings.map((b: Binding) => b.class_name);
    const hostedBindings = hosted.durable_objects.bindings.map((b: Binding) => `${b.name}:${b.class_name}`);
    for (const b of selfhost.durable_objects.bindings as Binding[]) {
      expect(hostedBindings).toContain(`${b.name}:${b.class_name}`);
    }
    const migrated = (c: typeof hosted) =>
      c.migrations.flatMap((m: { new_sqlite_classes?: string[] }) => m.new_sqlite_classes ?? []);
    expect(migrated(selfhost).sort()).toEqual([...classes].sort());
    for (const name of classes) expect(migrated(hosted)).toContain(name);
  });
});
