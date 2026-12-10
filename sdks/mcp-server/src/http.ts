import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { Readable } from "node:stream";
import { createMcpHandler } from "@modelcontextprotocol/server";
import { createSwarmMcpServer, type SwarmMcpServerOptions } from "./server.js";

export interface StreamableHttpMcpOptions extends SwarmMcpServerOptions {
  host?: string;
  port?: number;
  path?: string;
}

export interface RunningStreamableHttpMcpServer {
  host: string;
  port: number;
  mcpUrl: string;
  close: () => Promise<void>;
}

async function readNodeRequestBody(req: IncomingMessage): Promise<Uint8Array | undefined> {
  if (req.method === "GET" || req.method === "HEAD") {
    return undefined;
  }
  const chunks: Buffer[] = [];
  for await (const chunk of req) {
    chunks.push(typeof chunk === "string" ? Buffer.from(chunk) : (chunk as Buffer));
  }
  if (chunks.length === 0) {
    return undefined;
  }
  return new Uint8Array(Buffer.concat(chunks));
}

async function toWebRequest(req: IncomingMessage, defaultHost: string): Promise<Request> {
  const hostHeader = req.headers.host ?? defaultHost;
  const url = new URL(req.url ?? "/mcp", `http://${hostHeader}`);
  const headers = new Headers();
  for (const [key, value] of Object.entries(req.headers)) {
    if (Array.isArray(value)) {
      for (const item of value) {
        headers.append(key, item);
      }
    } else if (typeof value === "string") {
      headers.set(key, value);
    }
  }
  const body = await readNodeRequestBody(req);
  const bodyInit = body
    ? new Uint8Array(body.buffer.slice(body.byteOffset, body.byteOffset + body.byteLength))
    : undefined;
  return new Request(url, {
    method: req.method ?? "GET",
    headers,
    body: bodyInit as BodyInit | undefined,
  });
}

async function writeWebResponse(webRes: Response, res: ServerResponse): Promise<void> {
  const headersObj: Record<string, string> = {};
  webRes.headers.forEach((value, key) => {
    headersObj[key] = value;
  });
  res.writeHead(webRes.status, headersObj);

  if (!webRes.body) {
    res.end();
    return;
  }

  const nodeStream = Readable.fromWeb(
    webRes.body as unknown as import("node:stream/web").ReadableStream,
  );
  await new Promise<void>((resolve, reject) => {
    nodeStream.on("error", reject);
    res.on("error", reject);
    res.on("close", () => resolve());
    res.on("finish", () => resolve());
    nodeStream.pipe(res);
  });
}

/**
 * Create a Web-standard `{ fetch, close }` Streamable HTTP handler for `/mcp`.
 */
export function createSwarmMcpHttpHandler(options: SwarmMcpServerOptions = {}) {
  return createMcpHandler(() => createSwarmMcpServer(options));
}

/**
 * Start a standalone Node.js Streamable HTTP server serving MCP at `/mcp` (and `/healthz`).
 */
export async function startStreamableHttpMcpServer(
  options: StreamableHttpMcpOptions = {},
): Promise<RunningStreamableHttpMcpServer> {
  const host = options.host ?? "127.0.0.1";
  const requestedPort = options.port ?? Number(process.env["MCP_HTTP_PORT"] ?? "3333");
  const mcpPath = options.path ?? "/mcp";
  const mcpHandler = createSwarmMcpHttpHandler(options);

  const server = createServer(async (req, res) => {
    try {
      const pathname = new URL(req.url ?? "/", `http://${req.headers.host ?? host}`).pathname;
      if (pathname === "/healthz" && req.method === "GET") {
        res.writeHead(200, { "content-type": "application/json" });
        res.end(JSON.stringify({ status: "ok" }));
        return;
      }
      if (pathname !== mcpPath) {
        res.writeHead(404, { "content-type": "application/json" });
        res.end(JSON.stringify({ error: "Not Found" }));
        return;
      }

      const webReq = await toWebRequest(req, `${host}:${requestedPort}`);
      const webRes = await mcpHandler.fetch(webReq);
      await writeWebResponse(webRes, res);
    } catch (err) {
      if (!res.headersSent) {
        res.writeHead(500, { "content-type": "application/json" });
      }
      res.end(
        JSON.stringify({
          error: err instanceof Error ? err.message : String(err),
        }),
      );
    }
  });

  await new Promise<void>((resolve) => {
    server.listen(requestedPort, host, () => resolve());
  });

  const addr = server.address();
  if (!addr || typeof addr === "string") {
    throw new Error("Failed to resolve bound TCP address for MCP HTTP server");
  }

  return {
    host,
    port: addr.port,
    mcpUrl: `http://${host}:${addr.port}${mcpPath}`,
    close: async () => {
      await mcpHandler.close();
      await new Promise<void>((resolve) => {
        server.close(() => resolve());
      });
    },
  };
}
