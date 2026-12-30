/**
 * What a request card shows, and what its buttons answer.
 *
 * An open request (`AgentRequest`, the contract's `Request`) already says
 * everything a card needs: the agent's own options with their `intent`, the
 * approval's `subject`, its `title`, `detail`, `path` and `entries`. The
 * drivers and dialects read the vendor shapes; nothing here sniffs an agent's
 * `_meta` or an ACP tool call any more. What is left is the mapping both ways:
 * request → the view model a card renders, and a card's action → the
 * `RequestAnswer` that goes to `respondToRequest`.
 *
 * The one thing a request points at instead of carrying is the tool call it
 * is about (`item_id`): the card reads that item from the transcript for the
 * command, the diff or the arguments it is asked to approve
 * ({@link toolPreview}).
 */

import { liftShellWrapper } from "@/lib/activity/command"
import type {
  AgentRequest,
  ApprovalSubject,
  FileChange,
  FormField,
  Item,
  OptionIntent,
  QuestionReply,
  RequestAnswer,
  ToolCanonical,
} from "@/lib/agent-contract"
import { showDirectionControls } from "@/lib/direction-controls"
import {
  countUnifiedDiffLineChanges,
  splitNormalizedLines,
} from "@/lib/line-change-stats"
import { toDateTimeLocalValue } from "@/lib/task-schedule"
import type {
  PendingQuestionState,
  PermissionOptionInfo,
  QuestionAnswer,
} from "@/lib/types"

type ObjectLike = Record<string, unknown>

// ── Request kinds ──

export type ApprovalRequest = Extract<AgentRequest, { type: "approval" }>
export type QuestionRequest = Extract<AgentRequest, { type: "question" }>
export type FormRequest = Extract<AgentRequest, { type: "form" }>
export type UrlRequest = Extract<AgentRequest, { type: "url" }>

/**
 * Which card a request renders as. A plan approval is an approval with
 * `subject: plan` and gets the plan card; every other approval subject
 * (tool, workspace trust, hooks, MCP servers, external imports, unknown) the
 * permission card. An `unknown` request gets a card that can only decline.
 */
export type RequestCardKind =
  | "approval"
  | "plan"
  | "question"
  | "form"
  | "url"
  | "unknown"

export function requestCardKind(request: AgentRequest): RequestCardKind {
  switch (request.type) {
    case "approval":
      return request.subject === "plan" ? "plan" : "approval"
    case "question":
      return request.questions.length > 0 ? "question" : "unknown"
    case "form":
      return "form"
    case "url":
      return "url"
    default:
      return "unknown"
  }
}

/**
 * Whether a question request is the single free-text question the compact
 * question card asks (one question, no options, nothing to mask); every
 * other set renders as the multiple-choice card.
 */
export function isFreeTextQuestion(request: QuestionRequest): boolean {
  if (request.questions.length !== 1) return false
  const [q] = request.questions
  return q.options.length === 0 && !q.is_secret
}

// ── Approvals ──

export interface ApprovalOptionView {
  optionId: string
  label: string
  description: string | null
  /** `null` when the agent didn't say what the option does. */
  action: OptionIntent["action"] | null
  scope: OptionIntent["scope"] | null
  /** The mode a plan approval's option continues in. */
  targetMode: string | null
  /** The value the label names. */
  subject: string | null
  /**
   * The accented button: every option that isn't a rejection. An option
   * with no intent is not read as a rejection.
   */
  emphasized: boolean
}

export interface ApprovalView {
  requestId: string
  subject: ApprovalSubject
  title: string
  /** Markdown: a plan, what a folder would run, the agent's reason. */
  detail: string | null
  path: string | null
  /** What the card lists: hooks, MCP servers, imported files. */
  entries: string[]
  options: ApprovalOptionView[]
}

function nonEmpty(value: string | null | undefined): string | null {
  if (typeof value !== "string") return null
  return value.trim().length > 0 ? value : null
}

/** A text the card shows as it came, but for what would reorder it. */
function shownText(value: string | null | undefined): string | null {
  const text = nonEmpty(value)
  return text && showDirectionControls(text)
}

export function approvalView(request: ApprovalRequest): ApprovalView {
  return {
    requestId: request.request_id,
    subject: request.subject,
    title: showDirectionControls(request.title),
    detail: nonEmpty(request.detail),
    path: shownText(request.path),
    entries: (request.entries ?? [])
      .filter((e) => e.trim().length > 0)
      .map(showDirectionControls),
    options: (request.options ?? []).map((option) => ({
      optionId: option.option_id,
      label: showDirectionControls(option.label),
      description: shownText(option.description),
      action: option.intent?.action ?? null,
      scope: option.intent?.scope ?? null,
      targetMode: nonEmpty(option.target_mode),
      subject: nonEmpty(option.subject),
      emphasized: option.intent?.action !== "reject",
    })),
  }
}

/** Whether an approval offers a rejection of its own; a card adds a plain
 *  decline when it doesn't, so every card can be declined. */
export function hasRejectOption(view: ApprovalView): boolean {
  return view.options.some((option) => option.action === "reject")
}

/**
 * The options as the agent-label vocabulary takes them. `kind` is the ACP
 * spelling of the intent (`allow_once`, `reject_always`, …), `meta.subject`
 * the value the label names.
 */
export function vocabularyOptions(
  options: readonly ApprovalOptionView[]
): PermissionOptionInfo[] {
  return options.map((option) => ({
    option_id: option.optionId,
    name: option.label,
    kind:
      option.action === null
        ? ""
        : `${option.action}_${option.scope === "once" ? "once" : "always"}`,
    ...(option.subject ? { meta: { subject: option.subject } } : {}),
  }))
}

/** The intent an ACP option `kind` names (`allow_once`, `reject_always`, …);
 *  none for a kind it doesn't spell. */
function intentOfKind(kind: string): OptionIntent | undefined {
  const match = /^(allow|reject)_(once|always)$/.exec(kind)
  if (!match) return undefined
  return {
    action: match[1] as OptionIntent["action"],
    scope: match[2] as OptionIntent["scope"],
  }
}

/**
 * The approval a summary of one stands for — a request copied whole onto
 * another surface (an assistant's mirror card) as its id, the call it asks
 * about and the agent's options in the ACP spelling — so the same card
 * renders it.
 */
export function approvalRequestOf(summary: {
  requestId: string
  toolCall: unknown
  options: readonly PermissionOptionInfo[]
}): ApprovalRequest {
  return {
    request_id: summary.requestId,
    response_route: "live",
    type: "approval",
    subject: "tool",
    title: toolCallSummary(summary.toolCall).title ?? "",
    options: summary.options.map((option) => {
      const intent = intentOfKind(option.kind)
      const subject = option.meta?.subject
      return {
        option_id: option.option_id,
        label: option.name,
        ...(intent ? { intent } : {}),
        ...(typeof subject === "string" ? { subject } : {}),
      }
    }),
  }
}

// ── The tool call an approval is about ──

/**
 * One parameter of the tool call being approved, for the card's generic view
 * (an MCP tool's arguments, say). `path` is where it sits in the input — one
 * name, or a nested object's name and then the field's — kept as names, so a
 * field literally called `a.b` is never mistaken for `b` inside `a`. A string
 * `value` is the text as the tool gets it, line breaks included, anything else
 * its JSON.
 */
export interface PermissionInputField {
  path: string[]
  value: string
  multiline: boolean
}

export interface ToolPreview {
  name: string
  canonical: ToolCanonical
  title: string | null
  command: string | null
  cwd: string | null
  /** Every changed file as one unified diff. */
  diff: string | null
  additions: number
  deletions: number
  /**
   * Every change it makes that has no diff to show — a delete, a move, a
   * file sent without its text — with its operation, shown beside the diff
   * of the others, so a destructive change never hides behind one that
   * renders.
   */
  fileOps: FileOperation[]
  /** The other files it touches, when there is no diff to show. */
  paths: string[]
  url: string | null
  query: string | null
  /** The input field by field, when nothing above applies. */
  inputFields: PermissionInputField[]
  /** The input as JSON, one click away beside the fields. */
  json: string | null
}

function asObject(value: unknown): ObjectLike | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as ObjectLike)
    : null
}

function pickString(record: ObjectLike | null, keys: string[]): string | null {
  if (!record) return null
  for (const key of keys) {
    const value = record[key]
    if (typeof value === "string" && value.trim().length > 0) {
      return showDirectionControls(value.trim())
    }
  }
  return null
}

function stringifyJson(value: unknown): string {
  try {
    return showDirectionControls(JSON.stringify(value, null, 2))
  } catch {
    return String(value ?? "")
  }
}

/** Past this many fields the generic view gives way to the JSON. */
const MAX_INPUT_FIELDS = 40
/** Nested objects listed field by field down to this depth. */
const MAX_INPUT_FIELD_DEPTH = 2

function collectInputFields(input: ObjectLike | null): PermissionInputField[] {
  if (!input) return []
  const out: PermissionInputField[] = []
  let overflow = false
  const visit = (obj: ObjectLike, prefix: string[], depth: number) => {
    for (const [name, value] of Object.entries(obj)) {
      if (value === undefined) continue
      if (out.length >= MAX_INPUT_FIELDS) {
        overflow = true
        return
      }
      const path = [...prefix, name]
      const nested = asObject(value)
      if (
        nested &&
        depth < MAX_INPUT_FIELD_DEPTH &&
        Object.keys(nested).length > 0
      ) {
        visit(nested, path, depth + 1)
        continue
      }
      const text =
        typeof value === "string"
          ? showDirectionControls(value)
          : stringifyJson(value)
      out.push({
        path,
        value: text,
        multiline: text.includes("\n") || text.length > 80,
      })
    }
  }
  visit(input, [], 0)
  return overflow ? [] : out
}

/** The command a shell call runs: one string as sent (a wrapping
 *  `bash -lc '…'` lifted off), or an argv joined. */
function shellCommand(input: ObjectLike | null): string | null {
  if (!input) return null
  for (const key of ["command", "cmd", "argv", "args"]) {
    const value = input[key]
    if (typeof value === "string" && value.trim().length > 0) {
      return liftShellWrapper(value.trim())
    }
    if (Array.isArray(value)) {
      const parts = value.filter(
        (part): part is string =>
          typeof part === "string" && part.trim().length > 0
      )
      if (parts.length > 0) return parts.join(" ")
    }
  }
  return null
}

/** `text` without its leading and trailing line breaks — and nothing else: a
 *  diff line's own trailing whitespace is part of the change. */
function trimNewlines(text: string): string {
  return text.replace(/^[\r\n]+|[\r\n]+$/g, "")
}

function compactDiffFromTexts(
  path: string,
  oldText: string,
  newText: string,
  contextLines = 2
): string | null {
  const oldLines = splitNormalizedLines(oldText)
  const newLines = splitNormalizedLines(newText)

  let prefix = 0
  while (
    prefix < oldLines.length &&
    prefix < newLines.length &&
    oldLines[prefix] === newLines[prefix]
  ) {
    prefix += 1
  }
  let suffix = 0
  while (
    suffix < oldLines.length - prefix &&
    suffix < newLines.length - prefix &&
    oldLines[oldLines.length - 1 - suffix] ===
      newLines[newLines.length - 1 - suffix]
  ) {
    suffix += 1
  }

  const removed = oldLines.slice(prefix, oldLines.length - suffix)
  const added = newLines.slice(prefix, newLines.length - suffix)
  if (removed.length === 0 && added.length === 0) return null

  const before = oldLines.slice(Math.max(0, prefix - contextLines), prefix)
  const after = oldLines.slice(
    oldLines.length - suffix,
    Math.min(oldLines.length, oldLines.length - suffix + contextLines)
  )
  const start = Math.max(1, 1 + prefix - before.length)
  const oldCount = before.length + removed.length + after.length
  const newCount = before.length + added.length + after.length

  return [
    `--- ${path}`,
    `+++ ${path}`,
    `@@ -${start},${oldCount} +${start},${newCount} @@`,
    ...before.map((line) => ` ${line}`),
    ...removed.map((line) => `-${line}`),
    ...added.map((line) => `+${line}`),
    ...after.map((line) => ` ${line}`),
  ].join("\n")
}

function changeDiff(change: FileChange): string | null {
  if (change.unified && change.unified.trim().length > 0) {
    return trimNewlines(change.unified)
  }
  if (change.hunks && change.hunks.length > 0) {
    const lines = [
      `--- ${change.from_path ?? change.path}`,
      `+++ ${change.path}`,
    ]
    for (const hunk of change.hunks) {
      const range = `-${hunk.old_start},${hunk.old_lines} +${hunk.new_start},${hunk.new_lines}`
      lines.push(`@@ ${range} @@`, ...hunk.lines)
    }
    return lines.join("\n")
  }
  if (change.old !== undefined || change.new !== undefined) {
    return compactDiffFromTexts(change.path, change.old ?? "", change.new ?? "")
  }
  return null
}

/** Files past this many are counted, not shown. */
const MAX_DIFF_FILES = 8

/** One change a card names by its operation instead of diffing it. */
export interface FileOperation {
  op: FileChange["op"]
  path: string
  /** Where a move takes the file from. */
  fromPath: string | null
}

function diffOfChanges(changes: readonly FileChange[]): string | null {
  const blocks: string[] = []
  let shown = 0
  let omitted = 0
  for (const change of changes) {
    const block = changeDiff(change)
    if (!block) continue
    if (shown >= MAX_DIFF_FILES) {
      omitted += 1
      continue
    }
    blocks.push(block)
    shown += 1
  }
  if (blocks.length === 0) return null
  if (omitted > 0) blocks.push(`# ... ${omitted} more files omitted`)
  return blocks.join("\n\n")
}

/**
 * What an approval's card shows of the tool call it is about, from that
 * call's transcript item; `null` when there is no such item (yet) or it
 * isn't a tool call. Its direction controls are written out.
 */
export function toolPreview(item: Item | null | undefined): ToolPreview | null {
  if (!item || item.type !== "tool_call") return null
  const input = asObject(item.input)
  const canonical = item.canonical
  const command =
    canonical === "shell" ||
    canonical === "background" ||
    item.kind === "execute"
      ? shellCommand(input)
      : null
  const cwd = pickString(input, ["cwd", "workdir", "working_directory"])

  const changes = item.changes ?? []
  const diff = diffOfChanges(changes)
  const stats = diff
    ? countUnifiedDiffLineChanges(diff)
    : { additions: 0, deletions: 0 }
  const fileOps: FileOperation[] = changes
    .filter((change) => change.path.length > 0 && changeDiff(change) === null)
    .map((change) => ({
      op: change.op,
      path: showDirectionControls(change.path),
      fromPath: shownText(change.from_path),
    }))
  const changed = new Set(changes.map((change) => change.path))
  const paths = diff
    ? []
    : (item.locations ?? [])
        .map((location) => location.path)
        .filter(
          (path, index, all) =>
            path.length > 0 && !changed.has(path) && all.indexOf(path) === index
        )
        .map(showDirectionControls)

  const url = canonical === "web_fetch" ? pickString(input, ["url"]) : null
  const query =
    canonical === "web_search" || canonical === "search"
      ? pickString(input, ["query", "pattern"])
      : null

  // A path-only change (listed in `fileOps`) still shows the call's
  // arguments: they may be the only place the new text is.
  const structured = Boolean(command || diff || url || query)
  const inputFields = structured ? [] : collectInputFields(input)
  const json =
    structured || item.input === undefined ? null : stringifyJson(item.input)

  return {
    name: item.name,
    canonical,
    title: shownText(item.title),
    command: shownText(command),
    cwd,
    diff: shownText(diff),
    additions: stats.additions,
    deletions: stats.deletions,
    fileOps,
    paths,
    url,
    query,
    inputFields,
    json,
  }
}

/** `toolCall` as the transcript's tool-call item, when it is one. */
export function toolCallItemOf(toolCall: unknown): Item | null {
  const call = asObject(toolCall)
  return call?.type === "tool_call" && typeof call.name === "string"
    ? (call as unknown as Item)
    : null
}

/** What a compact surface shows of the call an approval is about: a line
 *  to read, the command, or the size of the change. */
export interface ToolCallSummary {
  title: string | null
  command: string | null
  additions: number
  deletions: number
}

/**
 * The summary of a tool call handed over whole rather than through an open
 * request — the pet panel's session list and the assistant's activity rows
 * carry the call itself. The call is read as the transcript's tool-call item
 * ({@link toolPreview}); of anything else only a `title` is shown.
 */
export function toolCallSummary(toolCall: unknown): ToolCallSummary {
  const preview = toolPreview(toolCallItemOf(toolCall))
  return {
    title: preview?.title ?? pickString(asObject(toolCall), ["title"]),
    command: preview?.command ?? null,
    additions: preview?.additions ?? 0,
    deletions: preview?.deletions ?? 0,
  }
}

// ── Questions ──

/** A question request as the multiple-choice card takes a question set. */
export function questionStateOf(
  request: QuestionRequest
): PendingQuestionState {
  return {
    question_id: request.request_id,
    questions: request.questions,
    created_at: "",
  }
}

/**
 * The multiple-choice card's submission as an answer: skipped → `decline`;
 * otherwise every question's chosen labels, a typed "Other" among them.
 */
export function questionRequestAnswer(answer: QuestionAnswer): RequestAnswer {
  if (answer.declined) return declineAnswer()
  const answers: QuestionReply[] = answer.answers.map((a) => ({
    question_id: a.questionId,
    labels: a.labels,
  }))
  return { type: "answers", answers }
}

/** The free-text card's answer: the typed text for its one question. */
export function freeTextAnswer(
  request: QuestionRequest,
  text: string
): RequestAnswer {
  const [question] = request.questions
  return {
    type: "answers",
    answers: question ? [{ question_id: question.id, labels: [text] }] : [],
  }
}

// ── Forms ──

/** What a form's inputs hold while it is being filled in. */
export type FormDraftValue = string | boolean | string[]
export type FormDraft = Record<string, FormDraftValue>

/** Why a field's value can't be sent. */
export type FormFieldError =
  | "required"
  | "number"
  | "integer"
  | "tooSmall"
  | "tooLarge"
  | "tooShort"
  | "tooLong"
  | "tooFew"
  | "tooMany"

function twoDigits(value: number): string {
  return String(value).padStart(2, "0")
}

/** An instant as a `datetime-local` input holds it: local time without a zone,
 *  with seconds only when there are some. Empty for anything else. */
function localDateTime(instant: string): string {
  const date = new Date(instant)
  if (Number.isNaN(date.getTime())) return ""
  const seconds = date.getSeconds()
  return (
    toDateTimeLocalValue(date) + (seconds > 0 ? `:${twoDigits(seconds)}` : "")
  )
}

/** What a `datetime-local` input holds as the RFC 3339 timestamp a `date-time`
 *  field takes, with seconds and the local offset. Empty stays empty. */
function zonedDateTime(local: string): string {
  const date = new Date(local)
  if (Number.isNaN(date.getTime())) return ""
  const east = -date.getTimezoneOffset()
  const minutes = Math.round(Math.abs(east))
  return (
    `${toDateTimeLocalValue(date)}:${twoDigits(date.getSeconds())}` +
    `${east < 0 ? "-" : "+"}${twoDigits(Math.floor(minutes / 60))}` +
    `:${twoDigits(minutes % 60)}`
  )
}

/** The draft a form opens with: each field's default, else empty. */
export function formDraftOf(fields: readonly FormField[]): FormDraft {
  const draft: FormDraft = {}
  for (const field of fields) {
    switch (field.type) {
      case "text":
        draft[field.key] =
          field.format === "date-time"
            ? localDateTime(field.default ?? "")
            : (field.default ?? "")
        break
      case "number":
        draft[field.key] =
          field.default !== undefined ? String(field.default) : ""
        break
      case "boolean":
        draft[field.key] = field.default ?? false
        break
      case "choice":
        draft[field.key] = field.default ?? ""
        break
      case "choices":
        draft[field.key] = field.default ?? []
        break
    }
  }
  return draft
}

function fieldValue(
  field: FormField,
  raw: FormDraftValue | undefined
): { value?: unknown; error?: FormFieldError } {
  switch (field.type) {
    case "text": {
      const typed = typeof raw === "string" ? raw : ""
      const text = field.format === "date-time" ? zonedDateTime(typed) : typed
      if (text.length === 0) return field.required ? { error: "required" } : {}
      if (field.min_length !== undefined && text.length < field.min_length) {
        return { error: "tooShort" }
      }
      if (field.max_length !== undefined && text.length > field.max_length) {
        return { error: "tooLong" }
      }
      return { value: text }
    }
    case "number": {
      const text = typeof raw === "string" ? raw.trim() : ""
      if (text.length === 0) return field.required ? { error: "required" } : {}
      const value = Number(text)
      if (!Number.isFinite(value)) return { error: "number" }
      if (field.integer && !Number.isInteger(value)) return { error: "integer" }
      if (field.minimum !== undefined && value < field.minimum) {
        return { error: "tooSmall" }
      }
      if (field.maximum !== undefined && value > field.maximum) {
        return { error: "tooLarge" }
      }
      return { value }
    }
    case "boolean":
      return { value: raw === true }
    case "choice": {
      const value = typeof raw === "string" ? raw : ""
      if (value.length === 0) return field.required ? { error: "required" } : {}
      return { value }
    }
    case "choices": {
      const values = (Array.isArray(raw) ? raw : []).filter(
        (value) => value.length > 0
      )
      // Left empty, an optional field is left out — its `min_items` bounds
      // an answer, not the lack of one.
      if (values.length === 0) {
        return field.required ? { error: "required" } : {}
      }
      if (field.min_items !== undefined && values.length < field.min_items) {
        return { error: "tooFew" }
      }
      if (field.max_items !== undefined && values.length > field.max_items) {
        return { error: "tooMany" }
      }
      return { value: values }
    }
  }
}

/**
 * A filled-in form as its answer, or what keeps it from going: the error of
 * each field that has one. An empty optional field is left out of the values.
 */
export function formAnswer(
  fields: readonly FormField[],
  draft: FormDraft
):
  | { answer: RequestAnswer; errors: null }
  | { answer: null; errors: Record<string, FormFieldError> } {
  const values: Record<string, unknown> = {}
  const errors: Record<string, FormFieldError> = {}
  for (const field of fields) {
    const result = fieldValue(field, draft[field.key])
    if (result.error) errors[field.key] = result.error
    else if (result.value !== undefined) values[field.key] = result.value
  }
  if (Object.keys(errors).length > 0) return { answer: null, errors }
  return { answer: { type: "form", values }, errors: null }
}

// ── Answers ──

export function optionAnswer(
  optionId: string,
  feedback?: string
): RequestAnswer {
  const text = feedback?.trim()
  return text
    ? { type: "option", option_id: optionId, feedback: text }
    : { type: "option", option_id: optionId }
}

export function declineAnswer(feedback?: string): RequestAnswer {
  const text = feedback?.trim()
  return text ? { type: "decline", feedback: text } : { type: "decline" }
}

/** A URL card's "Done": the user did what the page asked. */
export function acceptAnswer(): RequestAnswer {
  return { type: "accept" }
}
