/**
 * The MCP engine's commands and its event.
 *
 * Everything goes through the window's transport, so it reads and writes the
 * agent configuration of whatever host that transport reaches: this computer,
 * a remote workspace's host, or the server behind a browser.
 *
 * `mcp_apply` and `mcp_parse_snippet` answer every outcome in their result —
 * a busy lock, a file changed elsewhere, a failed write — and reject only when
 * the request never reached the engine (see `./errors.ts`). Callers check
 * `outcome` and `ok`, never rely on a throw.
 */
import { getTransport, type UnsubscribeFn } from "@/lib/transport"
import {
  normalizeApplyResult,
  normalizeChanged,
  normalizeInventory,
  normalizeSnippet,
} from "./normalize"
import {
  MCP_CHANGED_EVENT,
  type McpApplyArgs,
  type McpApplyResult,
  type McpChanged,
  type McpInventory,
  type McpSnippet,
  type ProjectMcpListResult,
  type ProjectMcpServerInput,
  type ProjectMcpUpsertResult,
} from "./types"

/** Every agent's configuration, read afresh. Writes nothing. */
export async function mcpInventory(): Promise<McpInventory> {
  return normalizeInventory(await getTransport().call("mcp_inventory"))
}

/**
 * Carry out `ops` — all of them or none — or, with `preflight`, only check
 * them. `basis` is each agent's `config.basis` as the caller last saw it; a
 * real run needs one for every agent it names.
 */
export async function mcpApply(params: McpApplyArgs): Promise<McpApplyResult> {
  return normalizeApplyResult(
    await getTransport().call("mcp_apply", {
      basis: params.basis ?? {},
      ops: params.ops,
      preflight: params.preflight ?? false,
    })
  )
}

/** The servers a pasted piece of configuration names. Writes nothing. */
export async function mcpParseSnippet(text: string): Promise<McpSnippet> {
  return normalizeSnippet(
    await getTransport().call("mcp_parse_snippet", { text })
  )
}

/**
 * `mcp://changed`: some agent's configuration was written by Codeg — by this
 * window or any other, or by another client of the same server. It names the
 * agents, nothing else; the answer to it is a fresh `mcp_inventory`.
 */
export function onMcpChanged(
  handler: (payload: McpChanged) => void
): Promise<UnsubscribeFn> {
  return getTransport().subscribe<unknown>(MCP_CHANGED_EVENT, (payload) =>
    handler(normalizeChanged(payload))
  )
}

export interface McpWorkspaceFolder {
  id: number
  name: string
  path: string
}

/** Open + recent workspace folders for picking a project MCP target. */
export async function listWorkspaceFoldersForMcp(): Promise<
  McpWorkspaceFolder[]
> {
  const [open, all] = await Promise.all([
    getTransport()
      .call<McpWorkspaceFolder[]>("list_open_folder_details")
      .catch(() => [] as McpWorkspaceFolder[]),
    getTransport()
      .call<McpWorkspaceFolder[]>("list_all_folder_details")
      .catch(() => [] as McpWorkspaceFolder[]),
  ])
  const seen = new Set<string>()
  const merged: McpWorkspaceFolder[] = []
  for (const folder of [...open, ...all]) {
    if (!folder?.path || seen.has(folder.path)) continue
    seen.add(folder.path)
    merged.push({
      id: folder.id,
      name: folder.name || folder.path,
      path: folder.path,
    })
  }
  return merged
}

/** Read `<projectPath>/.mcp.json`. */
export async function mcpProjectList(
  projectPath: string
): Promise<ProjectMcpListResult> {
  return getTransport().call<ProjectMcpListResult>("mcp_project_list", {
    projectPath,
  })
}

/** Add or update servers inside `<projectPath>/.mcp.json`. */
export async function mcpProjectUpsert(params: {
  projectPath: string
  servers: ProjectMcpServerInput[]
  overwrite?: boolean
}): Promise<ProjectMcpUpsertResult> {
  return getTransport().call<ProjectMcpUpsertResult>("mcp_project_upsert", {
    projectPath: params.projectPath,
    servers: params.servers,
    overwrite: params.overwrite ?? false,
  })
}

/** Enable or disable a server inside `<projectPath>/.mcp.json`. */
export async function mcpProjectSetEnabled(params: {
  projectPath: string
  key: string
  enabled: boolean
}): Promise<ProjectMcpListResult> {
  return getTransport().call<ProjectMcpListResult>("mcp_project_set_enabled", {
    projectPath: params.projectPath,
    key: params.key,
    enabled: params.enabled,
  })
}

/** Remove a server from `<projectPath>/.mcp.json`. */
export async function mcpProjectRemove(params: {
  projectPath: string
  key: string
}): Promise<ProjectMcpListResult> {
  return getTransport().call<ProjectMcpListResult>("mcp_project_remove", {
    projectPath: params.projectPath,
    key: params.key,
  })
}
