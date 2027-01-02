/**
 * `describeToolCall`: one tool call → the structured description every
 * activity row is drawn from (kind, target, metric, status, exit, files, MCP
 * identity…).
 *
 * This is the single place a call is mapped to the row it gets. The switch
 * reads the call's family (`ToolCall.canonical`, which the backend computes)
 * and narrows it by the render name the row components dispatch on
 * (`toolRenderName`), so a tool can no longer get its icon from one spelling
 * and its body from another. Payload fields come from the item: its input and
 * output, `changes`, `exit_code`, `approval`.
 */

import type { AdaptedToolCallPart } from "@/lib/adapters/ai-elements-adapter"
import { agentToolCall } from "@/lib/agent-tools"
import { parseBackgroundLaunch } from "@/lib/background-task"
import { CODEX_SCRIPT_TOOL_NAME } from "@/lib/codex-code-mode"
import { isCodegMcpWorkbenchTool } from "@/lib/codeg-mcp-tool"
import { COLLAB_AGENT_TOOL_NAME } from "@/lib/collab-tool"
import { isContextCompactionMeta } from "@/lib/context-compaction"
import {
  isCodeModeDelegationCall,
  isDelegateToAgentToolName,
} from "@/lib/delegation-card"
import {
  extractAnnouncedSessionId,
  isShellSessionToolName,
  parseShellSessionInput,
  WAIT_TOOL_NAME,
} from "@/lib/shell-session-tool"
import {
  aliasToolInputKeys,
  CODEX_SLEEP_TOOL_NAME,
  isCodexMcpInput,
  normalizeToolName,
  toolCallFamily,
} from "@/lib/tool-call-normalization"
import { approvalFromItem } from "./approval"
import { isCodeModeScriptCall, parseScriptCard } from "./code-mode"
import {
  detectHeredoc,
  extractAgentReportedExit,
  extractCommandExit,
  type CommandExit,
  extractDisplayCommandFromToolInput,
  extractWallTimeMs,
  normalizeCommandOutput,
  simplifyShellCommand,
} from "./command"
import { describeEditFiles } from "./edit"
import { isExitAnswer, readCommandExit, signalOfExitCode } from "./exit-meaning"
import {
  readLineCount,
  searchResultText,
  summarizeSearchResult,
  type SearchOutcome,
} from "./explore"
import { countLines, ellipsis, formatSpan, shortPath } from "./format"
import {
  extractJsonField,
  findStringFieldDeep,
  isLikelyIdField,
  num,
  tryParseJson,
} from "./json"
import {
  mcpArgumentPreview,
  mcpResultLabel,
  mcpResultPayload,
  parseMcpToolName,
  type McpIdentity,
} from "./mcp"
import { toolCallStatus, type StepStatus } from "./status"
import type {
  CommandInfo,
  ToolDescriptor,
  ToolMetric,
  ToolNote,
  ToolStepKind,
  ToolTarget,
} from "./types"

/** How long Codex's `sleep` was asked to last: `duration_ms` in the rollout,
 *  `durationMs` on codex-acp's live call. */
function sleepDurationMs(input: string | null | undefined): number | null {
  const parsed = input ? tryParseJson(input) : null
  if (!parsed) return null
  return num(parsed, "duration_ms") ?? num(parsed, "durationMs") ?? null
}

/** Which row a tool call gets, before any of its payload is read. */
export function toolStepKind(part: AdaptedToolCallPart): ToolStepKind {
  if (isContextCompactionMeta(part.meta)) return "compaction"
  const name = normalizeToolName(part.toolName).toLowerCase()
  // A code-mode script (`{code}` input, drawn under the `bash` name) runs
  // tools rather than a command: one whose code delegates is a delegation,
  // any other a script — its input is the script, which a command row would
  // show as an empty command line. On such a call the input shape outranks
  // the family.
  if (isCodeModeDelegationCall(name, part.input ?? null)) {
    return part.toolCallId ? "delegation" : "generic"
  }
  if (isCodeModeScriptCall(name, part.input ?? null)) return "script"
  switch (toolCallFamily(part)) {
    case "shell":
      return "command"
    case "background":
      return isShellSessionToolName(name) ? "shell-session" : "generic"
    case "read":
    case "image_view":
      return "read"
    case "write":
    case "edit":
      return "edit"
    case "search":
      return "search"
    case "glob":
      return name === "ls" ? "list" : "glob"
    case "web_fetch":
      return "fetch"
    case "web_search":
      return "web-search"
    case "todo":
      return "todo"
    case "subagent":
      return name === COLLAB_AGENT_TOOL_NAME ? "collab-agent" : "agent"
    case "plan_mode":
      return "plan-mode"
    case "question":
      return "question"
    case "skill":
      return "skill"
    case "monitor":
      return "monitor"
    case "goal":
      return name === "create_goal" || name === "update_goal"
        ? "goal"
        : "generic"
    case "codeg":
      return codegStepKind(part, name)
    case "mcp":
      return mcpIdentityOf(part) ? "mcp" : "generic"
    case "lsp":
      return "generic"
    case "other":
      return otherStepKind(part, name)
  }
}

/** Codeg's own tools, by which one the call is. */
function codegStepKind(part: AdaptedToolCallPart, name: string): ToolStepKind {
  switch (name) {
    case "start_agent":
      return "start-agent"
    case "tell_agent":
      return "tell-agent"
    case "list_agents":
      return "list-agents"
    case "stop_agent":
      return "stop-agent"
    case "get_delegation_status":
      return "delegation-status"
    case "cancel_delegation":
      return "delegation-cancel"
    case "check_user_feedback":
      return "feedback"
    case "question":
      return "question"
    case "create_goal":
    case "update_goal":
      return "goal"
    case "resume_delegation":
      return part.toolCallId ? "delegation-resume" : "workbench"
  }
  if (isDelegateToAgentToolName(name)) {
    return part.toolCallId ? "delegation" : "generic"
  }
  if (isCodegMcpWorkbenchTool(name)) return "workbench"
  return "generic"
}

/** The `other` family's rows of their own, by the tool's name. */
function otherStepKind(part: AdaptedToolCallPart, name: string): ToolStepKind {
  switch (name) {
    case "attempt_completion":
      return "completion"
    case "sandboxnetworkaccess":
      return "network"
    case "memory_recall":
      return "memory"
    case CODEX_SLEEP_TOOL_NAME:
      return sleepDurationMs(part.input) === null ? "generic" : "sleep"
    case CODEX_SCRIPT_TOOL_NAME:
      return "script"
  }
  return mcpIdentityOf(part) ? "mcp" : "generic"
}

function mcpIdentityOf(part: AdaptedToolCallPart): McpIdentity | null {
  return parseMcpToolName(part.toolName)
}

// ── field access ──────────────────────────────────────────────────────────

interface Payload {
  input: string | null
  output: string | null
  parsed: Record<string, unknown> | null
  field: (key: string) => string | null
}

function payloadOf(part: AdaptedToolCallPart): Payload {
  const input = part.input ?? null
  const output = part.output ?? part.errorText ?? null
  const parsed =
    aliasToolInputKeys(input ? tryParseJson(input) : null) ??
    (output ? tryParseJson(output) : null)
  const field = (key: string): string | null => {
    const nested = findStringFieldDeep(parsed, key)
    if (nested) return nested
    if (input) {
      const fromInput = extractJsonField(input, key)
      if (fromInput) return fromInput
    }
    return null
  }
  return { input, output, parsed, field }
}

function filePathOf(payload: Payload): string | null {
  return (
    payload.field("file_path") ??
    payload.field("filePath") ??
    payload.field("target_file") ??
    payload.field("targetFile") ??
    payload.field("filename") ??
    payload.field("path") ??
    payload.field("notebook_path")
  )
}

function pathTarget(path: string): ToolTarget {
  const text = shortPath(path)
  return text === path ? { text, path } : { text, full: path, path }
}

function textTarget(value: string, max: number): ToolTarget {
  const clean = value.replace(/\s+/g, " ").trim()
  const text = ellipsis(clean, max)
  return text === value ? { text } : { text, full: value }
}

/** The first argument that reads as a value rather than an id. */
function firstMeaningfulArgument(
  parsed: Record<string, unknown> | null
): string | null {
  if (!parsed) return null
  for (const [key, value] of Object.entries(parsed)) {
    if (isLikelyIdField(key)) continue
    if (typeof value === "string" && value.trim().length > 0) {
      return ellipsis(value.replace(/\s+/g, " ").trim(), 60)
    }
  }
  return null
}

// ── per-kind descriptions ─────────────────────────────────────────────────

function emptyDescriptor(
  kind: ToolStepKind,
  toolName: string,
  status: StepStatus
): ToolDescriptor {
  return {
    kind,
    toolName,
    status,
    target: null,
    detail: null,
    notes: [],
    metric: null,
    exit: null,
    exitMeaning: null,
    command: null,
    files: null,
    mcp: null,
    background: null,
    approval: null,
  }
}

function searchMetric(outcome: SearchOutcome | null): ToolMetric | null {
  if (!outcome) return null
  switch (outcome.kind) {
    case "none":
      return { kind: "noMatch" }
    case "matches":
      return { kind: "matches", count: outcome.matches, files: outcome.files }
    case "files":
      return { kind: "files", count: outcome.files }
    case "lines":
      return { kind: "results", count: outcome.lines }
  }
}

function readRange(parsed: Record<string, unknown> | null): string | null {
  if (!parsed) return null
  const offset = num(parsed, "offset")
  const limit = num(parsed, "limit")
  if (offset === undefined && limit === undefined) return null
  // OpenCode 2.2.7 reads a negative offset back from the end of the file
  // (`-50`: the last 50 lines), whose line numbers the call does not name.
  if (offset !== undefined && offset < 0) return null
  const start = offset !== undefined && offset > 0 ? offset : 1
  if (limit === undefined) return `L${start}–`
  return `L${start}–${start + Math.max(limit, 1) - 1}`
}

/** Claude Code's Read flags worth naming: past the size limit (CLI
 *  2.1.296+), and the PDF pages it read. */
function readNotes(parsed: Record<string, unknown> | null): ToolNote[] {
  if (!parsed) return []
  const notes: ToolNote[] = []
  const pages = parsed.pages
  if (typeof pages === "string" && pages.trim()) {
    notes.push({ kind: "pages", value: pages.trim() })
  }
  if (parsed.allow_large === true || parsed.allow_large === "true") {
    notes.push({ kind: "allowLarge" })
  }
  return notes
}

/** The exit code the transcript kept as a field (`ToolCall.exit_code`),
 *  ahead of any read from the output text. */
function structuredExit(part: AdaptedToolCallPart): CommandExit | null {
  return typeof part.exitCode === "number"
    ? { code: part.exitCode, signal: null }
    : null
}

function describeCommand(
  part: AdaptedToolCallPart,
  payload: Payload,
  base: ToolDescriptor
): ToolDescriptor {
  const display =
    extractDisplayCommandFromToolInput(part.input) ??
    extractDisplayCommandFromToolInput(part.output) ??
    extractDisplayCommandFromToolInput(part.errorText) ??
    ""
  const described = payload.field("description") ?? part.displayTitle ?? null
  const description =
    described && described.trim() && described.trim() !== display.trim()
      ? described.trim()
      : null
  const command: CommandInfo = {
    display,
    lineCount: display ? countLines(display) : 0,
    heredoc: display ? detectHeredoc(display) : null,
    description,
    session: null,
    durationMs: extractWallTimeMs(payload.output),
    announcedSession:
      base.toolName.toLowerCase() === "exec_command"
        ? extractAnnouncedSessionId(payload.output)
        : null,
  }
  const launch = parseBackgroundLaunch(payload.output)
  const background = launch
    ? { taskId: launch.taskId }
    : part.backgroundTaskId
      ? { taskId: part.backgroundTaskId }
      : null
  // A non-zero exit on a call that still reports success is, as a rule, the
  // program's own text, not its status; only a failure gets an exit badge.
  // The exception is an agent that reports a command's non-zero exit as a
  // SUCCESSFUL call and says so — OpenCode 2's closing `Exited with code N`
  // notice, or the same code as the call's `exit_code` field: that is the
  // agent's status for the command, so the call reads as the failure it is
  // (unless the exit answers the command's question, below).
  const reported =
    base.status === "failed"
      ? (structuredExit(part) ?? extractCommandExit(payload.output))
      : base.status === "succeeded"
        ? (structuredExit(part) ?? extractAgentReportedExit(payload.output))
        : null
  const exit =
    reported && (reported.code !== 0 || reported.signal)
      ? {
          code: reported.code,
          signal: reported.signal ?? signalOfExitCode(reported.code),
        }
      : null
  const exitMeaning = exit
    ? readCommandExit(
        display,
        exit,
        payload.output ? normalizeCommandOutput(payload.output) : ""
      )
    : null
  return {
    ...base,
    // An exit that answers the command's question — a search that matched
    // nothing — is no failure.
    status: isExitAnswer(exitMeaning)
      ? "succeeded"
      : exit
        ? "failed"
        : base.status,
    command,
    background,
    exit,
    exitMeaning,
  }
}

/**
 * The result of a `Monitor` that started: it names the background task the
 * events will come from, `Monitor started (task <id>, <expiry>). You will be
 * notified on each event. …` (Claude Code 2.1.310). That task is what
 * claude-agent-acp 0.98.0 publishes to the async-task strip, under the same id.
 */
const MONITOR_STARTED_RE = /^Monitor started \(task ([A-Za-z0-9_-]+)[,)]/

/**
 * Claude Code's `Monitor`: a script whose every printed line is an event to
 * the model, or a WebSocket whose every message is. Drawn like a command — the
 * row says what it watches for in the agent's words, the panel shows the
 * command (or the socket) — but its result is only the CLI's note to the model
 * that the watch began, so a started one is shown by its task id.
 */
function describeMonitor(
  payload: Payload,
  base: ToolDescriptor
): ToolDescriptor {
  const parsed = payload.parsed
  const command =
    typeof parsed?.command === "string" && parsed.command.trim()
      ? parsed.command
      : null
  const ws =
    parsed?.ws && typeof parsed.ws === "object" && !Array.isArray(parsed.ws)
      ? (parsed.ws as Record<string, unknown>)
      : null
  const url = !command && typeof ws?.url === "string" ? ws.url : null
  const display = command ?? url ?? ""
  const described =
    typeof parsed?.description === "string" ? parsed.description.trim() : ""
  const started = payload.output
    ? MONITOR_STARTED_RE.exec(payload.output.trimStart())
    : null
  return {
    ...base,
    command: {
      display,
      lineCount: display ? countLines(display) : 0,
      heredoc: command ? detectHeredoc(command) : null,
      description: described && described !== display.trim() ? described : null,
      session: null,
      durationMs: null,
      announcedSession: null,
      ...(url ? { websocket: true } : {}),
    },
    background: started ? { taskId: started[1]! } : null,
  }
}

function describeShellSession(
  part: AdaptedToolCallPart,
  base: ToolDescriptor
): ToolDescriptor {
  const call = parseShellSessionInput(part.input)
  const name = base.toolName.toLowerCase()
  const display = call?.command ? simplifyShellCommand(call.command) : ""
  return {
    ...base,
    command: {
      display,
      lineCount: display ? countLines(display) : 0,
      heredoc: null,
      description: null,
      session: {
        verb: call?.chars
          ? "stdin"
          : name === WAIT_TOOL_NAME && call?.terminate
            ? "terminate"
            : "wait",
        sessionId: call?.sessionId ?? null,
        stdin: call?.chars ? call.chars : null,
      },
      durationMs: extractWallTimeMs(part.output ?? part.errorText),
      announcedSession: null,
    },
    exit:
      base.status === "failed"
        ? (structuredExit(part) ??
          extractCommandExit(part.output ?? part.errorText))
        : null,
  }
}

function describeScript(
  part: AdaptedToolCallPart,
  base: ToolDescriptor
): ToolDescriptor {
  const card = parseScriptCard(part.input, part.meta)
  const title = card?.title
    ? simplifyShellCommand(card.title).split("\n")[0]!
    : ""
  return {
    ...base,
    command: {
      display: title,
      lineCount: card ? countLines(card.source) : 0,
      heredoc: null,
      description: null,
      session: null,
      durationMs: extractWallTimeMs(part.output ?? part.errorText),
      announcedSession: null,
    },
  }
}

function describeEdit(
  part: AdaptedToolCallPart,
  base: ToolDescriptor
): ToolDescriptor {
  const files = describeEditFiles(
    base.toolName.toLowerCase(),
    part.input,
    part.output ?? null,
    part.changes
  )
  let additions = 0
  let deletions = 0
  let counted = false
  for (const file of files) {
    if (file.additions !== null) {
      additions += file.additions
      counted = true
    }
    if (file.deletions !== null) {
      deletions += file.deletions
      counted = true
    }
  }
  const live = base.status === "running" || base.status === "pending"
  return {
    ...base,
    files,
    target: files.length === 1 ? pathTarget(files[0]!.path) : null,
    metric:
      counted && !live && (additions > 0 || deletions > 0)
        ? { kind: "diff", additions, deletions }
        : null,
  }
}

function describeMcp(
  part: AdaptedToolCallPart,
  payload: Payload,
  base: ToolDescriptor
): ToolDescriptor {
  const identity = mcpIdentityOf(part)
  // Cline's `use_mcp_tool {server_name, tool_name, arguments}` and codex's
  // `{server, tool, arguments}` both wrap the call's own arguments; history
  // keeps codex's bare. An envelope counts only when it names the very server
  // and tool the row is for — another tool taking those keys as its own
  // arguments names someone else.
  const parsed = payload.parsed
  const codexEnvelope =
    parsed !== null &&
    isCodexMcpInput(parsed) &&
    identity !== null &&
    String(parsed.server).trim() === identity.server &&
    String(parsed.tool).trim() === identity.tool
  const clineEnvelope =
    parsed !== null &&
    identity !== null &&
    typeof parsed.server_name === "string" &&
    typeof parsed.tool_name === "string" &&
    parsed.server_name.trim() === identity.server &&
    parsed.tool_name.trim() === identity.tool
  const clineArgs =
    parsed && (clineEnvelope || codexEnvelope)
      ? (parsed.arguments ?? (codexEnvelope ? {} : null))
      : null
  const argsSource =
    clineArgs === null
      ? part.input
      : typeof clineArgs === "string"
        ? clineArgs
        : JSON.stringify(clineArgs)
  const argument = mcpArgumentPreview(argsSource)
  const result =
    base.status === "succeeded"
      ? mcpResultLabel(mcpResultPayload(part.output ?? null))
      : null
  const detail = [argument, result].filter(Boolean).join(" · ") || null
  return {
    ...base,
    mcp: identity,
    target: identity ? { text: identity.tool } : null,
    detail,
  }
}

function genericName(part: AdaptedToolCallPart, normalized: string): string {
  const lower = normalized.toLowerCase()
  // `tool` / `task` / `lsp` are catch-all names; the native name says more.
  if (lower === "tool" || lower === "task" || lower === "lsp") {
    return part.nativeName?.trim() || part.toolName.trim() || normalized
  }
  return normalized
}

function describeTodo(payload: Payload, base: ToolDescriptor): ToolDescriptor {
  const name = base.toolName.toLowerCase()
  if (name === "todowrite") {
    const todos = payload.parsed?.todos
    if (Array.isArray(todos)) {
      const done = todos.filter(
        (t) =>
          !!t &&
          typeof t === "object" &&
          (t as Record<string, unknown>).status === "completed"
      ).length
      return { ...base, detail: `${done}/${todos.length}` }
    }
    return base
  }
  if (name === "taskcreate") {
    const subject = payload.field("subject")
    return subject ? { ...base, target: textTarget(subject, 60) } : base
  }
  if (name === "taskupdate") {
    const id = payload.field("taskId")
    const status = payload.field("status")
    return id
      ? {
          ...base,
          target: { text: `#${id}` },
          detail: status ?? null,
        }
      : base
  }
  return base
}

function describeUncached(part: AdaptedToolCallPart): ToolDescriptor {
  const kind = toolStepKind(part)
  const toolName = normalizeToolName(part.toolName)
  const status = toolCallStatus(part)
  const base = {
    ...emptyDescriptor(kind, toolName, status),
    approval: approvalFromItem(part.approval),
  }
  const payload = payloadOf(part)

  switch (kind) {
    case "command":
      return describeCommand(part, payload, base)
    case "shell-session":
      return describeShellSession(part, base)
    case "script":
      return describeScript(part, base)
    case "monitor":
      return describeMonitor(payload, base)
    case "network": {
      const host = payload.field("host")
      return { ...base, target: host ? textTarget(host, 60) : null }
    }
    case "sleep": {
      const ms = sleepDurationMs(part.input)
      return { ...base, detail: ms === null ? null : formatSpan(ms) }
    }
    case "read": {
      // A read whose input names no path (some agents only send the
      // structured locations) still points at the file it read.
      const path = filePathOf(payload) ?? part.locations?.[0]?.path ?? null
      return {
        ...base,
        target: path ? pathTarget(path) : null,
        detail: readRange(payload.parsed),
        notes: readNotes(payload.parsed),
        metric:
          status === "succeeded" && part.output
            ? lineMetric(readLineCount(part.output))
            : null,
      }
    }
    case "search":
    case "glob":
    case "list": {
      const pattern = payload.field("pattern") ?? payload.field("query")
      const path = payload.field("path")
      const target = pattern
        ? textTarget(pattern, 60)
        : path
          ? pathTarget(path)
          : null
      const text = searchResultText(
        toolName.toLowerCase(),
        part.output,
        part.errorText
      )
      // grep's exit 1 means "found nothing", which codex reports as a failed
      // call carrying its no-match envelope (`searchResultText` reads that as
      // ""): an empty result, not a failure.
      const settled = status === "failed" && text === "" ? "succeeded" : status
      return {
        ...base,
        kind: kind === "glob" && !pattern && path ? "list" : kind,
        status: settled,
        target,
        detail: pattern && path ? shortPath(path) : null,
        metric:
          settled === "succeeded"
            ? searchMetric(summarizeSearchResult(text))
            : null,
      }
    }
    case "fetch": {
      const url = payload.field("url")
      const offset = payload.parsed ? num(payload.parsed, "offset") : undefined
      return {
        ...base,
        target: url ? textTarget(url.replace(/^https?:\/\//, ""), 60) : null,
        // Claude Code's WebFetch reads on past its page window from here.
        notes:
          offset !== undefined && offset > 0
            ? [{ kind: "offset", value: offset }]
            : [],
      }
    }
    case "web-search": {
      const query = payload.field("query")
      return { ...base, target: query ? textTarget(query, 60) : null }
    }
    case "memory":
      return { ...base, detail: part.displayTitle ?? null }
    case "edit":
      return describeEdit(part, base)
    case "mcp":
      return describeMcp(part, payload, base)
    case "skill": {
      // OpenCode 2's skill tool takes the skill as `id`
      // (packages/core/src/tool/plugin/skill.ts, 2.2.0).
      const name =
        payload.field("skill") ?? payload.field("name") ?? payload.field("id")
      return { ...base, target: name ? { text: name } : null }
    }
    case "todo":
      return describeTodo(payload, base)
    case "start-agent":
    case "tell-agent":
    case "list-agents":
    case "stop-agent": {
      const call = agentToolCall(part)
      const whom =
        call?.title ?? (call?.sessionId != null ? `#${call.sessionId}` : null)
      return {
        ...base,
        status: call?.error && status === "succeeded" ? "failed" : status,
        target: whom ? { text: whom } : null,
      }
    }
    case "completion": {
      const result = payload.field("result")
      const firstLine = result?.split("\n")[0]?.trim()
      return {
        ...base,
        target: firstLine ? textTarget(firstLine, 80) : null,
      }
    }
    case "generic": {
      const name = genericName(part, toolName)
      const detail =
        firstMeaningfulArgument(payload.parsed) ?? part.displayTitle ?? null
      return {
        ...base,
        target: { text: name },
        detail: detail && detail !== name ? detail : null,
      }
    }
    default:
      return base
  }
}

function lineMetric(lines: number | null): ToolMetric | null {
  return lines !== null ? { kind: "lines", count: lines } : null
}

const cache = new WeakMap<AdaptedToolCallPart, ToolDescriptor>()

/**
 * Describe one tool call. Cached per part object: settled turns keep their part
 * references across renders (the per-turn adapter cache and the merged-run
 * cache pin them), so their descriptors are computed once.
 */
export function describeToolCall(part: AdaptedToolCallPart): ToolDescriptor {
  const cached = cache.get(part)
  if (cached) return cached
  const descriptor = describeUncached(part)
  cache.set(part, descriptor)
  return descriptor
}
