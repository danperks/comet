import { spawn } from "node:child_process";
import { readFileSync, unlinkSync } from "node:fs";
import { createInterface } from "node:readline";

const CONFIG_FILE = null;
const DEFER_TOOLS = true;

const ALLOWED_ENV_EXACT = new Set([
  "PATH",
  "HOME",
  "USER",
  "LOGNAME",
  "SHELL",
  "TERM",
  "COLORTERM",
  "LANG",
  "TZ",
  "TMPDIR",
  "TEMP",
  "TMP",
  "SSL_CERT_FILE",
  "SSL_CERT_DIR",
  "NODE_EXTRA_CA_CERTS",
  "HTTP_PROXY",
  "HTTPS_PROXY",
  "NO_PROXY",
  "ALL_PROXY",
  "SYSTEMROOT",
  "SYSTEMDRIVE",
  "COMSPEC",
  "PATHEXT",
  "WINDIR",
  "USERPROFILE",
  "HOMEDRIVE",
  "HOMEPATH",
  "APPDATA",
  "LOCALAPPDATA",
  "PROGRAMDATA",
  "PROGRAMFILES",
  "PROGRAMFILES(X86)",
  "COMMONPROGRAMFILES",
  "OS",
  "NUMBER_OF_PROCESSORS",
  "PROCESSOR_ARCHITECTURE",
]);

const ALLOWED_ENV_PREFIXES = ["LC_", "XDG_"];

export function buildChildEnv(configEnv, sourceEnv = process.env, platform = process.platform) {
  const env = {};
  for (const [key, value] of Object.entries(sourceEnv || {})) {
    if (value === undefined) continue;
    const upper = key.toUpperCase();
    if (
      ALLOWED_ENV_EXACT.has(upper) ||
      ALLOWED_ENV_PREFIXES.some(prefix => upper.startsWith(prefix))
    ) {
      env[key] = value;
    }
  }
  const caseInsensitive = platform === "win32";
  for (const [key, value] of Object.entries(configEnv || {})) {
    if (value === undefined) continue;
    if (caseInsensitive) {
      const upper = key.toUpperCase();
      for (const existing of Object.keys(env)) {
        if (existing !== key && existing.toUpperCase() === upper) {
          delete env[existing];
        }
      }
    }
    env[key] = String(value);
  }
  return env;
}

export function loadPrivateConfig(configPath, unlinkFn = unlinkSync) {
  if (!configPath) {
    throw new Error("Zeron MCP bridge has no private configuration file");
  }
  let raw;
  let readErr = null;
  try {
    raw = readFileSync(configPath, "utf8");
  } catch (err) {
    readErr = err;
  }
  let unlinkErr = null;
  try {
    unlinkFn(configPath);
  } catch (err) {
    if (!err || err.code !== "ENOENT") {
      unlinkErr = err;
    }
  }
  if (readErr) {
    throw readErr;
  }
  if (unlinkErr) {
    throw new Error(
      `Zeron MCP bridge failed to unlink private configuration file: ${unlinkErr.message || unlinkErr}`
    );
  }
  return JSON.parse(raw);
}

const privateConfig = CONFIG_FILE ? loadPrivateConfig(CONFIG_FILE) : null;

function canUseToolSearch(pi) {
  if (
    typeof pi.getAllTools !== "function" ||
    typeof pi.getActiveTools !== "function" ||
    typeof pi.setActiveTools !== "function"
  ) {
    return false;
  }
  const allTools = pi.getAllTools();
  if (!Array.isArray(allTools)) return false;
  return allTools.some(
    tool =>
      tool?.name === "tool_search" &&
      (tool.reachesTools === undefined ||
        typeof tool.reachesTools === "function" ||
        tool.reachesTools === true)
  );
}

export function createExtension(config, options = {}) {
  const deferRequested = options.deferTools ?? DEFER_TOOLS;
  return function (pi) {
    if (!config) {
      throw new Error("Zeron MCP bridge has no configuration");
    }
    const section = `zeron_mcp_${config.name.replace(/[^A-Za-z0-9_]/g, "_")}`;
    let child, lines, nextId = 0, deferredHint = "";
  const pending = new Map();
  function fail(error) {
    for (const request of [...pending.values()]) request.reject(error);
  }
  function close() {
    deferredHint = "";
    fail(new Error("Zeron MCP connection closed"));
    lines?.close();
    child?.kill();
    child = undefined;
  }
  function rpc(method, params, signal) {
    if (!child?.stdin.writable) {
      return Promise.reject(
        new Error(
          "Zeron MCP is not connected — use the `zeron` CLI in your shell instead (`zeron tool list`, `zeron tool call <name> --stdin`, `zeron mcp call <server> <tool> --stdin`)."
        )
      );
    }
    if (signal?.aborted) return Promise.reject(new Error("Zeron MCP request cancelled"));
    return new Promise((resolve, reject) => {
      const id = ++nextId;
      const cleanup = () => {
        clearTimeout(timer);
        signal?.removeEventListener("abort", abort);
        pending.delete(id);
      };
      const abort = () => {
        child?.stdin.write(JSON.stringify({jsonrpc: "2.0", method: "notifications/cancelled", params: {requestId: id}}) + "\n");
        cleanup();
        reject(new Error("Zeron MCP request cancelled"));
      };
      const timer = setTimeout(() => {
        cleanup();
        reject(new Error(`Zeron MCP ${method} timed out`));
      }, method === "tools/call" ? 660_000 : 30_000);
      pending.set(id, {
        resolve: value => { cleanup(); resolve(value); },
        reject: error => { cleanup(); reject(error); },
      });
      signal?.addEventListener("abort", abort, {once: true});
      child.stdin.write(JSON.stringify({jsonrpc: "2.0", id, method, params}) + "\n", error => {
        if (error) pending.get(id)?.reject(error);
      });
    });
  }
  const registeredTools = new Set();
  const registeredDefinitions = new Map();
  const activeCatalog = new Map();
  const retiredTools = new Set();
  let syncInFlight = null;
  let syncPending = false;
  let syncRevision = 0;

  async function fetchToolsList() {
    const tools = [];
    const seenCursors = new Set();
    let cursor;
    for (let page = 0; page < 50; page++) {
      const result = await rpc("tools/list", cursor ? {cursor} : {});
      if (Array.isArray(result?.tools)) tools.push(...result.tools);
      const next = typeof result?.nextCursor === "string" && result.nextCursor ? result.nextCursor : undefined;
      if (!next) {
        cursor = undefined;
        break;
      }
      if (seenCursors.has(next)) {
        throw new Error("Zeron MCP tools/list returned a repeated pagination cursor");
      }
      seenCursors.add(next);
      cursor = next;
    }
    if (cursor) {
      throw new Error("Zeron MCP tools/list exceeded 50 pagination pages");
    }
    return tools;
  }

  function applyTools(tools) {
    const deferEnabled = deferRequested && canUseToolSearch(pi);
    const serverLabel = config.name === "zeron" ? "Zeron" : config.name;
    const namespace = {
      name: config.name,
      description: `${serverLabel} MCP tools`,
    };
    const nextNames = new Set();
    const nextCatalog = new Map();
    const nextDirectNames = new Set();
    let deferredCount = 0;
    for (const tool of tools) {
      if (!tool || typeof tool.name !== "string" || !tool.name) continue;
      const fullName = `${config.name}_${tool.name}`;
      const isDirect = config.name === "zeron" && tool.name === "wait_on_background";
      const deferTool = deferEnabled && !isDirect;
      if (isDirect) nextDirectNames.add(fullName);
      if (deferTool) deferredCount++;
      nextNames.add(fullName);
      nextCatalog.set(fullName, tool.name);
      const definition = {
        name: fullName, label: `${serverLabel}: ${tool.name}`,
        description: tool.description, parameters: tool.inputSchema,
        ...(deferEnabled
          ? isDirect
            ? {exposure: "direct"}
            : {exposure: "deferred", namespace}
          : {loadMode: "essential"}),
        async execute(_id, args, signal) {
          if (!activeCatalog.has(fullName)) {
            throw new Error(`Zeron tool "${tool.name}" is no longer available`);
          }
          const result = await rpc("tools/call", {name: tool.name, arguments: args}, signal);
          if (result.isError) throw new Error(result.content?.filter(c => c.type === "text").map(c => c.text).join("\n") || "Zeron tool failed");
          return {content: result.content, details: result.structuredContent ?? {}};
        },
      };
      pi.registerTool(definition);
      registeredDefinitions.set(fullName, definition);
    }
    activeCatalog.clear();
    for (const [k, v] of nextCatalog) activeCatalog.set(k, v);
    deferredHint =
      deferEnabled && deferredCount > 0
        ? `${config.name}_* MCP tools (${deferredCount}) are deferred; use \`tool_search\` to discover and load them.`
        : "";

    const toDeactivate = new Set();
    const toReactivate = new Set();
    for (const name of nextNames) {
      if (retiredTools.has(name)) {
        if (!deferEnabled || nextDirectNames.has(name)) {
          toReactivate.add(name);
        } else {
          retiredTools.delete(name);
        }
      }
    }
    for (const prev of [...registeredTools]) {
      if (!nextNames.has(prev)) {
        if (typeof pi.unregisterTool === "function") {
          pi.unregisterTool(prev);
          registeredTools.delete(prev);
          registeredDefinitions.delete(prev);
          retiredTools.delete(prev);
        } else {
          const prevDef = registeredDefinitions.get(prev);
          if (prevDef && prevDef.exposure === "deferred") {
            const hidden = {...prevDef, exposure: "hidden"};
            pi.registerTool(hidden);
            registeredDefinitions.set(prev, hidden);
          }
          toDeactivate.add(prev);
          retiredTools.add(prev);
        }
      }
    }
    const activateToolSearch = deferEnabled && deferredCount > 0;
    if (
      (toDeactivate.size > 0 || toReactivate.size > 0 || activateToolSearch) &&
      typeof pi.getActiveTools === "function" &&
      typeof pi.setActiveTools === "function"
    ) {
      const current = pi.getActiveTools();
      if (Array.isArray(current)) {
        const nextActive = current.filter(name => !toDeactivate.has(name));
        for (const name of toReactivate) {
          if (!nextActive.includes(name)) nextActive.push(name);
        }
        if (activateToolSearch && !nextActive.includes("tool_search")) {
          nextActive.push("tool_search");
        }
        const changed =
          nextActive.length !== current.length ||
          nextActive.some((name, index) => name !== current[index]);
        if (changed) {
          pi.setActiveTools(nextActive);
        }
        for (const name of toReactivate) retiredTools.delete(name);
      }
    }
    for (const name of nextNames) registeredTools.add(name);
  }

  function syncTools() {
    syncPending = true;
    if (syncInFlight) return syncInFlight;
    syncInFlight = (async () => {
      try {
        while (syncPending) {
          syncPending = false;
          const rev = ++syncRevision;
          const tools = await fetchToolsList();
          if (rev === syncRevision && !syncPending) {
            applyTools(tools);
          }
        }
      } finally {
        syncInFlight = null;
      }
    })();
    return syncInFlight;
  }
  pi.on("before_agent_start", event => {
    if (event?.systemPromptOptions) {
      const sections = (event.systemPromptOptions.sections ??= {});
      if (deferredHint) sections[section] = deferredHint;
      else delete sections[section];
    } else if (deferredHint) {
      return {systemPrompt: `${event.systemPrompt}\n\n<${section}>\n${deferredHint}\n</${section}>`};
    }
  });
  pi.on("session_start", async () => {
    close();
    child = spawn(config.command, config.args, {
      env: buildChildEnv(config.env), stdio: ["pipe", "pipe", "inherit"],
    });
    const owned = child;
    const failed = error => { if (child === owned) fail(error); };
    child.on("error", failed);
    child.on("exit", () => failed(new Error("Zeron MCP server exited")));
    child.stdin.on("error", failed);
    lines = createInterface({input: child.stdout});
    lines.on("line", line => {
      let message;
      try { message = JSON.parse(line); } catch { return; }
      if (message.method === "notifications/tools/list_changed" && message.id === undefined) {
        syncRevision++;
        syncTools().catch(err => {
          console.error(`[zeron-pi-mcp] tools refresh failed: ${err?.message || err}`);
        });
        return;
      }
      const request = pending.get(message.id);
      if (!request) return;
      if (message.error) request.reject(new Error(message.error.message));
      else request.resolve(message.result);
    });
    try {
      await rpc("initialize", {protocolVersion: "2024-11-05", capabilities: {}, clientInfo: {name: "zeron-pi", version: "1"}});
      child.stdin.write(JSON.stringify({jsonrpc: "2.0", method: "notifications/initialized"}) + "\n");
      await syncTools();
    } catch (error) {
      close();
      throw error;
    }
  });
    pi.on("session_shutdown", close);
    process.once("exit", close);
  };
}

export default function (pi) {
  return createExtension(privateConfig)(pi);
}
