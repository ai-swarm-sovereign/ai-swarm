export interface DiscoveredGatewayConfig {
  gatewayUrl?: string;
  apiKey?: string;
}

interface NodeProcessLike {
  env?: Record<string, string | undefined>;
  getBuiltinModule?: (id: string) => unknown;
}

interface NodeFsLike {
  readFileSync(path: string, encoding: "utf8"): string;
}

interface NodeOsLike {
  homedir(): string;
}

interface NodePathLike {
  join(...paths: string[]): string;
}

function getNodeProcess(): NodeProcessLike | undefined {
  return (globalThis as { process?: NodeProcessLike }).process;
}

export function getEnvVar(name: string): string | undefined {
  const val = getNodeProcess()?.env?.[name];
  if (typeof val !== "string") {
    return undefined;
  }
  const trimmed = val.trim();
  return trimmed.length > 0 ? trimmed : undefined;
}

export function normalizeGatewayUrl(listenAddr: string): string {
  const trimmed = listenAddr.trim().replace(/\/+$/, "");
  if (!trimmed) {
    return "http://127.0.0.1:8787";
  }
  const withScheme =
    trimmed.startsWith("http://") || trimmed.startsWith("https://")
      ? trimmed
      : `http://${trimmed}`;
  try {
    const parsed = new URL(withScheme);
    if (parsed.hostname === "0.0.0.0" || parsed.hostname === "::" || parsed.hostname === "[::]") {
      parsed.hostname = "127.0.0.1";
    }
    return parsed.origin;
  } catch {
    return withScheme.replace("://0.0.0.0:", "://127.0.0.1:").replace("://[::]:", "://127.0.0.1:");
  }
}

function stripTomlCommentAndQuotes(rawValue: string): string {
  let inDouble = false;
  let inSingle = false;
  let escaped = false;
  let endIdx = rawValue.length;
  for (let i = 0; i < rawValue.length; i += 1) {
    const ch = rawValue[i];
    if (escaped) {
      escaped = false;
      continue;
    }
    if (inDouble && ch === "\\") {
      escaped = true;
      continue;
    }
    if (!inSingle && ch === '"') {
      inDouble = !inDouble;
      continue;
    }
    if (!inDouble && ch === "'") {
      inSingle = !inSingle;
      continue;
    }
    if (!inDouble && !inSingle && ch === "#") {
      endIdx = i;
      break;
    }
  }
  const value = rawValue.slice(0, endIdx).trim();
  if (
    (value.startsWith('"') && value.endsWith('"')) ||
    (value.startsWith("'") && value.endsWith("'"))
  ) {
    return value.slice(1, -1).trim();
  }
  return value;
}

/**
 * Parse root `config.toml` fields (`role`, `http_listen_addr`, optional `api_key`).
 * Secondary/worker-only profiles (`role = "worker_only"`) expose no HTTP gateway.
 */
export function parseSwarmConfigToml(raw: string): DiscoveredGatewayConfig {
  let currentSection = "";
  let role: string | undefined;
  let httpListenAddr: string | undefined;
  let apiKey: string | undefined;

  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("#")) {
      continue;
    }
    if (trimmed.startsWith("[") && trimmed.endsWith("]")) {
      currentSection = trimmed.slice(1, -1).trim();
      continue;
    }
    if (currentSection !== "") {
      continue;
    }
    const eqIdx = trimmed.indexOf("=");
    if (eqIdx === -1) {
      continue;
    }
    const key = trimmed.slice(0, eqIdx).trim();
    const val = stripTomlCommentAndQuotes(trimmed.slice(eqIdx + 1));
    if (key === "role") {
      role = val;
    } else if (key === "http_listen_addr") {
      httpListenAddr = val;
    } else if (key === "api_key" && val.length > 0) {
      apiKey = val;
    }
  }

  if (role === "worker_only") {
    return {};
  }
  if (role !== "gateway_worker" && role !== "gateway_only") {
    return {};
  }
  if (!httpListenAddr) {
    return apiKey ? { apiKey } : {};
  }
  return {
    gatewayUrl: normalizeGatewayUrl(httpListenAddr),
    ...(apiKey ? { apiKey } : {}),
  };
}

/**
 * Discover an active gateway URL and optional API key strictly from the root
 * `<dataDir>/config.toml` (default `~/.harmony/config.toml`), ignoring isolated
 * secondary worker directories under `~/.harmony/nodes/port-*`.
 */
export function discoverGatewayFromConfig(dataDir?: string): DiscoveredGatewayConfig {
  const proc = getNodeProcess();
  if (!proc?.getBuiltinModule) {
    return {};
  }
  try {
    const fs = proc.getBuiltinModule("node:fs") as NodeFsLike | undefined;
    const os = proc.getBuiltinModule("node:os") as NodeOsLike | undefined;
    const path = proc.getBuiltinModule("node:path") as NodePathLike | undefined;
    if (!fs || !os || !path) {
      return {};
    }
    const rootDir =
      dataDir?.trim() ||
      getEnvVar("HARMONY_DATA_DIR") ||
      path.join(os.homedir(), ".harmony");
    const raw = fs.readFileSync(path.join(rootDir, "config.toml"), "utf8");
    return parseSwarmConfigToml(raw);
  } catch {
    return {};
  }
}
