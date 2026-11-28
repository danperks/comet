/**
 * The self-host image isn't built from a checkout. scripts/selfhost-deploy.sh
 * copies part of one to /opt/NAME on the host, and edge/Dockerfile copies
 * part of that into the image. The Worker imports files from outside edge/
 * (apps/card-web), so both must carry them, at the paths the imports name:
 * one that is missing is a container that never gets healthy. Stages the
 * deployment directory (`--stage`) and checks it against the imports.
 */
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, posix, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

const repo = fileURLToPath(new URL("../../../", import.meta.url));
const edge = join(repo, "edge");

/** The Worker's own source files under `dir` (tests aren't bundled). */
const sources = (dir: string): string[] =>
  readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return sources(path);
    return /\.(ts|mts|js|mjs)$/.test(entry.name) && !/\.test\.ts$/.test(entry.name) ? [path] : [];
  });

/** A relative import that leaves edge/: who imports it, as written, and the file's path in the repository. */
type Outside = { from: string; spec: string; path: string };

const outside: Outside[] = sources(join(edge, "src")).flatMap((from) =>
  [...readFileSync(from, "utf8").matchAll(/\b(?:from|import)\s*\(?\s*["'](\.\.?\/[^"']+)["']/g)]
    .map((match) => ({ from, spec: match[1], path: relative(repo, resolve(dirname(from), match[1])) }))
    .filter(({ path }) => !path.startsWith("edge/"))
);

let stage: string;

beforeAll(() => {
  stage = mkdtempSync(join(tmpdir(), "zeron-selfhost-stage-"));
  execFileSync("bash", [join(repo, "scripts/selfhost-deploy.sh"), "--stage", stage], { stdio: "pipe" });
}, 60_000);

afterAll(() => rmSync(stage, { recursive: true, force: true }));

describe("self-host deploy", () => {
  it("finds the Worker's imports from outside edge/", () => {
    expect(outside.map(({ path }) => path)).toContain("apps/card-web/site/pages.mjs");
  });

  it("copies the Worker and everything it imports from outside edge/ to the host", () => {
    expect(existsSync(join(stage, "edge/src/index.ts"))).toBe(true);
    const missing = outside.filter(({ path }) => !existsSync(join(stage, path))).map(({ path }) => path);
    expect(missing).toEqual([]);
  });

  it("builds the image from the deployment directory, with its .dockerignore", () => {
    const compose = readFileSync(join(stage, "docker-compose.selfhost.yml"), "utf8");
    expect(compose).toMatch(/^\s*context: \.$/m);
    expect(compose).toMatch(/^\s*dockerfile: edge\/Dockerfile$/m);
    expect(existsSync(join(stage, ".dockerignore"))).toBe(true);
  });

  it("puts each of those files in the image where the import points", () => {
    const dockerfile = readFileSync(join(stage, "edge/Dockerfile"), "utf8");
    const workdir = dockerfile.match(/^WORKDIR (\S+)$/m)![1];
    // [path in the build context, path in the image] of every COPY.
    const copies = [...dockerfile.matchAll(/^COPY (.+)$/gm)].flatMap((match) => {
      const args = match[1].trim().split(/\s+/);
      const dest = posix.resolve(workdir, args.pop()!);
      return args.map((src) => [src, args.length > 1 ? posix.join(dest, basename(src)) : dest] as const);
    });
    for (const { from, spec, path } of outside) {
      const importer = posix.join(workdir, relative(edge, from));
      const copy = copies.find(([src]) => path === src || path.startsWith(`${src}/`));
      expect(copy, `edge/Dockerfile copies ${path}`).toBeDefined();
      expect(copy![1] + path.slice(copy![0].length)).toBe(posix.resolve(posix.dirname(importer), spec));
    }
  });

  it("runs the Worker with production's compatibility settings", () => {
    const settings = (config: string) => {
      const text = readFileSync(join(edge, config), "utf8");
      return [text.match(/"compatibility_date":\s*"([^"]+)"/)?.[1], text.match(/"compatibility_flags":\s*(\[[^\]]*\])/)?.[1]];
    };
    expect(settings("wrangler.selfhost.jsonc")).toEqual(settings("wrangler.jsonc"));
  });
});
