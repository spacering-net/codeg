// A minimal MCP server over stdio (one JSON-RPC message per line), with no
// dependencies. Codeg starts it for agents (`contributes.mcp` in
// codeg-extension.json); `npm run build` bundles it to dist/mcp/server.js.
import { createInterface } from "node:readline"

type Id = string | number | null

/** The params this server reads; anything else is ignored. */
interface Params {
  protocolVersion?: string
  name?: unknown
  arguments?: { name?: unknown }
}

interface Message {
  jsonrpc: "2.0"
  id?: Id
  method?: string
  params?: Params
}

const PROTOCOL_VERSION = "2025-06-18"

const TOOLS = [
  {
    name: "hello",
    description: "Says hello to someone.",
    inputSchema: {
      type: "object",
      properties: {
        name: { type: "string", description: "Who to greet." },
      },
      required: ["name"],
    },
  },
]

function send(message: object): void {
  process.stdout.write(`${JSON.stringify(message)}\n`)
}

function reply(id: Id, result: unknown): void {
  send({ jsonrpc: "2.0", id, result })
}

function fail(id: Id, code: number, message: string): void {
  send({ jsonrpc: "2.0", id, error: { code, message } })
}

function handle(message: Message): void {
  const { id, method, params } = message
  // Notifications (`notifications/initialized`, …) need no answer.
  if (id === undefined) return
  switch (method) {
    case "initialize":
      reply(id, {
        protocolVersion: params?.protocolVersion ?? PROTOCOL_VERSION,
        capabilities: { tools: {} },
        serverInfo: { name: "{{name}}", version: "0.1.0" },
      })
      return
    case "ping":
      reply(id, {})
      return
    case "tools/list":
      reply(id, { tools: TOOLS })
      return
    case "tools/call": {
      if (params?.name !== "hello") {
        fail(id, -32602, `unknown tool: ${String(params?.name)}`)
        return
      }
      const who =
        typeof params.arguments?.name === "string"
          ? params.arguments.name
          : "world"
      reply(id, { content: [{ type: "text", text: `Hello, ${who}!` }] })
      return
    }
    default:
      fail(id, -32601, `method not found: ${String(method)}`)
  }
}

createInterface({ input: process.stdin }).on("line", (line) => {
  if (line.trim() === "") return
  let message: Message
  try {
    message = JSON.parse(line) as Message
  } catch {
    fail(null, -32700, "parse error")
    return
  }
  handle(message)
})
