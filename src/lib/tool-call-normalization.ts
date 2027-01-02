/**
 * What the UI calls a tool call.
 *
 * Which family a call belongs to is the backend's decision: every transcript
 * item carries `ToolCall.canonical` (the Rust drivers, dialects and history
 * parsers compute it from the native name, the input and whatever the agent
 * stamped on the frame). The UI branches on that family only. What is left
 * here is the one step the family does not cover: the row a family draws,
 * where a family has more than one (a `background` call is a shell session or
 * a task poll, a `codeg` call is one of Codeg's own tools), told apart by the
 * call's own name or input shape — never by an agent's private metadata.
 *
 * The result is the "render name" `AdaptedToolCallPart.toolName` carries and
 * the row components dispatch on (`bash`, `read`, `edit`, `grep`,
 * `delegate_to_agent`, `mcp__<server>__<tool>`, …).
 */

import type { ToolCall, ToolCanonical } from "@/lib/agent-contract"
import { CODEX_SCRIPT_TOOL_NAME } from "@/lib/codex-code-mode"
import { COLLAB_AGENT_TOOL_NAME, isCodexCollabInput } from "@/lib/collab-tool"
import { WAIT_TOOL_NAME, WRITE_STDIN_TOOL_NAME } from "@/lib/shell-session-tool"

/**
 * Codeg's own MCP tools, by the name each row dispatches on. The server
 * prefix and separator vary by host (`mcp__codeg-mcp__<tool>`,
 * `codeg-mcp/<tool>`, `codeg.<tool>`), so a name is matched by its suffix
 * after any separator. `ask_user_question` draws the question row.
 *
 * The names of {@link AGENT_TOOLS} are not here: other agents have tools of
 * their own called the same.
 */
const CODEG_TOOLS: Readonly<Record<string, string>> = {
  delegate_to_agent: "delegate_to_agent",
  get_delegation_status: "get_delegation_status",
  cancel_delegation: "cancel_delegation",
  resume_delegation: "resume_delegation",
  steer_delegation: "steer_delegation",
  check_user_feedback: "check_user_feedback",
  get_session_info: "get_session_info",
  task_progress: "task_progress",
  task_complete: "task_complete",
  create_automation: "create_automation",
  create_work_task: "create_work_task",
  create_goal: "create_goal",
  update_goal: "update_goal",
  get_goal: "get_goal",
  ask_user_question: "question",
}

const CODEG_TOOL_SUFFIX_RE = new RegExp(
  `(?:^|[^a-z0-9])(${Object.keys(CODEG_TOOLS).join("|")})$`
)

/** The tools agents have for one another. */
export const AGENT_TOOLS = [
  "start_agent",
  "tell_agent",
  "list_agents",
  "stop_agent",
] as const
export type AgentTool = (typeof AGENT_TOOLS)[number]

export function isAgentTool(name: string): name is AgentTool {
  return AGENT_TOOLS.some((tool) => tool === name)
}

/** One of them behind the name of Codeg's server (`codeg-mcp`, `codeg` in
 *  Pi), in any host's spelling. Only an `mcp`, and the `Run` of Antigravity's
 *  titles, may stand ahead of the server: `other-codeg` is another one. */
const AGENT_TOOL_RE = new RegExp(
  "^(?:run\\s+)?(?:mcp[^a-z0-9]+)?" +
    `codeg(?:[-_]mcp)?[^a-z0-9]+(${AGENT_TOOLS.join("|")})$`
)

/** The Codeg tool `name` spells, in its render name; null for any other. */
export function codegToolName(name: string): string | null {
  const spelled = name.trim().toLowerCase()
  const match = CODEG_TOOL_SUFFIX_RE.exec(spelled)
  if (match) return CODEG_TOOLS[match[1]!] ?? null
  return AGENT_TOOL_RE.exec(spelled)?.[1] ?? null
}

/**
 * The render names, by the family each one draws for. Also what a part built
 * without an item (a fixture, a synthesized card) is classified by.
 */
const RENDER_NAME_FAMILY: Readonly<Record<string, ToolCanonical>> = {
  bash: "shell",
  exec_command: "shell",
  [WAIT_TOOL_NAME]: "background",
  [WRITE_STDIN_TOOL_NAME]: "background",
  taskoutput: "background",
  taskstop: "background",
  bashoutput: "background",
  killshell: "background",
  read: "read",
  write: "write",
  edit: "edit",
  apply_patch: "edit",
  notebookedit: "edit",
  delete: "edit",
  move: "edit",
  grep: "search",
  glob: "glob",
  ls: "glob",
  webfetch: "web_fetch",
  websearch: "web_search",
  todowrite: "todo",
  taskcreate: "todo",
  taskupdate: "todo",
  tasklist: "todo",
  taskget: "todo",
  agent: "subagent",
  [COLLAB_AGENT_TOOL_NAME]: "subagent",
  enterplanmode: "plan_mode",
  exitplanmode: "plan_mode",
  switch_mode: "plan_mode",
  plan_review: "plan_mode",
  question: "question",
  skill: "skill",
  monitor: "monitor",
  create_goal: "goal",
  update_goal: "goal",
  get_goal: "goal",
  lsp: "lsp",
  delegate_to_agent: "codeg",
  get_delegation_status: "codeg",
  cancel_delegation: "codeg",
  resume_delegation: "codeg",
  steer_delegation: "codeg",
  check_user_feedback: "codeg",
  get_session_info: "codeg",
  task_progress: "codeg",
  task_complete: "codeg",
  create_automation: "codeg",
  create_work_task: "codeg",
}

/**
 * The family a render name draws for: `mcp` for an MCP-shaped name, `other`
 * for anything else. Only for parts that carry no `canonical` of their own.
 */
export function familyOfRenderName(name: string): ToolCanonical {
  const lower = name.trim().toLowerCase()
  const codeg = codegToolName(lower)
  if (codeg) return RENDER_NAME_FAMILY[codeg] ?? "codeg"
  const family = RENDER_NAME_FAMILY[lower]
  if (family) return family
  return /^mcp__.+__.+$/i.test(lower) ? "mcp" : "other"
}

/** The family a part renders as: its item's, or what its name says. */
export function toolCallFamily(part: {
  canonical?: ToolCanonical
  toolName: string
}): ToolCanonical {
  return part.canonical ?? familyOfRenderName(part.toolName)
}

/**
 * A tool name as the rows compare it: a Codeg tool under any host prefix
 * collapses to its render name, a render name to its lower-case self, and
 * anything else is kept as spelled (it is what a generic row shows). An
 * empty name reads as `tool`.
 */
export function normalizeToolName(toolName: string): string {
  const trimmed = toolName.trim()
  if (!trimmed) return "tool"
  const codeg = codegToolName(trimmed)
  if (codeg) return codeg
  const lower = trimmed.toLowerCase()
  return lower in RENDER_NAME_FAMILY ? lower : trimmed
}

/** `name` lower-cased with its separators dropped: `Task_Create` → `taskcreate`. */
function compact(name: string): string {
  return name
    .trim()
    .toLowerCase()
    .replace(/[\s_.-]+/g, "")
}

/** The last segment of a namespaced name: `functions.exec_command` → `exec_command`. */
function lastSegment(name: string): string {
  const lower = name.trim().toLowerCase()
  const at = Math.max(lower.lastIndexOf("."), lower.lastIndexOf("/"))
  return at >= 0 ? lower.slice(at + 1) : lower
}

/** The call's input as the JSON text the rows parse. */
export function toolInputText(
  call: Pick<ToolCall, "input" | "input_streaming">
): string | null {
  if (call.input === undefined || call.input === null) {
    return call.input_streaming ?? null
  }
  if (typeof call.input === "string") return call.input
  try {
    return JSON.stringify(call.input)
  } catch {
    return null
  }
}

function inputRecord(input: unknown): Record<string, unknown> | null {
  if (input && typeof input === "object" && !Array.isArray(input)) {
    return input as Record<string, unknown>
  }
  if (typeof input === "string") {
    try {
      const parsed: unknown = JSON.parse(input)
      return parsed && typeof parsed === "object" && !Array.isArray(parsed)
        ? (parsed as Record<string, unknown>)
        : null
    } catch {
      return null
    }
  }
  return null
}

/** A code-mode script call: its input is a `{code}` script. Drawn as the
 *  script row, which recognises it by the `bash` name plus that input. */
function isScriptInput(input: unknown): boolean {
  return typeof inputRecord(input)?.code === "string"
}

/**
 * `mcp__<server>__<tool>` for the MCP tool an input envelope names: Cline's
 * `use_mcp_tool {server_name, tool_name}`, codex's `{server, tool,
 * arguments}`, Cursor's `custom {providerIdentifier, toolName, args}` — the
 * envelopes the backend reads the call's family from (`canonical_tool`).
 * Null for an input that is no such envelope.
 */
function envelopeToolName(input: unknown): string | null {
  const record = inputRecord(input)
  if (!record) return null
  const server =
    record.server_name ?? record.server ?? record.providerIdentifier
  const tool = record.tool_name ?? record.tool ?? record.toolName
  if (
    typeof server === "string" &&
    server.trim() &&
    typeof tool === "string" &&
    tool.trim()
  ) {
    return `mcp__${server.trim()}__${tool.trim()}`
  }
  return null
}

/**
 * The Codeg operation a `codeg` (or `goal`) call runs (`delegate_to_agent`,
 * `check_user_feedback`, `create_goal`, …): the one its name spells, else
 * the one its MCP envelope names — a Cline `use_mcp_tool` or Cursor `custom`
 * call is named after the envelope, not the operation. Null when neither
 * names one.
 */
export function codegOperation(
  call: Pick<ToolCall, "name" | "input">
): string | null {
  const named = codegToolName(call.name)
  if (named) return named
  const enveloped = envelopeToolName(call.input)
  if (enveloped) return codegToolName(enveloped)
  // Without its server a name says nothing by itself: the backend's word that
  // the call is Codeg's does (Kiro names no server).
  const bare = call.name.trim().toLowerCase()
  return isAgentTool(bare) ? bare : null
}

/**
 * `mcp__<server>__<tool>` for an MCP call: its own name when it already reads
 * as an MCP name, else the server and tool its input envelope names
 * (`envelopeToolName`), else the name as it came.
 */
function mcpRenderName(call: Pick<ToolCall, "name" | "input">): string {
  const name = call.name.trim()
  if (/^mcp__.+__.+$/i.test(name)) return name
  const enveloped = envelopeToolName(call.input)
  if (enveloped) return enveloped
  const separated = /^([A-Za-z0-9][\w-]*)(?:[/:]|__)([A-Za-z0-9][\w.-]*)$/.exec(
    name
  )
  return separated ? `mcp__${separated[1]}__${separated[2]}` : name
}

const EDIT_VARIANTS: Readonly<Record<string, string>> = {
  applypatch: "apply_patch",
  patch: "apply_patch",
  notebookedit: "notebookedit",
  delete: "delete",
  move: "move",
}

const TODO_VARIANTS: ReadonlySet<string> = new Set([
  "taskcreate",
  "taskupdate",
  "tasklist",
  "taskget",
])

const BACKGROUND_VARIANTS: Readonly<Record<string, string>> = {
  [WAIT_TOOL_NAME]: WAIT_TOOL_NAME,
  writestdin: WRITE_STDIN_TOOL_NAME,
  taskoutput: "taskoutput",
  taskstop: "taskstop",
  bashoutput: "bashoutput",
  killshell: "killshell",
  killbash: "killshell",
}

const GOAL_NAMES: ReadonlySet<string> = new Set([
  "create_goal",
  "update_goal",
  "get_goal",
])

/** The row a tool call draws: its family, narrowed where the family has
 *  several rows. See the module docs. */
export function toolRenderName(
  call: Pick<ToolCall, "name" | "canonical" | "input" | "input_streaming">
): string {
  const short = compact(call.name)
  switch (call.canonical) {
    case "shell":
      if (isScriptInput(call.input)) return "bash"
      return lastSegment(call.name) === "exec_command" ? "exec_command" : "bash"
    case "background":
      return BACKGROUND_VARIANTS[short] ?? (short || "taskoutput")
    case "read":
    case "image_view":
      return "read"
    case "write":
      return "write"
    case "edit": {
      const variant = EDIT_VARIANTS[short]
      if (variant) return variant
      const text = toolInputText(call)
      return text?.includes("*** Begin Patch") ? "apply_patch" : "edit"
    }
    case "search":
      return "grep"
    case "glob":
      return /^(?:ls|listdir|listdirectory)$/.test(short) ? "ls" : "glob"
    case "web_fetch":
      return "webfetch"
    case "web_search":
      return "websearch"
    case "todo":
      return TODO_VARIANTS.has(short) ? short : "todowrite"
    case "subagent":
      return isCodexCollabInput(toolInputText(call))
        ? COLLAB_AGENT_TOOL_NAME
        : "agent"
    case "plan_mode":
      if (short.startsWith("enterplan")) return "enterplanmode"
      if (short.startsWith("exitplan")) return "exitplanmode"
      if (short === "planreview") return "plan_review"
      return "switch_mode"
    case "question":
      return "question"
    case "skill":
      return "skill"
    case "monitor":
      return "monitor"
    case "goal": {
      const goal = codegOperation(call)
      return goal && GOAL_NAMES.has(goal) ? goal : "update_goal"
    }
    case "lsp":
      return "lsp"
    case "codeg":
      if (isScriptInput(call.input)) return "bash"
      return codegOperation(call) ?? (call.name.trim() || "tool")
    case "mcp":
      return mcpRenderName(call)
    case "other":
      if (isScriptInput(call.input)) return "bash"
      if (short === compact(CODEX_SCRIPT_TOOL_NAME)) {
        return CODEX_SCRIPT_TOOL_NAME
      }
      return call.name.trim() || "tool"
  }
}

/**
 * Wire spellings that mean the same argument as one of the canonical
 * (snake_case) keys every tool card reads. OpenCode names its tool arguments
 * in camelCase, so a live call carries `filePath` / `oldString` where the
 * rows only learned the snake_case names. `include` → `glob` is OpenCode's
 * grep filter.
 */
const TOOL_INPUT_KEY_ALIASES: ReadonlyArray<readonly [string, string]> = [
  ["filePath", "file_path"],
  ["notebookPath", "notebook_path"],
  ["oldString", "old_string"],
  ["newString", "new_string"],
  ["newSource", "new_source"],
  ["replaceAll", "replace_all"],
  ["editMode", "edit_mode"],
  ["cellType", "cell_type"],
  ["include", "glob"],
]

/**
 * Fill in canonical argument names an agent spelled differently on the wire.
 *
 * Only writes a canonical key that is ABSENT (or null/undefined) on the input,
 * so it can never override what an agent actually sent. Returns the SAME
 * object when nothing had to be added, so `useMemo` consumers keep their
 * reference.
 */
export function aliasToolInputKeys(
  parsed: Record<string, unknown> | null
): Record<string, unknown> | null {
  if (!parsed) return parsed
  let out: Record<string, unknown> | null = null
  for (const [alias, canonical] of TOOL_INPUT_KEY_ALIASES) {
    const value = parsed[alias]
    if (value === undefined || value === null) continue
    const existing = parsed[canonical]
    if (existing !== undefined && existing !== null) continue
    out ??= { ...parsed }
    out[canonical] = value
  }
  return out ?? parsed
}

const CODEX_MCP_INPUT_KEYS: ReadonlySet<string> = new Set([
  "server",
  "tool",
  "arguments",
])

/**
 * Whether a parsed tool input is an MCP call envelope `{server, tool,
 * arguments}` (no other key), which wraps the call's own arguments.
 */
export function isCodexMcpInput(parsed: Record<string, unknown>): boolean {
  const { server, tool } = parsed
  return (
    typeof server === "string" &&
    typeof tool === "string" &&
    server.trim() !== "" &&
    tool.trim() !== "" &&
    Object.keys(parsed).every((key) => CODEX_MCP_INPUT_KEYS.has(key))
  )
}

/** The rollout's name for Codex's `sleep` tool, and the name the backend gives
 *  codex-acp's live call (titled by its length, `{durationMs}` for input). */
export const CODEX_SLEEP_TOOL_NAME = "sleep"
