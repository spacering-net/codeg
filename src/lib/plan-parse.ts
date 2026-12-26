import type { PlanEntryInfo } from "@/lib/types"

/**
 * Pure plan/TodoWrite parsing helpers.
 *
 * Kept in a dependency-free module (no imports from the adapter or React
 * components) so both `agent-plan.ts` (overlay extraction) and
 * `ai-elements-adapter.ts` (turning a persisted TodoWrite tool_use into a
 * first-class `plan` part) can share them without an import cycle.
 */

export function asRecord(value: unknown): Record<string, unknown> | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    return null
  }
  return value as Record<string, unknown>
}

export function normalizeStatus(raw: string | null | undefined): string {
  const normalized = (raw ?? "").trim().toLowerCase()
  if (normalized === "completed" || normalized === "done") return "completed"
  if (
    normalized === "in_progress" ||
    normalized === "in-progress" ||
    normalized === "in progress" ||
    normalized === "running" ||
    normalized === "active"
  ) {
    return "in_progress"
  }
  return "pending"
}

export function normalizePriority(raw: string | null | undefined): string {
  const normalized = (raw ?? "").trim().toLowerCase()
  if (normalized === "high" || normalized === "urgent") return "high"
  if (normalized === "low") return "low"
  return "medium"
}

export function parsePlanEntriesArray(items: unknown[]): PlanEntryInfo[] {
  const entries: PlanEntryInfo[] = []

  for (const item of items) {
    const record = asRecord(item)
    if (!record) continue

    const contentCandidate =
      typeof record.content === "string"
        ? record.content
        : typeof record.step === "string"
          ? record.step
          : typeof record.title === "string"
            ? record.title
            : typeof record.name === "string"
              ? record.name
              : ""
    const content = contentCandidate.trim()
    if (!content) continue

    entries.push({
      content,
      status: normalizeStatus(
        typeof record.status === "string" ? record.status : undefined
      ),
      priority: normalizePriority(
        typeof record.priority === "string" ? record.priority : undefined
      ),
    })
  }

  return entries
}

export function parseTodosFromJson(input: string): PlanEntryInfo[] {
  try {
    const parsed: unknown = JSON.parse(input)
    const obj = asRecord(parsed)
    if (!obj) return []

    const candidateLists: unknown[][] = []
    if (Array.isArray(obj.todos)) {
      candidateLists.push(obj.todos)
    }
    if (Array.isArray(obj.entries)) {
      candidateLists.push(obj.entries)
    }
    if (Array.isArray(obj.plan)) {
      candidateLists.push(obj.plan)
    }

    for (const list of candidateLists) {
      const parsedEntries = parsePlanEntriesArray(list)
      if (parsedEntries.length > 0) {
        return parsedEntries
      }
    }

    return []
  } catch {
    return []
  }
}

export function normalizeToolName(toolName: string): string {
  return toolName.toLowerCase().replace(/[^a-z0-9]/g, "")
}

export function isPlanLikeToolName(toolName: string): boolean {
  const normalized = normalizeToolName(toolName)
  if (normalized === "todowrite") return true
  // Kimi Code's todo tool is named `TodoList` (normalizes to "todolist", which
  // also covers "todo_list" since `normalizeToolName` strips separators). Like
  // `TodoWrite`, conversion to a plan still requires non-empty parsed entries
  // at the call site, so read/clear forms stay normal tool calls.
  if (normalized === "todolist") return true
  // Google Antigravity's checklist tool, `update_steps` — the bare name both
  // the history parser and (rewritten from agy's "Run update_steps") the live
  // path give the call.
  if (normalized === ANTIGRAVITY_UPDATE_STEPS) return true
  return normalized.includes("plan")
}

const ANTIGRAVITY_UPDATE_STEPS = "updatesteps"

/**
 * The checklist a persisted plan-like tool call wrote (`isPlanLikeToolName`
 * first), for the history adapter and the plan overlay. Google Antigravity's
 * `update_steps` has its own shape (`antigravityUpdateStepsEntries`); every
 * other tool keeps `parseTodosFromJson`.
 */
export function planEntriesForToolCall(
  toolName: string,
  input: string | null | undefined
): PlanEntryInfo[] {
  if (normalizeToolName(toolName) === ANTIGRAVITY_UPDATE_STEPS) {
    return antigravityUpdateStepsEntries(toolName, input) ?? []
  }
  return input ? parseTodosFromJson(input) : []
}

/**
 * The checklist of a Google Antigravity `update_steps` call, or `null` for any
 * other call.
 *
 * agy sends no ACP `plan` update for it — the tool call is the only record of
 * the checklist — so the call itself is drawn as a plan. Identity is the call's
 * NAME (the backend rewrites agy's "Run update_steps" title to the bare name)
 * plus a non-empty `steps` list: an empty or unparsable one stays an ordinary
 * tool call.
 */
export function antigravityUpdateStepsEntries(
  toolName: string | null | undefined,
  input: string | null | undefined
): PlanEntryInfo[] | null {
  if (!toolName || !input) return null
  if (normalizeToolName(toolName) !== ANTIGRAVITY_UPDATE_STEPS) return null
  try {
    const obj = asRecord(JSON.parse(input))
    if (!obj || !Array.isArray(obj.steps)) return null
    const entries = parsePlanEntriesArray(obj.steps)
    return entries.length > 0 ? entries : null
  } catch {
    return null
  }
}

/**
 * Extract freeform plan markdown from a plan-mode tool's input. Looks at
 * `plan`/`Plan` directly and one level into a `rawInput`/`raw_input` envelope
 * (some hosts wrap the real arguments). Pure and dependency-free so the
 * plan-mode marker can import it without an adapter/component cycle.
 * Returns null when there is no non-empty plan string.
 */
export function extractPlanMarkdown(
  input: Record<string, unknown>
): string | null {
  const direct = input.plan ?? input.Plan
  if (typeof direct === "string" && direct.trim().length > 0) return direct

  const nested =
    typeof input.rawInput === "object" && input.rawInput !== null
      ? (input.rawInput as Record<string, unknown>)
      : typeof input.raw_input === "object" && input.raw_input !== null
        ? (input.raw_input as Record<string, unknown>)
        : null
  if (nested) {
    const nestedPlan = nested.plan ?? nested.Plan
    if (typeof nestedPlan === "string" && nestedPlan.trim().length > 0) {
      return nestedPlan
    }
  }

  return null
}
