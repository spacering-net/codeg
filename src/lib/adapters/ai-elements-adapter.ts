/**
 * Transcript items → the parts the message components render.
 *
 * The input is the store's per-turn view of the transcript (`TimelineTurnView`:
 * a logical turn and every item in it, children included). Which row a tool
 * call gets is decided by its `canonical` family (Rust computes it, see
 * `@/lib/tool-call-normalization`), never by its native name, the agent's
 * private metadata or the text around it. The output types are the ones the
 * part renderers have always taken (`AdaptedMessage`, `AdaptedContentPart`).
 */

import type {
  AgentExecutionStats,
  AgentToolCall,
  AgentTranscriptEntry,
  ImageData,
  MessageRole,
  PlanEntryInfo,
  ToolCallStatus,
  TurnUsage,
} from "@/lib/types"
import {
  itemRenderKind,
  parseAgentInstanceId,
  type FileChange,
  type Item,
  type ItemId,
  type ItemImage,
  type ItemStatus,
  type MoveMethod,
  type MoveReason,
  type NoticeBody,
  type NoticeCode,
  type OutReason,
  type SubagentProgress,
  type ToolApproval as ItemToolApproval,
  type ToolCanonical,
  type ToolKind,
  type ToolLocation,
} from "@/lib/agent-contract"
import type { ReplyStats } from "@/lib/api/reply-stats"
import type {
  ComingSwitch,
  TimelineTurnView,
} from "@/stores/conversation-runtime/shape"
import {
  codegOperation,
  isAgentTool,
  normalizeToolName,
  toolCallFamily,
  toolInputText,
  toolRenderName,
} from "@/lib/tool-call-normalization"
import { isCodexGrepNoMatchEnvelope } from "@/lib/codex-command-action"
import { isGrepNoMatchCommandResult } from "@/lib/grep-no-match"
import { isBackgroundTaskToolCall } from "@/lib/background-task"
import { COMPACTION_SUMMARY_META_KEY } from "@/lib/context-compaction"
import { isUnsettledToolCall } from "@/lib/tool-call-lifecycle"
import { feedbackCheckHasContent } from "@/lib/feedback-check"
import { extractPlanMarkdown, planEntriesForToolCall } from "@/lib/plan-parse"
import {
  tokenizeReferenceLinks,
  unescapeReferenceLabel,
  unwrapReferenceDestination,
} from "@/lib/reference-link"
import { imageCardLabel, imageCardText } from "@/lib/image-tool-label"
import {
  readPageHandoffBlock,
  type PageHandoffBlock,
} from "@/lib/browser/page-handoff-block"
import { CODE_MODE_CALLS_META_KEY } from "@/lib/activity/code-mode"
import { ownContentOf } from "@/lib/adapters/relay-messages"
import {
  isAgentDelivery,
  joinsReply,
  parseAgentMessages,
  type AgentMessage,
} from "@/lib/agent-messages"
import { isHandoffText } from "@/lib/handoff-text"
// The composer's own serialization of a reference badge, so a badge rebuilt
// here is the same inline token the transcript already knows how to parse —
// including the escaping, which decides whether a label containing `]` or `)`
// survives the round trip.
import { referenceToMarkdown } from "@/components/chat/composer/reference-text"
import {
  embeddedReferenceUriFor,
  refOfEmbeddedReferenceUri,
} from "@/components/chat/composer/reference-uri"

/**
 * Adapted content part types for AI SDK Elements components
 */
export type ToolCallState =
  | "input-streaming"
  | "input-available"
  | "output-available"
  | "output-error"

export type AdaptedToolCallPart = {
  type: "tool-call"
  /** The item id. */
  toolCallId: string
  /**
   * The row the call draws (`toolRenderName`): its family, narrowed where the
   * family has several rows. What the row components dispatch on.
   */
  toolName: string
  /** The tool's native name (`Bash`, `exec_command`, `mcp__srv__tool`), for
   *  a row that shows the name as the agent spelled it. */
  nativeName?: string | null
  /** The family the call renders as (`ToolCall.canonical`). Absent on a part
   *  built without an item; `familyOfRenderName(toolName)` stands in. */
  canonical?: ToolCanonical
  /** The ACP tool kind, when the agent gave one. */
  kind?: ToolKind
  displayTitle?: string | null
  input: string | null
  state: ToolCallState
  output?: string | null
  errorText?: string
  agentStats?: AgentExecutionStats | null
  /**
   * The item status in the ACP vocabulary the lifecycle predicates read
   * (`pending` / `in_progress` / `completed` / `failed`; a cancelled call
   * reads `failed`). Consumed via `isUnsettledToolCall`.
   */
  toolStatus?: string | null
  /** The item status as the transcript has it, `cancelled` included. */
  itemStatus?: ItemStatus
  /**
   * Codeg's own metadata for the call, projected from the transcript's
   * structure — never an agent's: `codeg.delegation` from the call's
   * `delegation` item, `codeg.codeModeCalls` from a script's child calls,
   * `contextCompaction` / `codeg.compactionSummary` for a compaction.
   */
  meta?: Record<string, unknown> | null
  /**
   * The child's mixed timeline, built from the items nested under the call
   * (a sub-agent's text, thinking and tool calls in transcript order). Its
   * `tool_call` markers index into `agentStats.tool_calls`.
   */
  agentTranscript?: AgentTranscriptEntry[] | null
  /**
   * A sub-agent's own steps as parts, by the same index as
   * `agentStats.tool_calls`: each call adapted as a call of the turn is (its
   * id, its real lifecycle state, its edits, approval, exit code and the
   * notices raised under it). Absent on a part built without items.
   */
  agentChildParts?: AdaptedContentPart[][] | null
  /** How far a running sub-agent is (`subagent.progress`). */
  agentProgress?: SubagentProgress | null
  /** The command's exit code (`ToolCall.exit_code`). */
  exitCode?: number | null
  /** The files the call changes (`ToolCall.changes`). */
  changes?: FileChange[] | null
  /** The places the call touches (`ToolCall.locations`). */
  locations?: ToolLocation[] | null
  /** How its latest approval was answered (`ToolCall.approval`). */
  approval?: ItemToolApproval | null
  /** The background task the call left running (a `background_task` item
   *  naming it as its `tool_call`). */
  backgroundTaskId?: string | null
  /** The snapshot left the call's payload out; `expandItems` loads it. */
  trimmed?: boolean
}

/**
 * Inline rendering of an image an agent produced or a tool returned. One image
 * per part.
 *
 * `status` lets the renderer distinguish "still generating" from "the call
 * failed without producing an image" when `image` is null. `null` means the
 * source didn't carry status — such parts always have an image.
 */
export type AdaptedGeneratedImagePart = {
  type: "generated-image"
  revisedPrompt: string | null
  /** `null` while the agent has started the image but sent none yet. */
  image: UserImageDisplay | null
  status: ToolCallStatus | null
  /** Unset for image generation; otherwise the tool or page name. */
  label?: string | null
  /** Text an ordinary tool returned next to its image. */
  outputText?: string | null
}

export type AdaptedGoalRunPart = {
  type: "goal-run"
  start: AdaptedToolCallPart
  end: AdaptedToolCallPart | null
  items: AdaptedContentPart[]
  isRunning: boolean
}

/**
 * A plan / todo checklist, drawn as the timeline's plan row instead of a
 * generic tool call: a `todo` item, or a `todo` tool call whose input parses
 * into entries. `isStreaming` is set while it is still being written.
 */
export type AdaptedPlanPart = {
  type: "plan"
  entries: PlanEntryInfo[]
  isStreaming: boolean
}

/**
 * A `plan` item — the markdown plan an agent proposes — rendered as a
 * dedicated card through the normal markdown pipeline.
 */
export type AdaptedProposedPlanPart = {
  type: "proposed-plan"
  markdown: string
  isStreaming: boolean
}

export type AdaptedContentPart =
  | { type: "text"; text: string }
  | AdaptedToolCallPart
  | {
      type: "tool-result"
      toolCallId: string
      output: string | null
      errorText?: string
      state: "output-available" | "output-error"
    }
  | { type: "reasoning"; content: string; isStreaming: boolean }
  /**
   * A run of consecutive `get_delegation_status` poll cards, merged into one
   * card. When a delegated task runs longer than the 60s status-wait cap, the
   * agent re-polls repeatedly; rather than stack N near-identical cards, the
   * renderer collapses the run and (grouping by `task_id`) shows the latest
   * poll per task — so parallel waits surface as one row each. Non-consecutive
   * polls are NOT merged (text / other tools break the run).
   */
  | {
      type: "delegation-status-group"
      polls: AdaptedToolCallPart[]
    }
  /**
   * A run of consecutive background-task polls (a `background` call that
   * polls a task), merged into one card. The agent re-polls the same
   * `task_id` until it settles; rather than stack N near-identical cards, the
   * renderer collapses the run and (grouping by `task_id`) shows the latest
   * poll per task. See `@/lib/background-task`.
   */
  | {
      type: "background-task-group"
      polls: AdaptedToolCallPart[]
    }
  | AdaptedGoalRunPart
  | AdaptedGeneratedImagePart
  | AdaptedPlanPart
  | AdaptedProposedPlanPart
  /**
   * The turn FAILED, in the agent's own words (an `error` item) — drawn as
   * one muted line closing the round, never as a reply.
   */
  | { type: "turn-error"; message: string }
  | AdaptedNoticePart
  | AdaptedSegmentBoundaryPart
  /** Codeg asked the agent to go on after a usage limit, on another source or
   *  once it had reset (`relay-messages.ts`): a divider, not something the
   *  user wrote. */
  | { type: "continuation" }
  | AdaptedAgentMessagesPart

/** What other agents said to this one, or the user's answer to its question:
 *  in the user's role in the transcript, and no message the user wrote. */
export interface AdaptedAgentMessagesPart {
  type: "agent-messages"
  /** The delivery that brought them. */
  deliveryId: string | null
  /** In the order they were sent. */
  messages: AgentMessage[]
}

/**
 * A notice the transcript carries: one of Codeg's own (`code`, which the
 * renderer words from `params`) or the agent's (`text` as is). A top-level
 * notice is a line of its own; one under a tool call (an MCP server's sign-in
 * link) follows the call's card.
 */
export interface AdaptedNoticePart {
  type: "notice"
  severity: NoticeBody["severity"]
  text: string
  detail: string | null
  /** Absent, or `other`: `text` is what shows. */
  code: NoticeCode | null
  params: Readonly<Record<string, string>> | null
  /** The item it was read from. */
  itemId?: string
}

/** Where the conversation went on with another source, or in another session;
 *  the renderer words it. */
export interface AdaptedSegmentBoundaryPart {
  type: "segment-boundary"
  fromInstance: string
  toInstance: string
  /** `null`: it is about to, and what goes along isn't known yet. */
  method: MoveMethod | null
  reason: MoveReason
  /** What was the matter with the one before; `null`: nothing, or untold. */
  because: OutReason | null
  /** The allowance that ran out: a usage window's id. */
  window: string | null
  /** The model it goes on with, when that is another one. */
  model: string | null
}

export interface UserResourceDisplay {
  name: string
  uri: string
  mime_type?: string | null
}

export interface UserImageDisplay {
  name: string
  data: string
  mime_type: string
  uri?: string | null
}

const BLOCKED_RESOURCE_MENTION_RE = /@([^\s@]+)\s*\[blocked[^\]]*\]/gi

/**
 * Adapted message format for AI SDK Elements
 */
export interface AdaptedMessage {
  id: string
  role: MessageRole
  content: AdaptedContentPart[]
  userResources?: UserResourceDisplay[]
  userImages?: UserImageDisplay[]
  timestamp: string
  usage?: TurnUsage | null
  duration_ms?: number | null
  model?: string | null
  /** Every model that gave the reply, when more than one did. */
  models?: string[]
  /** Wall-clock completion time as ISO string. */
  completed_at?: string | null
  /** The message's tool calls whose payload the snapshot left out. */
  trimmedItemIds?: ItemId[]
  /** A user message's dispatch (`UserMessageBody.op_id`): the id Codeg sent
   *  the prompt or steer under, which its extension marks are kept by. The
   *  message's own `id` (the item) is what a rewind names. */
  opId?: string
}

export interface AdapterMessageText {
  attachedResources: string
  toolCallFailed: string
  /** The composer's name for something the built-in browser handed over
   *  (`usePageHandoffName`): an agent's record of the message keeps the block
   *  and not the badge, so this is how a message read back from it names the
   *  badge the way it was named when it was sent. */
  pageHandoffName: (handoff: PageHandoffBlock) => string
}

/** Everything the adapter takes besides the turn. */
export interface AdaptContext {
  text: AdapterMessageText
  /** Items whose payload the snapshot left out (`ClientTranscript.trimmed`). */
  trimmed?: ReadonlySet<ItemId>
  /** What the finished replies cost, by an item of each (`useReplyStats`). */
  replyStats?: ReadonlyMap<ItemId, ReplyStats>
}

function asRecord(value: unknown): Record<string, unknown> | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    return null
  }
  return value as Record<string, unknown>
}

function sanitizeMentionName(raw: string): string {
  return raw.replace(/[),.;:!?]+$/g, "")
}

// Tidy the prose AFTER resources were lifted/removed, WITHOUT mutating a
// `file://` link kept inline (the COPY case). Collapsing internal `[ \t]{2,}`
// runs would rewrite a path that legitimately contains consecutive spaces
// (e.g. `a  b.ts`) and break the inline badge's target, so only newline-adjacent
// whitespace is normalized — a kept link never contains a newline
// (`referenceToMarkdown` strips them), so these can't touch it. Stray double
// spaces a removed `@`-mention may leave behind collapse harmlessly at render.
function normalizeResourceText(text: string): string {
  return text.replace(/\s+\n/g, "\n").replace(/\n\s+/g, "\n").trim()
}

function fileNameFromUri(uri: string): string {
  try {
    const url = new URL(uri)
    const segment = url.pathname.split("/").pop() || ""
    return decodeURIComponent(segment) || uri
  } catch {
    return uri
  }
}

function addResource(
  resources: UserResourceDisplay[],
  resource: UserResourceDisplay
) {
  if (
    resources.some(
      (item) => item.name === resource.name && item.uri === resource.uri
    )
  ) {
    return
  }
  resources.push(resource)
}

function addImage(images: UserImageDisplay[], image: UserImageDisplay) {
  const key = `${image.mime_type}:${image.data.length}:${image.data.slice(0, 64)}`
  if (
    images.some(
      (item) =>
        `${item.mime_type}:${item.data.length}:${item.data.slice(0, 64)}` ===
        key
    )
  ) {
    return
  }
  images.push(image)
}

// A `<…>` span (an autolink, a typed bare uri, or a tag). A genuine blocked
// marker is plain `@name [blocked: …]` prose, never angle-wrapped, so the
// blocked-mention pass skips these spans rather than mangle a uri/tag that
// coincidentally contains the `[blocked]` sentinel.
const ANGLE_SPAN_RE = /<[^<>]*>/g

/** Run the blocked-`@mention` removal over a stretch of non-angle-wrapped prose,
 *  lifting each `@name [blocked: …]` marker the backend injected to the row. */
function liftBlockedMentions(
  prose: string,
  resources: UserResourceDisplay[]
): string {
  return prose.replace(
    BLOCKED_RESOURCE_MENTION_RE,
    (_match: string, mention: string) => {
      const name = sanitizeMentionName(mention)
      if (name.length > 0) {
        addResource(resources, { name, uri: name, mime_type: null })
      }
      return ""
    }
  )
}

/** Apply the blocked-`@mention` rule to a run of PLAIN PROSE (never the inside of
 *  a Markdown link — the caller has already split those out). `<…>` spans within
 *  the prose are kept verbatim so a typed uri/tag can't be corrupted. */
function stripBlockedMentions(
  segment: string,
  resources: UserResourceDisplay[]
): string {
  let out = ""
  let cursor = 0
  for (const m of segment.matchAll(ANGLE_SPAN_RE)) {
    const start = m.index ?? cursor
    out += liftBlockedMentions(segment.slice(cursor, start), resources)
    out += m[0]
    cursor = start + m[0].length
  }
  out += liftBlockedMentions(segment.slice(cursor), resources)
  return out
}

/** Apply the per-scheme rule to ONE Markdown link, mutating `resources`. Returns
 *  the text to keep in place of the link: the original `match` for an inline-kept
 *  ref (file / codeg / non-resource link), or "" for a moved-out `@mention`. */
function handleMarkdownLink(
  match: string,
  label: string,
  uri: string,
  resources: UserResourceDisplay[]
): string {
  const normalizedLabel = label.trim()
  // Unwrap a CommonMark angle-bracket destination (`<uri>`) — and decode the
  // `\`/`<`/`>` escapes it carries — so scheme tests and the stored chip uri see
  // the real path, not `file:///C:\\dir`. `match` (returned for inline-kept
  // refs) keeps the original bracketed form untouched.
  const normalizedUri = unwrapReferenceDestination(uri)
  // A `codeg://` reference (session / commit / agent) renders as an inline badge
  // in the transcript (markdown-link → ReferenceBadge); never lift it to the
  // bottom resource-chip row. The guard mirrors markdown-link's interception
  // (`href.startsWith("codeg:")`): an unrecognized codeg path is parsed back to
  // null there and degrades to a plain inline link — still in-flow, never a chip.
  // (The `@`-prefixed agent link `[@label](codeg://agent/…)` would otherwise be
  // caught by `hasMentionLabel` below.)
  if (normalizedUri.toLowerCase().startsWith("codeg:")) {
    // A `codeg://embedded/…` ref is a path-less pasted attachment — still an
    // attached file, so it is COPIED to the row too (kept inline as its inert
    // badge). Other codeg refs are not attachments: inline only.
    if (normalizedUri.toLowerCase().startsWith("codeg://embedded/")) {
      // One whose uri carries the ref of the block behind it — a page the
      // built-in browser handed over — is listed by that ref, as the page it
      // came from: the badge in the prose already says what it is, and this is
      // the chip the same message gets when it is read back from the agent's
      // record, which knows the block and not the badge.
      const ref = refOfEmbeddedReferenceUri(normalizedUri)
      addResource(
        resources,
        ref
          ? embeddedChip(ref)
          : {
              name: unescapeReferenceLabel(normalizedLabel) || "attachment",
              uri: normalizedUri,
              mime_type: null,
            }
      )
    }
    return match
  }
  const hasMentionLabel = normalizedLabel.startsWith("@")
  const isFileUri = normalizedUri.toLowerCase().startsWith("file://")
  if (!hasMentionLabel && !isFileUri) {
    return match
  }

  // `referenceToMarkdown` backslash-escapes label punctuation, so unescape it for
  // the chip name. A real file takes precedence: its label is the filename, which
  // can legitimately start with `@` (a scoped-package path like
  // `node_modules/@scope`) or end in `)`/`.`, so it is used verbatim — never run
  // through the mention trimming. Only a NON-file `@`-mention gets its `@`
  // stripped and trailing sentence punctuation trimmed.
  const name = isFileUri
    ? unescapeReferenceLabel(normalizedLabel) || fileNameFromUri(normalizedUri)
    : sanitizeMentionName(unescapeReferenceLabel(normalizedLabel.slice(1))) ||
      fileNameFromUri(normalizedUri)
  addResource(resources, { name, uri: normalizedUri, mime_type: null })
  // A real `file://` attachment is COPIED, not moved: it stays inline in the
  // prose (so markdown-link renders it as an inline file badge at the position
  // the sender typed it) AND is listed in the attachment row below the message
  // (the original grey-chip style). A bare blocked `@mention` link carries no
  // openable uri, so there is no inline badge to keep — it is still lifted out
  // (moved) to the row only.
  return isFileUri ? match : ""
}

/**
 * An embedded context block as it comes back out of an agent's own record of
 * the prompt: `\n<context ref="URI">\n…\n</context>`, which is what the ACP
 * adapter writes for a `resource` block the composer sent (page content from
 * the built-in browser's "send to chat", a pasted file with no path on disk).
 *
 * The composer never shows that text to the person who wrote it — an embedded
 * attachment is a badge in the prose and a chip under the bubble — so a turn
 * that read as one line while it was being sent came back, once the history
 * was re-read from the agent, as a screenful of page dump with a "show more"
 * under it. Same message, two renderings, and the unreadable one is the one
 * that lasts.
 *
 * `[^"\n]*` for the ref and a lazy body ending at a line-leading `</context>`:
 * a block is one attachment, and a page that contains the closing tag inside
 * its own content would otherwise swallow everything after it. The body also
 * refuses to cross another opener, so an unclosed `<context ref="…">` somebody
 * typed cannot reach forward to a real block's closer and take the prose in
 * between with it. `\r?` because nothing between the composer and here
 * promises to have left the line endings alone, and a block that fails to
 * match is a wall of text on screen. The body is captured after the ref: a
 * block the built-in browser wrote says in it what was handed over.
 */
const EMBEDDED_CONTEXT_RE =
  /(?:\r?\n)*<context ref="([^"\r\n]*)">\r?\n((?:(?!<context ref=")[\s\S])*?)\r?\n<\/context>/g

/** A ``` fence opener, at the start of a line and indented like CommonMark
 *  allows. */
const FENCE_RE = /^ {0,3}(?:```|~~~)/gm

/**
 * Whether `index` falls inside a fenced code block.
 *
 * Counted, not parsed: the only question is whether an opener above it is
 * still unclosed. It exists for the person who pastes one of these blocks into
 * a message to ask about it — their own words, inside their own fence, must
 * not be lifted out of their message as an attachment.
 */
function insideFence(text: string, index: number): boolean {
  let fences = 0
  FENCE_RE.lastIndex = 0
  for (const match of text.matchAll(FENCE_RE)) {
    if ((match.index ?? 0) >= index) break
    fences += 1
  }
  return fences % 2 === 1
}

/**
 * What the composer's badge said, recovered from the block itself.
 *
 * A block the built-in browser wrote says what was handed over: a picked
 * element by the very label its badge had, a screenshot or a page's console
 * lines by kind — and the badge for a kind was the composer's name for it, in
 * the app's own language, which is why that name is asked for rather than read.
 * A message re-read from history names its attachment the way it did while it
 * was being written.
 *
 * A block that has never been near the browser (a pasted file with no path on
 * disk) is named by its ref, which for that is its file name.
 */
function embeddedContextName(
  ref: string,
  body: string,
  nameHandoff: AdapterMessageText["pageHandoffName"]
): string {
  const handoff = readPageHandoffBlock(body)
  return handoff ? nameHandoff(handoff) : embeddedRefName(ref)
}

/** Whatever of a ref a person would recognise on a chip: the site and path for
 *  a web address, the file name for anything else. */
function embeddedRefName(uri: string): string {
  try {
    const url = new URL(uri)
    if (url.protocol === "http:" || url.protocol === "https:") {
      const path = url.pathname === "/" ? "" : url.pathname
      return `${url.host}${path}${url.search}`
    }
    // Everything else names a file. `file:///dir/report.pdf` carries it in the
    // path; the composer's own `clipboard://report.pdf-<uuid>` (a pasted file
    // with no path on disk) has no path at all and carries it as the host,
    // percent-encoded — which is why both are decoded rather than shown raw.
    const segment = url.pathname.split("/").filter(Boolean).pop() ?? ""
    const name = decodeURIComponent(segment || url.host)
    if (name) return name
  } catch {
    /* not a uri at all; the fallback handles it */
  }
  return uri
}

/**
 * The chip an embedded attachment is listed under below the message.
 *
 * For a web page, its site — the badge in the prose already says what was
 * taken from it, and the chip says where from, so it carries the host alone
 * (an address's path and query run long and say little at a glance). Keyed by
 * the site's display uri ({@link embeddedReferenceUriFor}), not by any one
 * badge: the badge and the block it stands for land on one chip, and so does
 * everything taken from one site. Anything else is named after its ref.
 */
function embeddedChip(ref: string): UserResourceDisplay {
  const site = webSiteOf(ref)
  return site
    ? {
        name: site.host,
        uri: embeddedReferenceUriFor(site.origin),
        mime_type: null,
      }
    : {
        name: embeddedRefName(ref),
        uri: embeddedReferenceUriFor(ref),
        mime_type: null,
      }
}

/** The host (with its port) and origin of an http(s) address, or null. */
function webSiteOf(uri: string): { host: string; origin: string } | null {
  try {
    const url = new URL(uri)
    if (url.protocol !== "http:" && url.protocol !== "https:") return null
    return url.host ? { host: url.host, origin: url.origin } : null
  } catch {
    return null
  }
}

/**
 * The badge the composer showed in place of an embedded attachment, written
 * back as the inline token the transcript parses into one.
 *
 * Its uri is the same `codeg://embedded/…` shape the composer mints for one
 * (`buildEmbeddedReferenceUri`), carrying the ref the way the composer's own
 * badge for a page does, so the transcript renders the rebuilt badge through
 * exactly the same branch: an inert file badge, never a link to anywhere.
 */
function embeddedBadge(name: string, ref: string): string {
  return referenceToMarkdown({
    refType: "file",
    id: name,
    label: name,
    uri: embeddedReferenceUriFor(ref),
    meta: { fileKind: "file" },
  })
}

/** Lift each embedded context block out of the prose and onto the chip row,
 *  the way the composer showed it when the message was written. */
function liftEmbeddedContext(
  text: string,
  resources: UserResourceDisplay[]
): string {
  return text.replace(
    EMBEDDED_CONTEXT_RE,
    (match: string, ref: string, _body: string, offset: number) => {
      const uri = ref.trim()
      // A block naming nothing leaves nothing to put on a chip, and dropping
      // it would be deleting content with no trace of it anywhere. Left in
      // place — as is one inside a code fence, which is a person quoting the
      // shape rather than an agent reporting a prompt.
      if (!uri || insideFence(text, offset)) return match
      addResource(resources, embeddedChip(uri))
      return ""
    }
  )
}

/**
 * Every embedded attachment in one user turn: for each ref its blocks name,
 * the names of those blocks, in the order they come.
 *
 * One `resource` block reaches an agent's own record of the prompt as TWO
 * pieces — the ACP adapter writes the bare uri where the badge was and appends
 * the block at the end of the message — so the two have to be read together:
 * on its own, that uri is indistinguishable from a link the person typed. Both
 * pieces keep the order the blocks were sent in, which is what lets two things
 * taken from one page (a screenshot and an element) keep a name each instead of
 * both being named after the first.
 */
function embeddedAttachmentNames(
  parts: AdaptedContentPart[],
  nameHandoff: AdapterMessageText["pageHandoffName"]
): Map<string, string[]> {
  const found = new Map<string, string[]>()
  for (const part of parts) {
    if (part.type !== "text") continue
    EMBEDDED_CONTEXT_RE.lastIndex = 0
    for (const match of part.text.matchAll(EMBEDDED_CONTEXT_RE)) {
      const ref = (match[1] ?? "").trim()
      if (!ref || insideFence(part.text, match.index ?? 0)) continue
      const names = found.get(ref) ?? []
      names.push(embeddedContextName(ref, match[2] ?? "", nameHandoff))
      found.set(ref, names)
    }
  }
  return found
}

/**
 * The same stand-in, in the shape codex-acp writes it: ONE text input holding
 * the bare uri and then the block on the next line. Codex joins a prompt's text
 * inputs with nothing between them, so the uri ends whatever came before it —
 * `what is thishttps://a.test/`, with `<context ref="https://a.test/">` on the
 * line below. Taken off the end of that text, it is the badge again.
 */
function detachGluedStandIns(
  text: string,
  nameHandoff: AdapterMessageText["pageHandoffName"]
): { text: string; badges: string[] } {
  const badges: string[] = []
  let out = ""
  let cursor = 0
  EMBEDDED_CONTEXT_RE.lastIndex = 0
  for (const match of text.matchAll(EMBEDDED_CONTEXT_RE)) {
    const start = match.index ?? 0
    const ref = (match[1] ?? "").trim()
    let before = text.slice(cursor, start)
    if (ref && before.endsWith(ref) && !insideFence(text, start)) {
      before = before.slice(0, before.length - ref.length)
      const name = embeddedContextName(ref, match[2] ?? "", nameHandoff)
      badges.push(embeddedBadge(name, ref))
    }
    out += before + match[0]
    cursor = start + match[0].length
  }
  return { text: out + text.slice(cursor), badges }
}

export function extractUserResourcesFromText(text: string): {
  text: string
  resources: UserResourceDisplay[]
} {
  const resources: UserResourceDisplay[] = []
  // Before anything else: the block is page content, and the `[…](…)` and
  // `@name` shapes inside it are the page's, not the sender's. Tokenizing
  // first would let a link a page happens to contain become a chip of its own.
  const prose = liftEmbeddedContext(text, resources)
  // Tokenize into alternating [prose, link, prose, link, …] so the
  // blocked-mention pass only ever touches PLAIN PROSE — never the inside of a
  // kept Markdown file link, whose label/uri could otherwise coincidentally
  // contain an `@…[blocked…]` pattern and be mutated before extraction. The link
  // segments are handled verbatim by `handleMarkdownLink`.
  let out = ""
  for (const token of tokenizeReferenceLinks(prose)) {
    out +=
      token.type === "link"
        ? handleMarkdownLink(
            token.raw,
            token.label,
            token.destination,
            resources
          )
        : stripBlockedMentions(token.value, resources)
  }

  return {
    text: normalizeResourceText(out),
    resources,
  }
}

function splitUserTextAndResources(
  parts: AdaptedContentPart[],
  text: AdapterMessageText
): {
  parts: AdaptedContentPart[]
  resources: UserResourceDisplay[]
} {
  const resources: UserResourceDisplay[] = []
  const nextParts: AdaptedContentPart[] = []
  const attachments = embeddedAttachmentNames(parts, text.pageHandoffName)
  const badges: string[] = []

  for (const part of parts) {
    if (part.type !== "text") {
      nextParts.push(part)
      continue
    }
    // A part that is nothing but the ref of a block this turn carries is the
    // stand-in the ACP adapter wrote for the badge. Held back rather than kept
    // in place: a bare address sitting in the prose reads as something the
    // person typed, and it is the one piece of the message they never wrote.
    // Each stand-in takes the next name its ref has; once they are all taken,
    // a part that reads the same is an address the person did type.
    const ref = part.text.trim()
    const name = attachments.get(ref)?.shift()
    let source: string
    if (name) {
      source = embeddedBadge(name, ref)
    } else {
      const glued = detachGluedStandIns(part.text, text.pageHandoffName)
      badges.push(...glued.badges)
      source = glued.text
    }
    const extracted = extractUserResourcesFromText(source)
    if (extracted.resources.length > 0) {
      // Through `addResource`, not a splice: one attachment reaches the row
      // from two parts (the badge's stand-in and the block itself), and the
      // composer showed one chip for it.
      for (const resource of extracted.resources)
        addResource(resources, resource)
      if (extracted.text.length === 0) continue
      if (name) badges.push(extracted.text)
      else nextParts.push({ type: "text", text: extracted.text })
    } else {
      nextParts.push(
        source === part.text ? part : { type: "text", text: extracted.text }
      )
    }
  }

  // The badges go in FRONT of the prose, and on the same line as it.
  //
  // Not because the record says so — it cannot. Whatever the person did, the
  // composer appends an embedded attachment's block after everything they
  // typed (`message-input`'s `buildDraft`), so the stand-in's position in the
  // message is an artifact of sending and says nothing about where the badge
  // stood. What does say something is how these messages come about: the page
  // is picked in the browser, which puts the badge in an empty composer, and
  // the question is typed after it. So that is where it is put back.
  if (badges.length > 0) {
    const first = nextParts.findIndex((part) => part.type === "text")
    const prose = first >= 0 ? nextParts[first] : null
    const line = badges.join(" ")
    // A handoff has no line of its own to put them on: its card is drawn from
    // the start of its text.
    if (prose && prose.type === "text" && !isHandoffText(prose.text)) {
      nextParts[first] = { type: "text", text: `${line} ${prose.text}` }
    } else {
      nextParts.unshift({ type: "text", text: line })
    }
  }

  if (nextParts.length === 0 && resources.length > 0) {
    nextParts.push({ type: "text", text: text.attachedResources })
  }

  return { parts: nextParts, resources }
}

function deriveImageNameFromImageData(img: {
  data: string
  mime_type: string
  uri?: string | null
}): string {
  if (img.uri && img.uri.trim().length > 0) {
    return fileNameFromUri(img.uri)
  }
  const ext = img.mime_type.split("/")[1]?.split("+")[0] ?? "image"
  return `image.${ext}`
}

/**
 * Convert a tool_result carrying image bytes (e.g. Claude Code's `Read` of an
 * image, or a multi-page PDF read returning one image per page) into one
 * `generated-image` part per image.
 *
 * Mirrors the live ACP path: there, an image-bearing ToolCall is detected by
 * `isImageGenerationToolCall` (`images.length > 0`) and rendered as
 * `image_generation` block(s) in place of a generic tool card. Doing the same
 * here means the historical (JSONL replay) view of that Read shows the picture
 * in-position instead of degrading to a bare "Read foo.png" row — closing the
 * live/historical asymmetry.
 *
 * Returns `null` when the result carries no usable images, so callers fall
 * through to the normal tool-card path. Images missing `data`/`mime_type` are
 * skipped; if that empties the list, `null` is returned too.
 */
function adaptImageToolResultParts(
  result: {
    images?: ImageData[] | null
    output_preview?: string | null
  },
  ctx?: {
    toolName?: string | null
    input?: string | null
    title?: string | null
  }
): AdaptedGeneratedImagePart[] | null {
  const images = result.images
  if (!images || images.length === 0) return null
  const label = imageCardLabel({
    title: ctx?.title,
    toolName: ctx?.toolName,
    input: ctx?.input,
  })
  const { revisedPrompt, outputText } = imageCardText({
    title: ctx?.title ?? ctx?.toolName,
    content: previewWithoutImageBytes(result.output_preview, images),
  })
  const parts: AdaptedGeneratedImagePart[] = []
  for (const img of images) {
    // A picture saved to a file comes by its `uri` alone.
    if (!img.mime_type || (!img.data && !img.uri)) continue
    parts.push({
      type: "generated-image",
      // Null for a Read and friends — only codex image generation has one.
      revisedPrompt,
      image: {
        name: deriveImageNameFromImageData(img),
        data: img.data,
        mime_type: img.mime_type,
        uri: img.uri ?? null,
      },
      // Historical replay always carries a present image, so status is
      // irrelevant to the renderer; `null` is treated as success.
      status: null,
      label,
      // On the first card only, as the live path does.
      outputText: parts.length === 0 ? outputText : null,
    })
  }
  return parts.length > 0 ? parts : null
}

/** Base64 prefix long enough that no real tool text repeats it by chance. */
const IMAGE_BYTES_PROBE = 64

/**
 * A persisted result's `output_preview` is not the live text channel: when a
 * result has no text of its own, parsers fall back to serializing the whole
 * result — codex's MCP `content` array, a custom agent's `rawOutput` — and that
 * serialization carries the image's base64. Live, the card only ever gets the
 * tool's text blocks, so such a preview is dropped rather than printed as a
 * blob under the picture it encodes.
 */
function previewWithoutImageBytes(
  preview: string | null | undefined,
  images: ImageData[]
): string | null {
  if (!preview) return null
  const carriesImage = images.some((img) => {
    const probe = img.data?.slice(0, IMAGE_BYTES_PROBE) ?? ""
    return probe.length === IMAGE_BYTES_PROBE && preview.includes(probe)
  })
  return carriesImage ? null : preview
}

/** Whether the part is the Codeg tool `name` (`get_delegation_status`, …). */
function isCodegTool(part: AdaptedToolCallPart, name: string): boolean {
  return (
    toolCallFamily(part) === "codeg" &&
    normalizeToolName(part.toolName) === name
  )
}

/**
 * Drop `check_user_feedback` tool-call parts that have nothing to surface — the
 * no-op polls (count: 0), in-flight checks, and unparseable results. Only checks
 * that actually received steering notes (or errored) survive, so a turn full of
 * routine "no new feedback" polls stays clean.
 */
export function dropHiddenFeedbackChecks(
  parts: AdaptedContentPart[]
): AdaptedContentPart[] {
  const kept = parts.filter((part) => {
    if (part.type !== "tool-call") return true
    if (!isCodegTool(part, "check_user_feedback")) return true
    // Surface errors (rare) so a failed check isn't silently swallowed.
    if (part.state === "output-error" || part.errorText?.trim()) return true
    return feedbackCheckHasContent(part.output ?? null)
  })
  return kept.length === parts.length ? parts : kept
}

/**
 * Whether a tool-call's `input` string carries any real argument. Treats the
 * empty shapes an arg-less call serializes to — `null`, `""`, `"{}"`, `"[]"`,
 * `"null"`, and any JSON that parses to an empty object/array — as "no
 * input". Non-JSON but non-empty text counts as input.
 */
function toolCallHasInput(input: string | null | undefined): boolean {
  if (input == null) return false
  const trimmed = input.trim()
  if (
    trimmed === "" ||
    trimmed === "{}" ||
    trimmed === "[]" ||
    trimmed === "null"
  ) {
    return false
  }
  try {
    const parsed: unknown = JSON.parse(trimmed)
    if (parsed == null) return false
    if (Array.isArray(parsed)) return parsed.length > 0
    if (typeof parsed === "object") return Object.keys(parsed).length > 0
  } catch {
    // Non-JSON but non-empty text → treat as real input.
  }
  return true
}

/**
 * The families that draw a row of their own and handle their own empty
 * in-flight calls, so the generic empty-call filter leaves them be.
 */
const OWN_LANE_FAMILIES: ReadonlySet<ToolCanonical> = new Set([
  "subagent",
  "codeg",
  "question",
  "goal",
  "plan_mode",
  "background",
])

/**
 * Drop an empty, unsettled generic tool-call part: one that has been
 * announced but has no arguments, output or error yet, which would only draw
 * as a blank running row and inflate the reply's counts. It shows as soon as
 * anything arrives for it.
 *
 * Only generic calls are ever removed. Every family with a row of its own
 * (`OWN_LANE_FAMILIES`) and a compaction are left alone — a compaction runs
 * with no arguments until it completes, and hiding it would hide the
 * "compacting" divider for as long as it works.
 */
export function dropEmptyInFlightToolCalls(
  parts: AdaptedContentPart[]
): AdaptedContentPart[] {
  const kept = parts.filter((part) => {
    if (part.type !== "tool-call") return true
    if (OWN_LANE_FAMILIES.has(toolCallFamily(part))) return true
    if (part.meta && "contextCompaction" in part.meta) return true
    if (!isUnsettledToolCall(part)) return true
    if (part.state === "output-error" || part.errorText?.trim()) return true
    if (part.output && part.output.trim().length > 0) return true
    if (toolCallHasInput(part.input)) return true
    return false
  })
  return kept.length === parts.length ? parts : kept
}

/**
 * Wrap each run of consecutive `get_delegation_status` poll parts into a single
 * `delegation-status-group` part. Any non-status part (text, reasoning, another
 * tool call, the `delegate_to_agent` / `cancel_delegation` calls, …) breaks the
 * run, so only genuinely consecutive polls collapse. Even a single poll is
 * wrapped, so the merged status resolution (a returned "running" poll reads as
 * a settled snapshot, not a spinner) applies uniformly.
 */
export function groupConsecutiveDelegationStatus(
  parts: AdaptedContentPart[]
): AdaptedContentPart[] {
  const result: AdaptedContentPart[] = []
  let buffer: AdaptedToolCallPart[] = []

  const flush = () => {
    if (buffer.length === 0) return
    const polls = buffer
    buffer = []
    result.push({ type: "delegation-status-group", polls })
  }

  for (const part of parts) {
    if (
      part.type === "tool-call" &&
      isCodegTool(part, "get_delegation_status")
    ) {
      buffer.push(part)
      continue
    }
    flush()
    result.push(part)
  }
  flush()

  return result
}

/**
 * Merge adjacent `delegation-status-group` parts into one. Used for cross-turn
 * merging, where each polling round is its own assistant turn and the
 * concatenated parts land two single-poll groups next to each other.
 */
export function mergeAdjacentDelegationStatusGroups(
  parts: AdaptedContentPart[]
): AdaptedContentPart[] {
  const result: AdaptedContentPart[] = []
  // The group this pass built last, whose polls it may still append to: a
  // run of single-poll groups (an agent polling in a loop, a poll a turn)
  // grows one list instead of copying it once per poll.
  let built: {
    type: "delegation-status-group"
    polls: AdaptedToolCallPart[]
  } | null = null
  for (const part of parts) {
    const last = result[result.length - 1]
    if (
      part.type === "delegation-status-group" &&
      last?.type === "delegation-status-group"
    ) {
      if (built !== last) {
        built = { type: "delegation-status-group", polls: [...last.polls] }
        result[result.length - 1] = built
      }
      built.polls.push(...part.polls)
    } else {
      result.push(part)
    }
  }
  return result
}

/**
 * Wrap each run of consecutive background-task polls (a `background` call
 * that polls a task) into a single `background-task-group` part. Mirrors
 * `groupConsecutiveDelegationStatus`: any other part breaks the run, so only
 * genuinely consecutive polls collapse. Even a single poll is wrapped, so the
 * merged status resolution applies uniformly.
 */
export function groupConsecutiveBackgroundTasks(
  parts: AdaptedContentPart[]
): AdaptedContentPart[] {
  const result: AdaptedContentPart[] = []
  let buffer: AdaptedToolCallPart[] = []

  const flush = () => {
    if (buffer.length === 0) return
    const polls = buffer
    buffer = []
    result.push({ type: "background-task-group", polls })
  }

  for (const part of parts) {
    if (
      part.type === "tool-call" &&
      toolCallFamily(part) === "background" &&
      isBackgroundTaskToolCall(part)
    ) {
      buffer.push(part)
      continue
    }
    flush()
    result.push(part)
  }
  flush()

  return result
}

/**
 * Merge adjacent `background-task-group` parts into one. Mirrors
 * `mergeAdjacentDelegationStatusGroups`: each polling round is its own assistant
 * turn, so the concatenated parts land two single-poll groups next to each
 * other across the turn boundary.
 */
export function mergeAdjacentBackgroundTaskGroups(
  parts: AdaptedContentPart[]
): AdaptedContentPart[] {
  const result: AdaptedContentPart[] = []
  // As in `mergeAdjacentDelegationStatusGroups`: one list per run of polls.
  let built: {
    type: "background-task-group"
    polls: AdaptedToolCallPart[]
  } | null = null
  for (const part of parts) {
    const last = result[result.length - 1]
    if (
      part.type === "background-task-group" &&
      last?.type === "background-task-group"
    ) {
      if (built !== last) {
        built = { type: "background-task-group", polls: [...last.polls] }
        result[result.length - 1] = built
      }
      built.polls.push(...part.polls)
    } else {
      result.push(part)
    }
  }
  return result
}

function isGoalStartPart(
  part: AdaptedContentPart
): part is AdaptedToolCallPart {
  return (
    part.type === "tool-call" &&
    toolCallFamily(part) === "goal" &&
    normalizeToolName(part.toolName) === "create_goal"
  )
}

function isGoalEndPart(part: AdaptedContentPart): part is AdaptedToolCallPart {
  return (
    part.type === "tool-call" &&
    toolCallFamily(part) === "goal" &&
    normalizeToolName(part.toolName) === "update_goal"
  )
}

function isRunningToolCall(part: AdaptedToolCallPart): boolean {
  return part.state === "input-streaming" || part.state === "input-available"
}

function parseJsonRecord(
  raw: string | null | undefined
): Record<string, unknown> | null {
  if (!raw) return null
  try {
    return asRecord(JSON.parse(raw))
  } catch {
    return null
  }
}

function nestedRecord(
  obj: Record<string, unknown> | null,
  key: string
): Record<string, unknown> | null {
  return asRecord(obj?.[key])
}

function stringProperty(
  obj: Record<string, unknown> | null,
  key: string
): string | null {
  const value = obj?.[key]
  return typeof value === "string" && value.trim().length > 0
    ? value.trim()
    : null
}

/** The key a goal's objective is written under, as it reads in JSON. */
const OBJECTIVE_KEY = '"objective"'

function goalObjectiveKeyFromTool(part: AdaptedToolCallPart): string | null {
  // Every call of a turn passes through here on each update of a streaming
  // turn: parse only what can name an objective at all.
  const result = part.output ?? part.errorText
  const input = part.input?.includes(OBJECTIVE_KEY)
    ? parseJsonRecord(part.input)
    : null
  const output = result?.includes(OBJECTIVE_KEY)
    ? parseJsonRecord(result)
    : null
  const outputGoal = nestedRecord(output, "goal")
  const objective =
    stringProperty(outputGoal, "objective") ??
    stringProperty(input, "objective")
  return objective ? objective.trim() : null
}

/**
 * Which goal a goal marker belongs to, for telling a stale re-sent opening
 * from a new goal: its objective, plus its `id` where the goal object carries
 * one. OpenCode's goals do (and the same objective set twice is two goals);
 * Codex's and the neutral extension's do not, so theirs stay keyed by
 * objective.
 */
function goalRunKeyFromTool(part: AdaptedToolCallPart): string | null {
  const objective = goalObjectiveKeyFromTool(part)
  if (!objective) return null
  const result = part.output ?? part.errorText
  const id = result?.includes('"id"')
    ? stringProperty(nestedRecord(parseJsonRecord(result), "goal"), "id")
    : null
  return id ? `${objective}\u0000${id}` : objective
}

/** Whether a goal marker says that the goal rests until it is resumed. */
function isPausedGoal(part: AdaptedToolCallPart): boolean {
  const goal = nestedRecord(parseJsonRecord(part.output), "goal")
  const status =
    stringProperty(goal, "status") ??
    stringProperty(parseJsonRecord(part.input), "status")
  return status?.toLowerCase() === "paused"
}

function goalRunKeyFromRun(part: AdaptedGoalRunPart): string | null {
  return (
    (part.end ? goalRunKeyFromTool(part.end) : null) ??
    goalRunKeyFromTool(part.start)
  )
}

/**
 * Wrap a goal's lifecycle into one card-style part:
 * `create_goal` starts the run, every intervening adapted part becomes card
 * body content, and `update_goal` closes the run.
 *
 * codex keeps a `/goal` active across turns and does NOT emit a closing
 * `update_goal` when a turn ends or is interrupted, so an unfinished run must
 * only shimmer while its turn is actually streaming — otherwise a stopped or
 * reloaded goal capsule spins forever. `isStreaming` gates that: an unfinished
 * run flushes with `isRunning: isStreaming`, so it settles (static) once the
 * turn stops or on history reload, and shimmers only while live.
 *
 * The Goal card starts collapsed once the run settles, so a settled run must
 * not keep the turn's answer inside the chip. After the last process item (or
 * when the body is only answer parts), lift those parts out so a reload still
 * shows the final answer under the chip. While the turn is live the answer
 * stays in the card, which opens itself as soon as it holds anything.
 */

/**
 * Parts that ARE the turn's answer rather than the process that produced it:
 * prose, the codex Plan-mode document the user has to read, and a generated
 * image. Everything else (tool calls and results, reasoning, todo plans,
 * delegation and background-task polls, what other agents sent) is process and
 * belongs in the capsule.
 *
 * Written as an exhaustive switch rather than a type set on purpose: a new
 * `AdaptedContentPart` variant then fails to compile here until it is
 * classified, so the Goal capsule and the completed-turn collapse (which both
 * hide process behind a chip) can never silently disagree about what an answer
 * is.
 */
export function isTurnAnswerPart(part: AdaptedContentPart): boolean {
  switch (part.type) {
    case "text":
    case "proposed-plan":
    case "generated-image":
    case "turn-error":
    case "notice":
    case "segment-boundary":
    case "continuation":
      return true
    case "reasoning":
    case "tool-call":
    case "tool-result":
    case "delegation-status-group":
    case "background-task-group":
    case "goal-run":
    case "plan":
    case "agent-messages":
      return false
  }
}

/**
 * Split a reply (or a settled unfinished goal run's body) at its last process
 * part: everything after it is the answer, in order. Answer parts BEFORE a
 * process part stay in `body` — prose followed by more work is a mid-run note,
 * not a wrap-up, and lifting it would reorder the reply.
 *
 * Two consumers: `groupGoalRuns` lifts `trailing` out of a settled capsule, and
 * the completed-turn collapse keeps `trailing` visible while folding `body`
 * behind the "Worked for …" trigger.
 */
export function splitTrailingAnswerParts(items: AdaptedContentPart[]): {
  body: AdaptedContentPart[]
  trailing: AdaptedContentPart[]
} {
  let end = items.length
  while (end > 0 && isTurnAnswerPart(items[end - 1]!)) {
    end -= 1
  }
  if (end === items.length) {
    return { body: items, trailing: [] }
  }
  return { body: items.slice(0, end), trailing: items.slice(end) }
}

export function groupGoalRuns(
  parts: AdaptedContentPart[],
  isStreaming: boolean = false
): AdaptedContentPart[] {
  const result: AdaptedContentPart[] = []
  let active: {
    start: AdaptedToolCallPart
    items: AdaptedContentPart[]
  } | null = null
  const completedGoalObjectives = new Set<string>()

  const rememberCompletedGoal = (
    start: AdaptedToolCallPart,
    end: AdaptedToolCallPart | null
  ) => {
    // Its next opening is the user resuming it.
    if (end && isPausedGoal(end)) return
    const objective =
      (end ? goalRunKeyFromTool(end) : null) ?? goalRunKeyFromTool(start)
    if (objective) completedGoalObjectives.add(objective)
  }

  const isStaleActiveGoal = (part: AdaptedToolCallPart): boolean => {
    const objective = goalRunKeyFromTool(part)
    return Boolean(objective && completedGoalObjectives.has(objective))
  }

  const pushGoalRun = (
    start: AdaptedToolCallPart,
    end: AdaptedToolCallPart | null,
    items: AdaptedContentPart[],
    isRunning: boolean
  ) => {
    // Keep the live answer inside the running card (it opens while in flight).
    // Once the turn settles, lift the trailing answer so a collapsed chip on
    // reload does not hide it.
    // Only lift when the run never closed. A completed update_goal already
    // leaves later prose as siblings; mid-run notes stay in that card.
    const shouldLiftTrailing = !isRunning && end === null
    if (!shouldLiftTrailing) {
      result.push({
        type: "goal-run",
        start,
        end,
        items: [...items],
        isRunning,
      })
      return
    }
    const { body, trailing } = splitTrailingAnswerParts(items)
    result.push({
      type: "goal-run",
      start,
      end: null,
      items: body,
      isRunning: false,
    })
    result.push(...trailing)
  }

  const flushActive = () => {
    if (!active) return
    // Unfinished run: shimmer only while the turn is live. A stopped or
    // reloaded goal (codex never emits a closing update_goal) settles static.
    pushGoalRun(active.start, null, active.items, isStreaming)
    active = null
  }

  for (const part of parts) {
    if (part.type === "goal-run") {
      const objective = goalRunKeyFromRun(part)
      const isStaleUnfinished =
        part.end === null &&
        Boolean(objective && completedGoalObjectives.has(objective))

      if (!active) {
        if (isStaleUnfinished) {
          result.push(...part.items)
        } else if (part.end === null) {
          active = { start: part.start, items: [...part.items] }
        } else {
          pushGoalRun(part.start, part.end, part.items, part.isRunning)
          rememberCompletedGoal(part.start, part.end)
        }
        continue
      }

      if (isStaleUnfinished) {
        active.items.push(...part.items)
        continue
      }

      active.start = part.start
      if (part.end === null) {
        active.items.push(...part.items)
      } else {
        pushGoalRun(
          active.start,
          part.end,
          [...active.items, ...part.items],
          part.isRunning
        )
        rememberCompletedGoal(active.start, part.end)
        active = null
      }
      continue
    }

    if (isGoalStartPart(part)) {
      if (!active && isStaleActiveGoal(part)) {
        continue
      }
      if (active) {
        active.start = part
        continue
      }
      flushActive()
      active = { start: part, items: [] }
      continue
    }

    if (active && isGoalEndPart(part)) {
      pushGoalRun(active.start, part, active.items, isRunningToolCall(part))
      rememberCompletedGoal(active.start, part)
      active = null
      continue
    }

    if (active) {
      active.items.push(part)
    } else {
      result.push(part)
    }
  }

  flushActive()
  return result
}

/** One merge of a reply split across turns (see `mergeRunParts`). */
export interface MergedRunParts {
  parts: AdaptedContentPart[]
  /**
   * The merge of every member but the last, kept for the next merge of the
   * same reply to start from — or null when it cannot be (it holds a goal run,
   * the one part of the merge that reads across members).
   */
  prefix: {
    /** The members it merges: each one's parts, as they were. */
    members: readonly AdaptedContentPart[][]
    parts: AdaptedContentPart[]
  } | null
}

/** Merges adjacent poll groups the way the run's merge does, across turns. */
function mergeAdjacentPollGroups(
  parts: AdaptedContentPart[]
): AdaptedContentPart[] {
  return mergeAdjacentBackgroundTaskGroups(
    mergeAdjacentDelegationStatusGroups(parts)
  )
}

/** Two merged stretches of a run, one after the other: two poll groups of a
 *  kind that meet across the seam are one group, as in a merge of the whole. */
function joinMergedParts(
  head: AdaptedContentPart[],
  tail: AdaptedContentPart[]
): AdaptedContentPart[] {
  if (head.length === 0) return tail
  if (tail.length === 0) return head
  const last = head[head.length - 1]!
  const first = tail[0]!
  if (
    (last.type === "delegation-status-group" &&
      first.type === "delegation-status-group") ||
    (last.type === "background-task-group" &&
      first.type === "background-task-group")
  ) {
    const joined = {
      type: last.type,
      polls: [...last.polls, ...first.polls],
    } as AdaptedContentPart
    return [...head.slice(0, -1), joined, ...tail.slice(1)]
  }
  return head.concat(tail)
}

/** A goal's lifecycle: what `groupGoalRuns` reads across the parts. */
function holdsGoalParts(parts: AdaptedContentPart[]): boolean {
  return parts.some(
    (part) =>
      part.type === "goal-run" || isGoalStartPart(part) || isGoalEndPart(part)
  )
}

/**
 * Merge the parts of a reply the agent split across turns (one per tool round
 * trip): adjacent poll groups across turns become one, and a goal's lifecycle
 * becomes its run — `groupGoalRuns(mergeAdjacentPollGroups(all parts))`.
 *
 * While a long reply streams, only its last turn or two change from one batch
 * to the next; merging every turn's parts again on each batch made a batch cost
 * the whole reply. `previous` — the last merge of the same reply — lets this
 * start from its merge of the members that did not change, as long as they
 * hold no goal (a goal run reads across members, so its merge does not extend;
 * a reply with one merges whole, as before).
 */
export function mergeRunParts(
  members: readonly AdaptedContentPart[][],
  isStreaming: boolean,
  previous: MergedRunParts | null
): MergedRunParts {
  const count = members.length
  const kept = previous?.prefix
  const reuse =
    kept !== null &&
    kept !== undefined &&
    kept.members.length < count &&
    kept.members.every((parts, index) => parts === members[index])
  const from = reuse ? kept.members.length : 0
  let headParts = reuse ? kept.parts : []
  if (from < count - 1) {
    const added = members.slice(from, count - 1).flat()
    if (holdsGoalParts(added)) {
      return {
        parts: groupGoalRuns(
          mergeAdjacentPollGroups(members.flat()),
          isStreaming
        ),
        prefix: null,
      }
    }
    headParts = joinMergedParts(headParts, mergeAdjacentPollGroups(added))
  }
  const last = members[count - 1] ?? []
  return {
    parts: joinMergedParts(
      headParts,
      groupGoalRuns(mergeAdjacentPollGroups(last), isStreaming)
    ),
    prefix: { members: members.slice(0, count - 1), parts: headParts },
  }
}

/**
 * Drop an assistant text part that only repeats a plan already rendered as a
 * card in the same message: a `plan` item, or a plan-mode call whose input
 * carries the plan. An agent may publish its plan both as prose and as the
 * plan itself, and the reader would see it twice, once bare and once boxed.
 *
 * The card wins. Only an exact match (after trimming) is dropped, so a message
 * that merely quotes or extends the plan keeps its text.
 */
export function dropPlanTextDuplicatedByPlanCard(
  parts: AdaptedContentPart[]
): AdaptedContentPart[] {
  const planned = new Set<string>()
  for (const part of parts) {
    if (part.type === "proposed-plan") {
      if (part.markdown.trim()) planned.add(part.markdown.trim())
      continue
    }
    if (part.type !== "tool-call" || toolCallFamily(part) !== "plan_mode") {
      continue
    }
    let parsed: unknown
    try {
      parsed = part.input ? JSON.parse(part.input) : null
    } catch {
      continue
    }
    const record = asRecord(parsed)
    const plan = record ? extractPlanMarkdown(record) : null
    if (plan) planned.add(plan.trim())
  }
  if (planned.size === 0) return parts

  const kept = parts.filter(
    (part) => part.type !== "text" || !planned.has(part.text.trim())
  )
  return kept.length === parts.length ? parts : kept
}

// ── items → parts ─────────────────────────────────────────────────────────

type ToolCallItem = Extract<Item, { type: "tool_call" }>
type NoticeItem = Extract<Item, { type: "notice" }>
type SubagentItem = Extract<Item, { type: "subagent" }>
type DelegationItem = Extract<Item, { type: "delegation" }>
type BackgroundTaskItem = Extract<Item, { type: "background_task" }>
type UserMessageItem = Extract<Item, { type: "user_message" }>

function isOpenStatus(status: ItemStatus): boolean {
  return status === "pending" || status === "in_progress"
}

/** An item status in the ACP tool-call vocabulary. */
function acpStatusOf(status: ItemStatus): ToolCallStatus {
  switch (status) {
    case "pending":
      return "pending"
    case "in_progress":
      return "in_progress"
    case "completed":
      return "completed"
    default:
      return "failed"
  }
}

/**
 * One turn's items, arranged: which are drawn where they stand, and which are
 * drawn inside another item (a sub-agent's work inside its launch card, a
 * call's `delegation` record on the call).
 */
interface TurnLayout {
  /** The items drawn where they stand, in transcript order. */
  top: Item[]
  /** For a top-level item, every item nested under it, in transcript order. */
  nested: Map<ItemId, Item[]>
  /** For any item, the items directly under it, in transcript order. */
  children: Map<ItemId, Item[]>
  /** The turn has a `todo` item, which is what its plan renders from. */
  hasTodoItem: boolean
}

const NO_ITEMS: readonly Item[] = []

/** The items directly under `id`, in transcript order. */
function childrenOf(layout: TurnLayout, id: ItemId): readonly Item[] {
  return layout.children.get(id) ?? NO_ITEMS
}

const MAX_NESTING = 32

function layoutTurn(items: readonly Item[]): TurnLayout {
  const live = items.filter((item) => item.status !== "retracted")
  const byId = new Map<ItemId, Item>()
  for (const item of live) byId.set(item.id, item)
  // A sub-agent item nests under the call that started it, when it names no
  // parent of its own.
  const startedBy = new Map<ItemId, ItemId>()
  for (const item of live) {
    if (item.type === "tool_call" && item.subagent_ref) {
      startedBy.set(item.subagent_ref, item.id)
    }
  }
  const parentOf = (item: Item): ItemId | null => {
    if (item.parent_id && byId.has(item.parent_id)) return item.parent_id
    // A background task belongs to the call that started it.
    if (
      item.type === "background_task" &&
      item.tool_call &&
      item.tool_call !== item.id &&
      byId.has(item.tool_call)
    ) {
      return item.tool_call
    }
    const starter = startedBy.get(item.id)
    return starter && starter !== item.id ? starter : null
  }
  const rootOf = (item: Item): ItemId => {
    let current = item
    for (let depth = 0; depth < MAX_NESTING; depth += 1) {
      const parent = parentOf(current)
      const next = parent ? byId.get(parent) : undefined
      if (!next || next === item) return current.id
      current = next
    }
    return current.id
  }

  const top: Item[] = []
  const nested = new Map<ItemId, Item[]>()
  const children = new Map<ItemId, Item[]>()
  let hasTodoItem = false
  for (const item of live) {
    if (item.type === "todo") hasTodoItem = true
    const root = rootOf(item)
    if (root === item.id) {
      top.push(item)
      continue
    }
    const list = nested.get(root)
    if (list) list.push(item)
    else nested.set(root, [item])
    // Under its own parent (the root's chain stops short of a cycle, so a
    // nested item always has one in the turn).
    const parent = parentOf(item)
    if (parent) {
      const siblings = children.get(parent)
      if (siblings) siblings.push(item)
      else children.set(parent, [item])
    }
  }
  return { top, nested, children, hasTodoItem }
}

/** The item's pictures: inline ones with their bytes, and ones the agent
 *  saved to a file with only its `uri` (an empty `data`, which the card reads
 *  from the file). */
function imageDataOf(images: readonly ItemImage[] | undefined): ImageData[] {
  const out: ImageData[] = []
  for (const image of images ?? []) {
    if (!image.mime_type || (!image.data && !image.uri)) continue
    out.push({
      data: image.data ?? "",
      mime_type: image.mime_type,
      uri: image.uri,
    })
  }
  return out
}

/** What a delegation record says, in the `codeg.delegation` shape the
 *  delegation card binds from. */
function delegationMeta(item: DelegationItem): Record<string, unknown> {
  const status = isOpenStatus(item.status)
    ? "running"
    : item.status === "completed"
      ? "completed"
      : "failed"
  const record: Record<string, unknown> = { status, task_id: item.task_id }
  if (item.child_conversation_id !== undefined) {
    record.child_conversation_id = item.child_conversation_id
  }
  const agent = item.agent ? parseAgentInstanceId(item.agent) : null
  if (agent) record.agent_type = agent.kind
  if (item.preview) record.task_preview = item.preview
  if (item.assistant_id !== undefined) record.assistant_id = item.assistant_id
  if (item.assistant_name) record.assistant_name = item.assistant_name
  return record
}

/** The status a code-mode script's call is listed with. */
function codeModeStatusOf(status: ItemStatus): string {
  if (isOpenStatus(status)) return "running"
  if (status === "completed") return "completed"
  if (status === "cancelled") return "interrupted"
  return "error"
}

interface NestedWork {
  agentStats: AgentExecutionStats | null
  agentTranscript: AgentTranscriptEntry[] | null
  agentChildParts: AdaptedContentPart[][] | null
  agentProgress: SubagentProgress | null
  meta: Record<string, unknown> | null
  backgroundTaskId: string | null
}

/** The items a launch's sub-agent did: those under the launch call (bar its
 *  own records) and those under its `subagent` item, in transcript order. */
function subagentWorkItems(
  layout: TurnLayout,
  call: ToolCallItem | null,
  subagent: SubagentItem | null
): Item[] {
  const own = (item: Item) =>
    item !== subagent &&
    item.type !== "delegation" &&
    item.type !== "background_task" &&
    // Drawn after the launch card (`adaptToolCall`).
    item.type !== "notice"
  const lists = [
    ...(call ? [childrenOf(layout, call.id).filter(own)] : []),
    ...(subagent ? [childrenOf(layout, subagent.id)] : []),
  ].filter((list) => list.length > 0)
  if (lists.length <= 1) return lists[0] ? [...lists[0]] : []
  // Both: back in transcript order, which each list keeps.
  const order = new Map<Item, number>()
  for (const list of layout.nested.values()) {
    list.forEach((entry, index) => order.set(entry, index))
  }
  return lists.flat().sort((a, b) => (order.get(a) ?? 0) - (order.get(b) ?? 0))
}

/** A sub-agent's work, as the Agent card shows it: the mixed timeline, the
 *  counts, and its own steps as parts, from the items it did. */
function subagentWork(
  work: readonly Item[],
  subagent: SubagentItem | null,
  layout: TurnLayout,
  ctx: AdaptContext
): Pick<
  NestedWork,
  "agentStats" | "agentTranscript" | "agentChildParts" | "agentProgress"
> {
  const toolCalls: AgentToolCall[] = []
  const childParts: AdaptedContentPart[][] = []
  const transcript: AgentTranscriptEntry[] = []
  let reads = 0
  let searches = 0
  let commands = 0
  let edits = 0
  let others = 0
  for (const item of work) {
    switch (item.type) {
      case "assistant_text":
        if (item.text) transcript.push({ type: "text", text: item.text })
        break
      case "reasoning":
        if (item.text) transcript.push({ type: "thinking", text: item.text })
        break
      case "subagent": {
        // A sub-agent of its own that no call of this one started.
        transcript.push({ type: "tool_call", childIndex: toolCalls.length })
        toolCalls.push({
          tool_name: "agent",
          input_preview: null,
          output_preview: null,
          is_error: item.status === "failed",
        })
        childParts.push(adaptSubagent(item, layout, ctx))
        others += 1
        break
      }
      case "tool_call": {
        transcript.push({ type: "tool_call", childIndex: toolCalls.length })
        toolCalls.push({
          tool_name: toolRenderName(item),
          input_preview: toolInputText(item),
          output_preview: item.output ?? null,
          is_error: item.status === "failed",
        })
        childParts.push(
          adaptToolCall(item, layout, ctx, ctx.trimmed?.has(item.id) ?? false)
        )
        switch (item.canonical) {
          case "read":
          case "image_view":
            reads += 1
            break
          case "search":
          case "glob":
            searches += 1
            break
          case "shell":
          case "background":
            commands += 1
            break
          case "edit":
          case "write":
            edits += 1
            break
          default:
            others += 1
        }
        break
      }
      default:
        break
    }
  }
  const stats: AgentExecutionStats = {
    read_count: reads,
    search_count: searches,
    bash_count: commands,
    edit_file_count: edits,
    other_tool_count: others,
  }
  stats.total_tool_use_count = toolCalls.length
  stats.tool_calls = toolCalls
  stats.timeline = transcript
  if (subagent) {
    stats.agent_type = subagent.agent ?? null
    stats.status = isOpenStatus(subagent.status)
      ? "running"
      : subagent.status === "completed"
        ? "completed"
        : "failed"
    stats.child_session_id = subagent.child_session_id ?? null
    stats.total_duration_ms = subagent.duration_ms ?? null
  }
  return {
    agentStats: stats,
    agentTranscript: transcript.length > 0 ? transcript : null,
    agentChildParts: childParts.length > 0 ? childParts : null,
    agentProgress:
      subagent && isOpenStatus(subagent.status)
        ? (subagent.progress ?? null)
        : null,
  }
}

/** What the items nested under a call add to its part. */
function nestedWorkOf(
  call: ToolCallItem,
  layout: TurnLayout,
  ctx: AdaptContext
): NestedWork {
  const nested = childrenOf(layout, call.id)
  if (nested.length === 0) {
    return {
      agentStats: null,
      agentTranscript: null,
      agentChildParts: null,
      agentProgress: null,
      meta: null,
      backgroundTaskId: null,
    }
  }
  const background = nested.find(
    (item): item is BackgroundTaskItem =>
      item.type === "background_task" && item.tool_call === call.id
  )
  const backgroundTaskId = background?.task_id ?? null
  let meta: Record<string, unknown> | null = null
  const delegation = nested.find(
    (item): item is DelegationItem => item.type === "delegation"
  )
  if (delegation) meta = { "codeg.delegation": delegationMeta(delegation) }
  const subagent =
    nested.find((item): item is SubagentItem => item.type === "subagent") ??
    null
  if (call.canonical === "subagent" || subagent) {
    return {
      ...subagentWork(
        subagentWorkItems(layout, call, subagent),
        subagent,
        layout,
        ctx
      ),
      meta,
      backgroundTaskId,
    }
  }
  const own = scriptedAgentCalls(call, layout).calls
  const calls = nested.filter(
    (item): item is ToolCallItem =>
      item.type === "tool_call" && !own.includes(item)
  )
  if (calls.length > 0) {
    meta = {
      ...meta,
      [CODE_MODE_CALLS_META_KEY]: calls.map((child) => ({
        tool: child.name,
        status: codeModeStatusOf(child.status),
        input: asRecord(child.input) ?? parseJsonRecord(toolInputText(child)),
      })),
    }
  }
  return {
    agentStats: null,
    agentTranscript: null,
    agentChildParts: null,
    agentProgress: null,
    meta,
    backgroundTaskId,
  }
}

/**
 * A search that found nothing, which `rg`/`grep` report as exit 1 and some
 * agents as a failed call: an empty result, not a failure. Recognised by the
 * exit code (a field, or the command envelope's), or — for a shell call
 * whose command ends in a search — the exit line that is all it printed.
 */
function isNoMatchFailure(call: ToolCallItem, input: string | null): boolean {
  if (call.status !== "failed") return false
  if (call.canonical === "shell") {
    return isGrepNoMatchCommandResult(input, call.output)
  }
  if (call.canonical !== "search") return false
  if (call.exit_code === 1 && !call.output?.trim()) return true
  return (
    typeof call.output === "string" && isCodexGrepNoMatchEnvelope(call.output)
  )
}

function toolCallState(
  status: ItemStatus,
  streamingInput: boolean,
  noMatch: boolean
): ToolCallState {
  switch (status) {
    case "pending":
    case "in_progress":
      return streamingInput ? "input-streaming" : "input-available"
    case "completed":
      return "output-available"
    case "failed":
      return noMatch ? "output-available" : "output-error"
    default:
      return "output-error"
  }
}

/** The calls of a code-mode script (OpenCode runs every MCP tool in one) that
 *  start, tell, list or stop agents, drawn as steps of their own. A script of
 *  nothing else isn't drawn itself; one with other calls in it, or that went
 *  wrong, is (`script`), and those of its calls that went through follow it. */
function scriptedAgentCalls(
  call: ToolCallItem,
  layout: TurnLayout
): { calls: ToolCallItem[]; script: boolean } {
  const wrong = call.status === "failed" || call.status === "cancelled"
  const calls =
    asRecord(call.input)?.code === undefined
      ? []
      : childrenOf(layout, call.id).filter(
          (item): item is ToolCallItem => item.type === "tool_call"
        )
  const agents = calls.filter((child) => {
    const operation = codegOperation(child)
    return child.canonical === "codeg" && operation && isAgentTool(operation)
  })
  if (!wrong && agents.length > 0 && agents.length === calls.length) {
    return { calls: agents, script: false }
  }
  const went = agents.filter(
    ({ status }) => status === "completed" || (!wrong && isOpenStatus(status))
  )
  return { calls: went, script: true }
}

/** A tool call's parts: its card (or the pictures it returned, or the plan
 *  its input is), then the notices raised under it — an MCP server's sign-in
 *  link, say. */
function adaptToolCall(
  call: ToolCallItem,
  layout: TurnLayout,
  ctx: AdaptContext,
  trimmed: boolean
): AdaptedContentPart[] {
  const parts = adaptToolCallCard(call, layout, ctx, trimmed)
  const notices = childrenOf(layout, call.id).filter(
    (item): item is NoticeItem => item.type === "notice"
  )
  return notices.length > 0 ? [...parts, ...notices.map(noticePart)] : parts
}

function adaptToolCallCard(
  call: ToolCallItem,
  layout: TurnLayout,
  ctx: AdaptContext,
  trimmed: boolean
): AdaptedContentPart[] {
  const agentCalls = scriptedAgentCalls(call, layout)
  if (agentCalls.calls.length === 0) {
    return adaptOwnCard(call, layout, ctx, trimmed)
  }
  return [
    ...(agentCalls.script ? adaptOwnCard(call, layout, ctx, trimmed) : []),
    ...agentCalls.calls.flatMap((child) =>
      adaptOwnCard(child, layout, ctx, ctx.trimmed?.has(child.id) ?? false)
    ),
  ]
}

function adaptOwnCard(
  call: ToolCallItem,
  layout: TurnLayout,
  ctx: AdaptContext,
  trimmed: boolean
): AdaptedContentPart[] {
  const renderName = toolRenderName(call)
  // A trimmed call has its input, output and changes only as far as the message
  // navigator lists them.
  const input = toolInputText(call)

  // A to-do call draws as the plan row — unless the turn has the `todo` item
  // itself, which is then where the plan renders from.
  if (call.canonical === "todo" && !layout.hasTodoItem && input) {
    const entries = planEntriesForToolCall(call.name, input)
    if (entries.length > 0) {
      return [{ type: "plan", entries, isStreaming: isOpenStatus(call.status) }]
    }
  }

  // A settled call that returned pictures shows them in place.
  if (!isOpenStatus(call.status) && call.images && call.images.length > 0) {
    const imageParts = adaptImageToolResultParts(
      { images: imageDataOf(call.images), output_preview: call.output ?? null },
      { toolName: renderName, input, title: call.title ?? null }
    )
    if (imageParts) return imageParts
  }

  const noMatch = isNoMatchFailure(call, input)
  const failed =
    (call.status === "failed" && !noMatch) || call.status === "cancelled"
  const output = call.output ?? null
  const work = nestedWorkOf(call, layout, ctx)
  const part: AdaptedToolCallPart = {
    type: "tool-call",
    toolCallId: call.id,
    toolName: renderName,
    nativeName: call.name,
    canonical: call.canonical,
    displayTitle: call.title ?? null,
    input,
    state: toolCallState(
      call.status,
      call.input === undefined && call.input_streaming !== undefined,
      noMatch
    ),
    output: noMatch ? (output ?? "") : output,
    errorText: failed && output ? output : undefined,
    toolStatus: acpStatusOf(call.status),
    itemStatus: call.status,
    meta: work.meta,
    agentStats: work.agentStats,
    agentTranscript: work.agentTranscript,
  }
  if (work.agentChildParts) part.agentChildParts = work.agentChildParts
  if (work.agentProgress) part.agentProgress = work.agentProgress
  if (call.kind !== undefined) part.kind = call.kind
  if (call.exit_code !== undefined) part.exitCode = call.exit_code
  if (call.changes) part.changes = call.changes
  if (call.locations) part.locations = call.locations
  if (call.approval) part.approval = call.approval
  if (work.backgroundTaskId) part.backgroundTaskId = work.backgroundTaskId
  if (trimmed) part.trimmed = true
  return [part]
}

/** A sub-agent no call started (or whose call is not in the turn): drawn as
 *  the same Agent card a launch would be. */
function adaptSubagent(
  item: SubagentItem,
  layout: TurnLayout,
  ctx: AdaptContext
): AdaptedContentPart[] {
  const input: Record<string, unknown> = {}
  if (item.title) input.description = item.title
  if (item.agent) input.subagent_type = item.agent
  const items = subagentWorkItems(layout, null, item)
  const work = subagentWork(items, item, layout, ctx)
  const card: AdaptedToolCallPart = {
    type: "tool-call",
    toolCallId: item.id,
    toolName: "agent",
    nativeName: item.agent ?? null,
    canonical: "subagent",
    displayTitle: item.title ?? null,
    input: JSON.stringify(input),
    state: toolCallState(item.status, false, false),
    output: null,
    toolStatus: acpStatusOf(item.status),
    itemStatus: item.status,
    agentStats: work.agentStats,
    agentTranscript: work.agentTranscript,
    meta: null,
  }
  if (work.agentChildParts) card.agentChildParts = work.agentChildParts
  if (work.agentProgress) card.agentProgress = work.agentProgress
  if (item.status === "failed") {
    // Why its last turn failed.
    const errors = items.filter((nested) => nested.type === "error")
    const failure = errors[errors.length - 1]?.failure
    if (failure?.message) card.errorText = failure.message
  }
  return [card]
}

/** The name a context compaction's frame carries. */
const COMPACTION_FRAME = "context_compaction"

/**
 * A native frame no item models: a compaction draws its divider (the frame
 * keeps the compaction's own record), anything else a collapsed raw block —
 * the generic row, its arguments the frame's payload.
 */
function adaptUnmodelled(item: Item): AdaptedContentPart[] {
  const frame = item.type === "unmodelled" ? item.frame : "unknown"
  const payload = item.type === "unmodelled" ? asRecord(item.payload) : null
  const truncated = item.type === "unmodelled" && item.truncated === true
  const record = asRecord(payload?.meta)
  const compaction = record?.contextCompaction
  if (frame === COMPACTION_FRAME || compaction !== undefined) {
    const meta: Record<string, unknown> = {
      contextCompaction: compaction ?? true,
    }
    if (record?.[COMPACTION_SUMMARY_META_KEY] === true) {
      meta[COMPACTION_SUMMARY_META_KEY] = true
    }
    const output = payload?.output
    return [
      {
        type: "tool-call",
        toolCallId: item.id,
        toolName: COMPACTION_FRAME,
        nativeName: frame,
        canonical: "other",
        input: null,
        state: toolCallState(item.status, false, false),
        output: typeof output === "string" ? output : null,
        toolStatus: acpStatusOf(item.status),
        itemStatus: item.status,
        meta,
      },
    ]
  }
  let input: string | null = null
  if (item.type === "unmodelled" && item.payload !== undefined) {
    try {
      input = JSON.stringify(item.payload)
    } catch {
      input = null
    }
  }
  return [
    {
      type: "tool-call",
      toolCallId: item.id,
      toolName: frame || "unknown",
      nativeName: frame,
      canonical: "other",
      input,
      state: "output-available",
      output: truncated ? "…" : null,
      itemStatus: item.status,
      meta: null,
    },
  ]
}

/** One assistant-side item's parts. */
function adaptAssistantItem(
  item: Item,
  layout: TurnLayout,
  ctx: AdaptContext
): AdaptedContentPart[] {
  switch (itemRenderKind(item)) {
    case "assistant_text": {
      if (item.type !== "assistant_text") return []
      return item.text ? [{ type: "text", text: item.text }] : []
    }
    case "reasoning": {
      if (item.type !== "reasoning") return []
      const open = isOpenStatus(item.status)
      // An empty settled thought (a redacted one) draws nothing; while it
      // streams, an empty one is the "Thinking…" indicator.
      if (!open && item.text.trim() === "") return []
      return [{ type: "reasoning", content: item.text, isStreaming: open }]
    }
    case "tool_call":
      return item.type === "tool_call"
        ? adaptToolCall(item, layout, ctx, ctx.trimmed?.has(item.id) ?? false)
        : []
    case "plan":
      return item.type === "plan"
        ? [
            {
              type: "proposed-plan",
              markdown: item.text,
              isStreaming: isOpenStatus(item.status),
            },
          ]
        : []
    case "todo":
      return item.type === "todo"
        ? [
            {
              type: "plan",
              entries: item.entries.map((entry) => ({
                content: entry.content,
                priority: "medium",
                status: entry.status,
              })),
              isStreaming: isOpenStatus(item.status),
            },
          ]
        : []
    case "image_generation": {
      if (item.type !== "image_generation") return []
      const status = acpStatusOf(item.status)
      const images = imageDataOf(item.images)
      if (images.length === 0) {
        return [
          {
            type: "generated-image",
            revisedPrompt: item.prompt ?? null,
            image: null,
            status,
          },
        ]
      }
      return images.map((image) => ({
        type: "generated-image" as const,
        revisedPrompt: item.prompt ?? null,
        image: {
          name: deriveImageNameFromImageData(image),
          data: image.data,
          mime_type: image.mime_type,
          uri: image.uri ?? null,
        },
        status,
      }))
    }
    case "subagent":
      return item.type === "subagent" ? adaptSubagent(item, layout, ctx) : []
    case "unmodelled":
      return adaptUnmodelled(item)
    // Run state the "N running" chip shows, and a delegation's record, which
    // its launch call carries: neither is a part of its own.
    case "background_task":
    case "delegation":
    case "notice":
      return item.type === "notice" ? [noticePart(item)] : []
    case "user_message": {
      if (item.type !== "user_message") return []
      const part = agentMessagesPart(item, ownContentOf(item.content).content)
      return part && joinsReply(part.messages) ? [part] : []
    }
    // Drawn as messages of their own (`adaptTurnItems`).
    case "error":
    case "segment_boundary":
      return []
  }
}

/** Parts that were built for an earlier copy of an item, reused while the
 *  item (and what decides its parts: the items nested under it, too) is the
 *  same. */
interface ItemPartsEntry {
  nested: readonly Item[]
  /** Which of the item and its nested ones came without their payload. */
  trimmed: string
  hasTodoItem: boolean
  parts: AdaptedContentPart[]
}

type ItemPartsCache = WeakMap<Item, ItemPartsEntry>

function itemParts(
  item: Item,
  nested: readonly Item[],
  layout: TurnLayout,
  ctx: AdaptContext,
  cache: ItemPartsCache | null
): AdaptedContentPart[] {
  if (!cache) return adaptAssistantItem(item, layout, ctx)
  const trimmed = trimmedKeyOf([item, ...nested], ctx.trimmed)
  const cached = cache.get(item)
  if (
    cached &&
    cached.trimmed === trimmed &&
    cached.hasTodoItem === layout.hasTodoItem &&
    // An item drawn with what is nested under it changes with those items.
    cached.nested.length === nested.length &&
    cached.nested.every((child, index) => child === nested[index])
  ) {
    return cached.parts
  }
  const parts = adaptAssistantItem(item, layout, ctx)
  cache.set(item, { nested, trimmed, hasTodoItem: layout.hasTodoItem, parts })
  return parts
}

/** What other agents sent in `item`, of which `content` is left without what
 *  Codeg put ahead of it; null for a message of the user's. */
function agentMessagesPart(
  item: UserMessageItem,
  content: UserMessageItem["content"]
): AdaptedAgentMessagesPart | null {
  if (!isAgentDelivery(item)) return null
  const messages = parseAgentMessages(
    content
      .flatMap((block) => (block.type === "text" ? [block.text] : []))
      .join("\n")
  )
  return { type: "agent-messages", deliveryId: item.op_id ?? null, messages }
}

/** A user message: its text with the attachments lifted onto the chip row,
 *  and its pictures. What Codeg sent when the conversation went on after a
 *  usage limit is a divider, or nothing; what other agents sent, theirs. */
function adaptUserMessage(
  item: UserMessageItem,
  text: AdapterMessageText
): AdaptedMessage | null {
  const textParts: AdaptedContentPart[] = []
  const images: UserImageDisplay[] = []
  const own = ownContentOf(item.content)
  if (own.content.length === 0 && item.content.length > 0) {
    if (!own.continued) return null
    return {
      id: item.id,
      role: "system",
      content: [{ type: "continuation" }],
      timestamp: item.at ?? "",
    }
  }
  const fromAgents = agentMessagesPart(item, own.content)
  if (fromAgents) {
    if (fromAgents.messages.length === 0) return null
    return {
      id: item.id,
      role: "system",
      content: [fromAgents],
      timestamp: item.at ?? "",
    }
  }
  for (const block of own.content) {
    if (block.type === "text") {
      textParts.push({ type: "text", text: block.text })
    } else if (block.data && block.mime_type) {
      addImage(images, {
        name: deriveImageNameFromImageData(block),
        data: block.data,
        mime_type: block.mime_type,
        uri: block.uri ?? null,
      })
    }
  }
  const split = splitUserTextAndResources(textParts, text)
  const message: AdaptedMessage = {
    id: item.id,
    role: "user",
    content: split.parts,
    userResources: split.resources.length > 0 ? split.resources : undefined,
    userImages: images.length > 0 ? images : undefined,
    timestamp: item.at ?? "",
  }
  if (item.op_id) message.opId = item.op_id
  return message
}

/** A notice item's part. */
function noticePart(item: NoticeItem): AdaptedNoticePart {
  return {
    type: "notice",
    severity: item.severity,
    text: item.text,
    detail: item.detail ?? null,
    code: item.code ?? null,
    params: item.params ?? null,
    itemId: item.id,
  }
}

/** A line that isn't the agent's reply: a notice before or after it, a
 *  failure, a switch. */
function adaptSystemItem(item: Item): AdaptedMessage | null {
  let content: AdaptedContentPart[]
  switch (item.type) {
    case "notice":
      content = [noticePart(item)]
      break
    case "error":
      content = [{ type: "turn-error", message: item.failure.message }]
      break
    case "segment_boundary":
      content = [
        {
          type: "segment-boundary",
          fromInstance: item.from_instance,
          toInstance: item.to_instance,
          method: item.method,
          reason: item.reason,
          because: item.because ?? null,
          window: item.window ?? null,
          model: item.model ?? null,
        },
      ]
      break
    default:
      return null
  }
  return { id: item.id, role: "system", content, timestamp: item.at ?? "" }
}

/** The switch a message on its way makes, as its boundary will say it. */
function adaptComingSwitch(id: string, coming: ComingSwitch): AdaptedMessage {
  const part: AdaptedSegmentBoundaryPart = {
    type: "segment-boundary",
    fromInstance: coming.from,
    toInstance: coming.to,
    method: coming.method,
    reason: "manual",
    because: null,
    window: null,
    model: coming.model,
  }
  return { id, role: "system", content: [part], timestamp: "" }
}

/** Messages that were built for an earlier copy of an item. */
type MessageCache = WeakMap<
  Item | ComingSwitch,
  { text: AdapterMessageText; message: AdaptedMessage }
>

function cachedMessage(
  item: Item | ComingSwitch,
  text: AdapterMessageText,
  cache: MessageCache | null,
  build: () => AdaptedMessage | null
): AdaptedMessage | null {
  const cached = cache?.get(item)
  if (cached && cached.text === text) return cached.message
  const message = build()
  if (message && cache) cache.set(item, { text, message })
  return message
}

/**
 * The passes a reply's parts go through: plan text a card already shows, the
 * feedback checks with nothing in them and the empty in-flight calls are
 * dropped; delegation-status and background-task polls are grouped, and a
 * goal's lifecycle becomes its run.
 */
function finishAssistantParts(
  parts: AdaptedContentPart[],
  isStreaming: boolean
): AdaptedContentPart[] {
  let out = parts
  // The last thought or plan of a turn still being written streams.
  if (isStreaming) {
    const last = out[out.length - 1]
    if (
      (last?.type === "reasoning" || last?.type === "plan") &&
      !last.isStreaming
    ) {
      out = [...out.slice(0, -1), { ...last, isStreaming: true }]
    }
  }
  return groupGoalRuns(
    groupConsecutiveBackgroundTasks(
      groupConsecutiveDelegationStatus(
        dropEmptyInFlightToolCalls(
          dropHiddenFeedbackChecks(dropPlanTextDuplicatedByPlanCard(out))
        )
      )
    ),
    isStreaming
  )
}

/** An assistant message as last built, with the parts it was built from. */
interface AssistantEntry {
  raw: AdaptedContentPart[]
  live: boolean
  timing: TurnTiming | null
  stats: ReplyStats | null
  message: AdaptedMessage
}

/**
 * How long a finished turn ran, as its items' timestamps tell: from the
 * first item's to the latest one's. What the reply's stats row shows beside
 * the usage and models of `AdaptContext.replyStats`.
 */
interface TurnTiming {
  durationMs: number
  completedAt: string
}

function turnTimingOf(view: TimelineTurnView): TurnTiming | null {
  if (view.live || view.turn?.stop_reason === undefined) return null
  let first = Infinity
  let last = -Infinity
  let completedAt: string | null = null
  for (const item of view.items) {
    // A switch after the turn is listed with it, however much later it was.
    if (!item.at || item.type === "segment_boundary") continue
    const at = Date.parse(item.at)
    if (Number.isNaN(at)) continue
    if (at < first) first = at
    if (at > last) {
      last = at
      completedAt = item.at
    }
  }
  if (completedAt === null || last <= first) return null
  return { durationMs: last - first, completedAt }
}

function sameTiming(a: TurnTiming | null, b: TurnTiming | null): boolean {
  return (
    a === b ||
    (a !== null &&
      b !== null &&
      a.durationMs === b.durationMs &&
      a.completedAt === b.completedAt)
  )
}

/** How many assistant messages the adapter remembers by id. */
const ASSISTANT_CACHE_LIMIT = 512

interface AdaptCaches {
  parts: ItemPartsCache
  messages: MessageCache
  assistants: Map<string, AssistantEntry>
}

function sameParts(
  a: readonly AdaptedContentPart[],
  b: readonly AdaptedContentPart[]
): boolean {
  if (a === b) return true
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false
  }
  return true
}

function sameIds(
  a: readonly ItemId[] | undefined,
  b: readonly ItemId[]
): boolean {
  const left = a ?? []
  if (left.length !== b.length) return false
  return left.every((id, i) => id === b[i])
}

/**
 * The assistant message for a stretch of items: the one built last time when
 * it was built from the same parts (a turn that changed elsewhere — a later
 * reply streaming — keeps its earlier replies' objects), else a new one.
 */
function assistantMessage(
  first: Item,
  raw: AdaptedContentPart[],
  trimmedIds: ItemId[],
  live: boolean,
  timing: TurnTiming | null,
  stats: ReplyStats | null,
  caches: AdaptCaches | null
): AdaptedMessage {
  const cached = caches?.assistants.get(first.id)
  if (
    cached &&
    cached.live === live &&
    sameTiming(cached.timing, timing) &&
    cached.stats === stats &&
    sameParts(cached.raw, raw) &&
    sameIds(cached.message.trimmedItemIds, trimmedIds)
  ) {
    return cached.message
  }
  const message: AdaptedMessage = {
    id: first.id,
    role: "assistant",
    content: finishAssistantParts(raw, live),
    timestamp: first.at ?? "",
  }
  if (trimmedIds.length > 0) message.trimmedItemIds = trimmedIds
  if (timing) {
    message.duration_ms = timing.durationMs
    message.completed_at = timing.completedAt
  }
  if (stats?.usage) message.usage = stats.usage
  if (stats?.models?.length) {
    message.model = stats.models[0]
    if (stats.models.length > 1) message.models = stats.models
  }
  if (caches) {
    const { assistants } = caches
    assistants.delete(first.id)
    assistants.set(first.id, { raw, live, timing, stats, message })
    if (assistants.size > ASSISTANT_CACHE_LIMIT) {
      const oldest = assistants.keys().next().value
      if (oldest !== undefined) assistants.delete(oldest)
    }
  }
  return message
}

function adaptTurnItems(
  view: TimelineTurnView,
  ctx: AdaptContext,
  caches: AdaptCaches | null
): AdaptedMessage[] {
  const layout = layoutTurn(view.items)
  const messageCache = caches?.messages ?? null
  // Built in order; a reply is built once the turn is read to its end, so
  // the last one can carry the turn's timing.
  type Slot =
    | { message: AdaptedMessage }
    | {
        first: Item
        parts: AdaptedContentPart[]
        trimmedIds: ItemId[]
        stats: ReplyStats | null
      }
  const slots: Slot[] = []
  let parts: AdaptedContentPart[] = []
  let first: Item | null = null
  let trimmedIds: ItemId[] = []
  let stats: ReplyStats | null = null
  // Notices told since the reply's last part.
  let told: NoticeItem[] = []

  const pushLine = (item: Item) => {
    const message = cachedMessage(item, ctx.text, messageCache, () =>
      adaptSystemItem(item)
    )
    if (message) slots.push({ message })
  }
  // A notice told while the agent replies is a line of that reply: it ends
  // nothing, and the steps after it go on in the same reply. One that nothing
  // followed stands below the reply, once that is over.
  const joinTold = () => {
    for (const item of told) {
      parts = parts.concat(
        itemParts(item, NO_ITEMS, layout, ctx, caches?.parts ?? null)
      )
    }
    told = []
  }
  const flush = () => {
    if (view.live) joinTold()
    if (first) slots.push({ first, parts, trimmedIds, stats })
    told.forEach(pushLine)
    told = []
    parts = []
    first = null
    trimmedIds = []
    stats = null
  }

  const { coming } = view
  if (coming) {
    const message = cachedMessage(coming, ctx.text, messageCache, () =>
      adaptComingSwitch(`${view.key}:switch`, coming)
    )
    if (message) slots.push({ message })
  }

  for (const item of layout.top) {
    if (
      item.type === "user_message" &&
      // What became of the agents it set to work is a step of the reply.
      itemParts(item, NO_ITEMS, layout, ctx, caches?.parts ?? null).length === 0
    ) {
      flush()
      const message = cachedMessage(item, ctx.text, messageCache, () =>
        adaptUserMessage(item, ctx.text)
      )
      if (message) slots.push({ message })
      continue
    }
    if (item.type === "notice" && first !== null) {
      told.push(item)
      continue
    }
    if (
      item.type === "notice" ||
      item.type === "error" ||
      item.type === "segment_boundary"
    ) {
      flush()
      pushLine(item)
      continue
    }
    const nested = layout.nested.get(item.id) ?? NO_ITEMS
    const itemOut = itemParts(item, nested, layout, ctx, caches?.parts ?? null)
    if (ctx.trimmed && ctx.trimmed.size > 0) {
      if (ctx.trimmed.has(item.id)) trimmedIds.push(item.id)
      for (const child of nested) {
        if (ctx.trimmed.has(child.id)) trimmedIds.push(child.id)
      }
    }
    // Also of an item that draws nothing: it is the reply's all the same.
    if (!view.live) stats = ctx.replyStats?.get(item.id) ?? stats
    if (itemOut.length === 0) continue
    first ??= item
    joinTold()
    parts = parts.length === 0 ? itemOut : parts.concat(itemOut)
  }
  flush()

  let lastReply = -1
  slots.forEach((slot, i) => {
    if ("first" in slot) lastReply = i
  })
  const timing = lastReply >= 0 ? turnTimingOf(view) : null
  return slots.map((slot, i) =>
    "message" in slot
      ? slot.message
      : assistantMessage(
          slot.first,
          slot.parts,
          slot.trimmedIds,
          // Only the turn's last reply is still being written: one it went on
          // after (a message sent into it, a failure) is over.
          view.live && i === lastReply,
          i === lastReply ? timing : null,
          slot.stats,
          caches
        )
  )
}

/**
 * One turn's messages: each user message, the reply between them (one
 * assistant message per stretch of agent items) and the system lines (notices,
 * failures, moves). The last reply of a turn still being written
 * (`view.live`) streams its last thought or plan and keeps an unfinished goal
 * running.
 */
export function adaptTimelineTurn(
  view: TimelineTurnView,
  ctx: AdaptContext
): AdaptedMessage[] {
  return adaptTurnItems(view, ctx, null)
}

export interface TimelineAdapter {
  /**
   * The turn's messages, the same array for the same view object (and the
   * same text, trimmed items and reply stats). Within a turn that changed, an
   * item that did not keeps its parts, and a user message or a system line its
   * message.
   */
  adapt(view: TimelineTurnView, ctx: AdaptContext): AdaptedMessage[]
}

/** The trimmed ones of these items, as a string the caches can compare. */
function trimmedKeyOf(
  items: readonly Item[],
  trimmed: ReadonlySet<ItemId> | undefined
): string {
  if (!trimmed || trimmed.size === 0) return ""
  let key = ""
  for (const item of items) {
    if (trimmed.has(item.id)) key += `${item.id}\u0000`
  }
  return key
}

/**
 * A stateful adapter that caches per view, per item and per message. Intended
 * to live as long as a chat view — instantiate once (`useState`) so the cache
 * survives the re-renders streaming causes. The store keeps a view object
 * while its turn is unchanged and an item object while the item is, so the
 * caches are keyed by identity and need no clearing.
 */
export function createTimelineAdapter(): TimelineAdapter {
  const byView = new WeakMap<
    TimelineTurnView,
    {
      text: AdapterMessageText
      trimmedKey: string
      replyStats: AdaptContext["replyStats"]
      out: AdaptedMessage[]
    }
  >()
  const caches: AdaptCaches = {
    parts: new WeakMap(),
    messages: new WeakMap(),
    assistants: new Map(),
  }
  return {
    adapt(view, ctx) {
      const trimmedKey = trimmedKeyOf(view.items, ctx.trimmed)
      const cached = byView.get(view)
      if (
        cached &&
        cached.text === ctx.text &&
        cached.trimmedKey === trimmedKey &&
        cached.replyStats === ctx.replyStats
      ) {
        return cached.out
      }
      const out = adaptTurnItems(view, ctx, caches)
      const { text, replyStats } = ctx
      byView.set(view, { text, trimmedKey, replyStats, out })
      return out
    },
  }
}
