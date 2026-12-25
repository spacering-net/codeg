// Codeg's extension for Pi, loaded with `-e` by Codeg's Pi driver
// (`drivers::pi::extension`). It registers the MCP servers Codeg hands the
// session, Codeg's own under the name "codeg", so their tools are declared to
// the model like any other tool (`mcp__codeg__*`).
//
// The servers come from the CODEG_PI_MCP variable: a JSON object of
// `mcpServers` entries by name (`{ command, args, env }` or `{ url, headers }`).
// Without it the extension registers nothing. The variable carries a session
// token: it is never printed, and it is removed from the environment once
// read, so the commands the agent runs don't inherit it.
//
// Codeg writes this file; changes to it are overwritten.

import type {
  ExtensionAPI,
  McpServerConfig,
} from "@earendil-works/pi-coding-agent"

const CONFIG_VAR = "CODEG_PI_MCP"

/** Where the servers stay once read, for a reload of the extension. */
const STASH_KEY = "__codegPiMcpServers"

type Servers = Record<string, unknown>

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

/** The servers to register: read from the variable once per process. */
function readServers(problems: string[]): Servers {
  const shared = globalThis as Record<string, unknown>
  const stashed = shared[STASH_KEY]
  if (isRecord(stashed)) {
    return stashed
  }
  const raw = process.env[CONFIG_VAR]
  delete process.env[CONFIG_VAR]
  let servers: Servers = {}
  if (raw) {
    try {
      const parsed: unknown = JSON.parse(raw)
      if (isRecord(parsed)) {
        servers = parsed
      } else {
        problems.push("the MCP server list is not a JSON object")
      }
    } catch {
      // Not the parser's message: it may quote the token.
      problems.push("the MCP server list is not valid JSON")
    }
  }
  shared[STASH_KEY] = servers
  return servers
}

export default function codeg(pi: ExtensionAPI) {
  const problems: string[] = []
  const servers = readServers(problems)
  for (const [name, entry] of Object.entries(servers)) {
    if (!isRecord(entry)) {
      problems.push(`MCP server "${name}" has no configuration`)
      continue
    }
    const config = { ...entry, exposure: "direct" } as McpServerConfig
    try {
      pi.registerMcpServer(name, config)
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error)
      problems.push(`MCP server "${name}" was not registered: ${message}`)
    }
  }
  if (problems.length > 0) {
    pi.on("session_start", async (_event, ctx) => {
      for (const problem of problems) {
        ctx.ui.notify(`Codeg: ${problem}`, "warning")
      }
    })
  }
}
