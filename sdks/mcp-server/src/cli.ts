#!/usr/bin/env node
import { StdioServerTransport } from "@modelcontextprotocol/server/stdio";
import { startStreamableHttpMcpServer } from "./http.js";
import { createSwarmMcpServer } from "./server.js";

function parseFlag(args: string[], flag: string): string | undefined {
  const idx = args.indexOf(flag);
  if (idx !== -1 && idx + 1 < args.length) {
    return args[idx + 1];
  }
  return undefined;
}

async function main(): Promise<void> {
  const args = process.argv.slice(2);
  const transportMode = parseFlag(args, "--transport") ?? process.env["MCP_TRANSPORT"] ?? "stdio";
  const gatewayUrl =
    parseFlag(args, "--gateway-url") ??
    process.env["HARMONY_URL"] ??
    process.env["HARMONY_GATEWAY_URL"];
  const apiKey =
    parseFlag(args, "--api-key") ??
    process.env["HARMONY_API_KEY"];

  if (transportMode === "http") {
    const host = parseFlag(args, "--host") ?? process.env["MCP_HTTP_HOST"] ?? "127.0.0.1";
    const port = Number(parseFlag(args, "--port") ?? process.env["MCP_HTTP_PORT"] ?? "3333");
    const running = await startStreamableHttpMcpServer({
      host,
      port,
      gatewayUrl,
      apiKey,
    });
    process.stderr.write(`[@harmony-sovereign/mcp-server] Streamable HTTP listening at ${running.mcpUrl}\n`);
    const shutdown = async () => {
      await running.close();
      process.exit(0);
    };
    process.once("SIGINT", () => void shutdown());
    process.once("SIGTERM", () => void shutdown());
    return;
  }

  const server = createSwarmMcpServer({ gatewayUrl, apiKey });
  const transport = new StdioServerTransport();
  await server.connect(transport);
}

main().catch((err: unknown) => {
  process.stderr.write(
    `[@harmony-sovereign/mcp-server] Fatal error: ${err instanceof Error ? err.message : String(err)}\n`,
  );
  process.exit(1);
});
