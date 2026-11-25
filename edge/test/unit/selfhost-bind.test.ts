/**
 * The self-host edge has no login (AUTH_MODE=none), so neither quick start
 * may publish it beyond the machine it runs on. Reaching it from the network
 * is an explicit opt-in (`EDGE_BIND`, docs/SELFHOST.md).
 */
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const read = (path: string) => readFileSync(fileURLToPath(new URL(`../../../${path}`, import.meta.url)), "utf8");

describe("self-host quick start", () => {
  it("compose publishes the edge on loopback unless EDGE_BIND says otherwise", () => {
    const published = [...read("docker-compose.selfhost.yml").matchAll(/^\s*- "(.*):8787"$/gm)].map((m) => m[1]);
    expect(published).toEqual(["${EDGE_BIND:-127.0.0.1:8787}"]);
  });

  it("npm run dev:selfhost listens on loopback", () => {
    const script: string = JSON.parse(read("edge/package.json")).scripts["dev:selfhost"];
    expect(script).toContain("--ip 127.0.0.1");
    expect(script).not.toContain("0.0.0.0");
  });
});
