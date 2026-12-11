import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { parseSwarmConfigToml, type DiscoveredGatewayConfig } from "@harmony-sovereign/sdk";

/**
 * Resolve the root Harmony Sovereign data directory (`dataDir` -> `HARMONY_DATA_DIR` -> `~/.harmony`).
 */
export function resolveRootDataDir(dataDir?: string): string {
  const explicit = dataDir?.trim();
  if (explicit) {
    return explicit;
  }
  const envDir = process.env["HARMONY_DATA_DIR"]?.trim();
  if (envDir) {
    return envDir;
  }
  return join(homedir(), ".harmony");
}

/**
 * Read strictly `<rootDataDir>/config.toml` (ignoring `<rootDataDir>/nodes/port-*`)
 * to resolve the active Gateway HTTP endpoint and optional Bearer token.
 */
export function discoverGatewayFromConfig(dataDir?: string): DiscoveredGatewayConfig {
  try {
    const raw = readFileSync(join(resolveRootDataDir(dataDir), "config.toml"), "utf8");
    return parseSwarmConfigToml(raw);
  } catch {
    return {};
  }
}
