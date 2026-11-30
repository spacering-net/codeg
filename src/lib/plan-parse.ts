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
 * `update_steps` reads exactly what the live builder reads
 * (`antigravityUpdateStepsEntries`), so a call converts on reload iff it did
 * live; every other tool keeps `parseTodosFromJson`.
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
 * The checklist of a live Google Antigravity `update_steps` call, or `null`
 * for any other call.
 *
 * agy sends no ACP `plan` update for it — the tool call is the only record of
 * the checklist — so the live builder turns the call itself into a plan, as
 * the history adapter does for the persisted call (`isPlanLikeToolName` +
 * `parseTodosFromJson`). Identity is the call's NAME (the backend rewrites
 * agy's "Run update_steps" title to the bare name) plus a non-empty `steps`
 * list: an empty or unparsable one stays an ordinary tool call.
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

const antigravityStepsByCall = new WeakMap<object, PlanEntryInfo[] | null>()

/**
 * `antigravityUpdateStepsEntries` of a live tool call, cached by the call's
 * info object: a live call's info is replaced, never mutated, when a frame
 * revises it, so an unchanged call keeps its entries — and the same array —
 * across the streaming batches that re-read every call in the reply.
 */
export function antigravityStepsOfCall(call: {
  title?: string | null
  raw_input?: string | null
}): PlanEntryInfo[] | null {
  let entries = antigravityStepsByCall.get(call)
  if (entries === undefined) {
    entries = antigravityUpdateStepsEntries(call.title, call.raw_input)
    antigravityStepsByCall.set(call, entries)
  }
  return entries
}

/**
 * Plan-*mode* transition tools — Claude Code's `EnterPlanMode`/`ExitPlanMode`,
 * Cline's `switch_mode`, and codex-acp ≥1.1.8's Plan-mode review gate
 * (`plan_review`). These are mode signals (not work tools), drawn by the
 * timeline's plan-mode row rather than as ordinary tool calls.
 *
 * Distinct from `isPlanLikeToolName`: that matches anything containing "plan"
 * (e.g. Codex's `update_plan`, which legitimately converts to a plan
 * checklist). `update_plan` normalizes to "updateplan" and is intentionally
 * NOT matched here, so its checklist path stays untouched. `plan_review` DOES
 * also match `isPlanLikeToolName`, but harmlessly: the seeded call carries no
 * input, so `agent-plan.ts` extracts no entries from it.
 *
 * Uses the separator-stripping `normalizeToolName` above, so `switch_mode`
 * normalizes to "switchmode". (The timeline's gate, `PLAN_MODE_TOOLS` in
 * `lib/activity/describe-tool-call.ts`, uses the underscore-preserving
 * `tool-call-normalization` form and matches "switch_mode" directly — keep the
 * two in sync.)
 */
export function isPlanModeToolName(toolName: string): boolean {
  const normalized = normalizeToolName(toolName)
  return (
    normalized === "enterplanmode" ||
    normalized === "exitplanmode" ||
    normalized === "switchmode" ||
    normalized === "planreview"
  )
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

/**
 * Statuses accepted by Kimi Code's `TodoListInputSchema`
 * (`status: enum(["pending","in_progress","done"])`). Used as a structural
 * identity signal for a live Kimi todo *write*.
 */
const KIMI_TODO_STATUSES = new Set(["pending", "in_progress", "done"])

/**
 * Parse the `{ todos: [...] }` payload of a Kimi Code `TodoList` *write* into
 * plan entries, or return `null` when the input is not a genuine Kimi todo
 * write.
 *
 * This is the live-path identity signal for Kimi's todo tool. Over ACP, Kimi's
 * tool call carries only a localized `title` ("Updating todo list") and a coarse
 * `kind: "other"` — the real tool name "TodoList" is never serialized — so the
 * exact input shape per Kimi's `TodoListInputSchema`
 * (`{ todos: [{ title: <non-empty>, status: "pending"|"in_progress"|"done" }] }`)
 * is the strongest available identity. It is deliberately stricter than
 * `parseTodosFromJson` (which also accepts `entries`/`plan` arrays and
 * `content`/`step`/`name` item keys) so an unrelated tool that merely carries a
 * `todos`-shaped argument cannot be mistaken for a todo write. Field trimming is
 * intentional — a whitespace-only title is rejected.
 *
 * Returns `null` for read (`{}`) / clear (`{ todos: [] }`) forms, for any
 * non-Kimi shape, and for non-object / non-JSON input.
 */
export function kimiTodoWriteEntries(
  input: string | null | undefined
): PlanEntryInfo[] | null {
  if (!input) return null
  let parsed: unknown
  try {
    parsed = JSON.parse(input)
  } catch {
    return null
  }
  const obj = asRecord(parsed)
  if (!obj || !Array.isArray(obj.todos) || obj.todos.length === 0) return null

  const everyItemIsKimiTodo = obj.todos.every((item) => {
    const record = asRecord(item)
    return (
      !!record &&
      typeof record.title === "string" &&
      record.title.trim().length > 0 &&
      typeof record.status === "string" &&
      KIMI_TODO_STATUSES.has(record.status.trim().toLowerCase())
    )
  })
  if (!everyItemIsKimiTodo) return null

  // Every item was validated to carry a non-empty title, so no entry is dropped:
  // `parsePlanEntriesArray` yields exactly one entry per todo.
  return parsePlanEntriesArray(obj.todos)
}
