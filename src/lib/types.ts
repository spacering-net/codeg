import type { InstanceId, Origin } from "@/lib/extensions/types.gen"

/** The built-in agents codeg ships hand-written support for. */
export type BuiltinAgentType =
  | "claude_code"
  | "codex"
  | "open_code"
  | "gemini"
  | "open_claw"
  | "cline"
  | "hermes"
  | "code_buddy"
  | "kimi_code"
  | "minimax_code"
  | "pi"
  | "grok"
  | "cursor"
  | "deepseek"
  | "qoder"
  | "antigravity"
  | "kiro"
  | "zcode"
  | "trae"
  | "command_code"

/**
 * Which agent backs a conversation.
 *
 * Open-ended on purpose: besides the built-ins, a user can register any ACP
 * agent, which arrives as `custom:<registry-id>` (mirrors Rust's
 * `AgentType::Custom`). The `(string & {})` arm keeps editor autocomplete for
 * the built-ins while accepting those ids.
 *
 * Never index a `Record` with this directly — use `getAgentLabel` /
 * `getAgentColor`, which fall back for custom agents.
 */
export type AgentType = BuiltinAgentType | (string & {})

/** Wire prefix marking a custom (user-registered) ACP agent. */
export const CUSTOM_AGENT_PREFIX = "custom:"

/** True for a user-registered ACP agent. */
export function isCustomAgentType(agentType: AgentType): boolean {
  return agentType.startsWith(CUSTOM_AGENT_PREFIX)
}

/** The registry id behind `custom:<id>`, or `null` for a built-in. */
export function customAgentId(agentType: AgentType): string | null {
  return isCustomAgentType(agentType)
    ? agentType.slice(CUSTOM_AGENT_PREFIX.length)
    : null
}

export type AppErrorCode =
  | "invalid_input"
  | "configuration_missing"
  | "configuration_invalid"
  | "not_found"
  | "not_a_git_repository"
  | "already_exists"
  | "permission_denied"
  | "dependency_missing"
  | "network_error"
  | "authentication_failed"
  | "database_error"
  | "io_error"
  | "external_command_failed"
  | "window_operation_failed"
  | "task_execution_failed"
  | (string & {})

export interface AppCommandError {
  code: AppErrorCode
  message: string
  detail?: string | null
  /** Optional dotted i18n key used to render a localized message. */
  i18n_key?: string | null
  /** Optional named parameters substituted into the localized template. */
  i18n_params?: Record<string, string> | null
}

export interface RemoteWorkspaceHeader {
  name: string
  value: string
}

export interface RemoteWorkspaceConnection {
  id: number
  name: string
  base_url: string
  token: string
  headers: RemoteWorkspaceHeader[]
  sort_order: number
  created_at: string
  updated_at: string
}

export interface RemoteWorkspaceConnectionInput {
  name: string
  baseUrl: string
  token: string
  headers: RemoteWorkspaceHeader[]
}

export interface ConversationSummary {
  id: string
  agent_type: AgentType
  folder_path: string | null
  folder_name: string | null
  title: string | null
  started_at: string
  ended_at: string | null
  message_count: number
  model: string | null
  git_branch: string | null
}

export type MessageRole = "user" | "assistant" | "system" | "tool"

export interface AgentToolCall {
  tool_name: string
  input_preview?: string | null
  output_preview?: string | null
  is_error: boolean
}

export interface AgentExecutionStats {
  agent_type?: string | null
  status?: string | null
  total_duration_ms?: number | null
  total_tokens?: number | null
  total_tool_use_count?: number | null
  read_count?: number | null
  search_count?: number | null
  bash_count?: number | null
  edit_file_count?: number | null
  lines_added?: number | null
  lines_removed?: number | null
  other_tool_count?: number | null
  tool_calls?: AgentToolCall[]
  /** The child's thinking/text/tool activity in arrival order, from the same
   *  transcript pass that produced `tool_calls` (Rust mirror:
   *  `AgentExecutionStats.timeline`; a `tool_call` entry's `childIndex`
   *  anchors into `tool_calls` at the same ordinal). Lets the settled card
   *  replay the child's mixed timeline when the live transcript is gone. */
  timeline?: AgentTranscriptEntry[]
  /** What the child's task file filed as its outcome (Qoder): for a
   *  `status: "completed"` run, its final report, recovered after the parent
   *  turn died before the async result was delivered (the card's tool_result
   *  is then an error); other statuses file an error message or a
   *  placeholder. Rendered ONLY on an errored card whose `status` is
   *  `completed` — a normally completed async child delivered its result via
   *  the notification turn, so this field stays invisible there (display
   *  policy lives in the card, parsers attach it blindly). */
  recovered_result?: string
  /** The child's own session id, when the sub-agent ran as a standalone session
   *  on disk instead of as chunks folded into the parent (Grok: every
   *  `spawn_subagent` child). Drives the Agent card's "open the sub-agent's
   *  session" action — `getConversation` resolves it even though the session is
   *  hidden from the sidebar. Absent for every other agent. */
  child_session_id?: string | null
}

/**
 * One entry of a subagent transcript. Two data sources share this shape: the
 * LIVE channel (a running capsule's stream; entries arrive pre-merged — the
 * reducer/backend split blocks only at kind/attribution boundaries, so
 * consecutive same-kind chunks of one subagent are a single growing entry)
 * and history (`AgentExecutionStats.timeline`, parsed from the child's own
 * JSONL by the Rust parsers — one entry per thinking/text/tool block, in
 * arrival order).
 */
export type AgentTranscriptEntry =
  | { type: "text" | "thinking"; text: string }
  | {
      /**
       * A marker into the mixed timeline: the child's OWN tool call, keeping
       * its chronological position among the prose around it. `childIndex` is
       * the call's ordinal among this parent's children — `agent_stats.
       * tool_calls` carries no ids, and both lists are appended in the same
       * arrival pass, so the ordinal is exact.
       */
      type: "tool_call"
      childIndex: number
    }

/**
 * Image payload shared across `ContentBlock::Image` /
 * `ContentBlock::ImageGeneration` / ACP wire `ToolCallImageInfo`. Mirror of
 * Rust `models::message::ImageData`.
 */
export interface ImageData {
  data: string
  mime_type: string
  uri?: string | null
}

export type ContentBlock =
  | { type: "text"; text: string }
  | {
      type: "image"
      data: string
      mime_type: string
      uri?: string | null
    }
  | {
      /**
       * codex-acp v0.14+ image generation. Distinct from `image` because
       * codex-acp positions image generation as a first-class
       * `ToolCall(title="Image generation")` carrying revised_prompt + image.
       * Rendered with the dedicated `<GeneratedImagesBlock>` component, not
       * mixed with regular tool-call cards.
       *
       * Singular `image` (not array): codex-acp emits exactly one image per
       * `ToolCall`. Multi-image turns produce N separate ToolCalls. `null`
       * during the in-flight placeholder window between
       * `ImageGenerationBegin` and `ImageGenerationEnd`.
       *
       * `status` mirrors the underlying ToolCallStatus during live streaming
       * so the renderer can distinguish in-flight vs. failed when no image
       * arrives. Absent on Rust-emitted blocks (JSONL replay only emits
       * blocks with a present image, so absence is treated as success).
       */
      type: "image_generation"
      revised_prompt?: string | null
      image?: ImageData | null
      status?: ToolCallStatus | null
      /** Real tool/page name when this card is not Codex image generation. */
      label?: string | null
      /**
       * Text an ordinary tool returned next to its image. Never a prompt: that
       * is `revised_prompt`, which only image generation sets.
       */
      output_text?: string | null
    }
  | {
      type: "tool_use"
      tool_use_id: string | null
      tool_name: string
      input_preview: string | null
      /**
       * ACP tool-call status when known. Live and promoted turns forward it
       * from `ToolCallInfo.status` in `buildStreamingTurnsFromLiveMessage`;
       * DB-persisted rows omit it (`undefined`). Lets the render layer tell a
       * still-unsettled orphan (interrupted/retried arg-less call promoted into
       * `localTurns`) from a completed no-op. See `dropEmptyInFlightToolCalls`.
       */
      status?: string | null
      /**
       * ACP extensibility metadata for this tool call. Opaque pass-through
       * — both the live snapshot (`ToolCallState.meta`) and the persisted
       * message-row variant carry the same shape. Delegation writes
       * `meta["codeg.delegation"] = { status, child_connection_id,
       * child_conversation_id, error_code? }` here.
       */
      meta?: Record<string, unknown> | null
    }
  | {
      type: "tool_result"
      tool_use_id: string | null
      output_preview: string | null
      is_error: boolean
      agent_stats?: AgentExecutionStats | null
      /**
       * Images returned in a tool result (e.g. Claude Code's `Read` of a
       * PNG/JPEG, or a multi-page PDF read returning one image per page).
       * Mirror of Rust `ContentBlock::ToolResult.images`. The adapter renders
       * these in-position as `generated-image` cards so the historical (JSONL
       * replay) path matches the live ACP stream — which surfaces the same
       * bytes via `ToolCallInfo.images` and an `image_generation` block.
       * Absent/empty for the common text-only tool result.
       */
      images?: ImageData[] | null
      /**
       * The exit code of a command call's process, when the transcript keeps
       * it as a field (pi, Cursor, Antigravity). Mirror of Rust
       * `ContentBlock::ToolResult.exit_code`; absent means unknown, and the
       * code is read from the output text instead.
       */
      exit_code?: number | null
      /**
       * LIVE-stream data: the in-flight transcript of a native subagent —
       * a marker per child tool call, plus (Claude Code only) the text/
       * thinking chunks attributed to this Agent tool call via
       * `_meta.claudeCode.parentToolUseId` (claude-agent-acp ≥0.63) —
       * rendered inside the live Agent capsule. Still attached at settle so
       * the finished card keeps the interleaved order it showed live; once
       * history reloads from disk, the parsed `agent_stats.timeline` takes
       * over as the card's timeline source.
       */
      agent_transcript?: AgentTranscriptEntry[] | null
    }
  | { type: "thinking"; text: string }
  /**
   * The turn FAILED, in the agent's own words. Mirror of Rust
   * `ContentBlock::TurnError`: a parser puts it alone in a `system` turn
   * closing the round, and the live stream does the same with the failure the
   * adapter reported (`buildStreamingTurnsFromLiveMessage`). Drawn as one muted
   * line, never as a reply.
   */
  | { type: "turn_error"; message: string }
  /**
   * Frontend-only, LIVE-stream synthetic block. It is NEVER persisted and
   * NEVER emitted by the Rust JSONL parsers — the persisted plan path is a
   * `TodoWrite` tool_use block. It exists purely so a live plan can survive
   * `buildStreamingTurnsFromLiveMessage` → `adaptContentBlock` without being
   * down-converted into a `thinking`/reasoning block. Mirrors the reducer's
   * `LiveContentBlock` plan variant in `acp-connections-context.tsx` (NOT the
   * `kind`-tagged snapshot type lower in this file). Because it is live-only,
   * persistence/export switches over `ContentBlock` never receive it.
   */
  | { type: "plan"; entries: PlanEntryInfo[] }

export type TurnRole = "user" | "assistant" | "system"

export interface TurnUsage {
  input_tokens: number
  output_tokens: number
  cache_creation_input_tokens: number
  cache_read_input_tokens: number
}

export interface SessionStats {
  total_usage: TurnUsage | null
  total_tokens?: number | null
  total_duration_ms: number
  context_window_used_tokens?: number | null
  context_window_max_tokens?: number | null
  context_window_usage_percent?: number | null
}

export interface MessageTurn {
  id: string
  role: TurnRole
  blocks: ContentBlock[]
  timestamp: string
  usage?: TurnUsage | null
  duration_ms?: number | null
  model?: string | null
  /** Wall-clock completion time (ISO). Each Rust parser sets this to its
   * own end-marker (e.g. OpenCode's `time.completed`, or just the event-log
   * `timestamp` for agents that log post-generation). Notably this is NOT
   * `timestamp + duration_ms` — those two fields encode unrelated spans in
   * most parsers. */
  completed_at?: string | null
  /** The id the AGENT knows this turn's message by, when codeg can name it the
   * same way the agent does — `id` above is positional (`turn-3`) and names
   * nothing an agent could look up.
   *
   * Present only where the turn can be a fork point ("fork from here"), which
   * includes Codex, Claude and DeepSeek assistant turns. A transcript without
   * an id can still fork by a content fingerprint, resolved in the backend, so
   * never gate the fork affordance on this. */
  agent_message_id?: string | null
  /** CLIENT-ONLY, never on the wire. The id the PARSER gave this turn.
   *
   * A turn produced in the current session is named
   * `live-<conversationId>-<liveMessageId>` by `buildStreamingTurnsFromLiveMessage`
   * and keeps that name after it settles into `localTurns`. The backend has
   * never heard of it — it resolves turns against a fresh parse, whose turns are
   * `turn-N` — so asking the backend to act on "this turn" by its live id
   * silently finds nothing. "Fork from here" hit exactly that: it degraded to a
   * tail fork, and the forked session came out identical to its parent.
   *
   * Backfilled by the post-turn reparse (`computeTurnMetadataPatches`), which
   * already aligns parsed turns onto local ones to fill in usage/duration.
   * Absent on turns that came from the parser to begin with — those already ARE
   * `turn-N` — so read it as `turn.source_turn_id ?? turn.id`. */
  source_turn_id?: string | null
  /** The send id of a prompt an extension rewrote (plan §7.3 "display"),
   *  read back from its `send-ref` frame by the parser. Only on user turns,
   *  and only when the frame survived; the original is looked up by it
   *  (`acp_get_prompt_original`). */
  send_id?: string | null
  /** Text an extension appended that the agent's history kept as plain text
   *  (its adapter did not keep the frame), lifted out of the user turn and
   *  shown under it as "added by the extension". */
  extension_appended?: ExtensionAppendedText[]
}

/** One piece of `MessageTurn.extension_appended` (Rust
 *  `ExtensionAppendedText`). */
export interface ExtensionAppendedText {
  /** The extension's instance id (`acme.board`, `dev:acme.board`). */
  extension: InstanceId
  text: string
}

export interface ConversationDetail {
  summary: ConversationSummary
  turns: MessageTurn[]
  session_stats?: SessionStats | null
  /**
   * Byte length of the source transcript this parse consumed (Claude only;
   * absent elsewhere). Retires background-overlay turns whose
   * `background_activity` watermark it has caught up to — see
   * `BackgroundOverlayEntry` in the conversation runtime store.
   */
  transcript_watermark?: number | null
}

export interface FolderInfo {
  path: string
  name: string
  agent_types: AgentType[]
  conversation_count: number
}

export interface AgentConversationCount {
  agent_type: AgentType
  conversation_count: number
}

export interface AgentStats {
  total_conversations: number
  total_messages: number
  by_agent: AgentConversationCount[]
}

export interface SidebarData {
  folders: FolderInfo[]
  stats: AgentStats
}

export interface FolderHistoryEntry {
  id: number
  path: string
  name: string
  last_opened_at: string
}

export interface FolderDetail {
  id: number
  name: string
  path: string
  git_branch: string | null
  default_agent_type: AgentType | null
  last_opened_at: string
  sort_order: number
  color: string
  /**
   * Root folder this one was created under (worktree folders only); null for
   * top-level folders. Flattened — a worktree of a worktree still points at the
   * original root. Drives the sidebar merge and worktree-branch detection.
   */
  parent_id: number | null
  /**
   * Folder classification. `chat` folders back folderless chat-mode
   * conversations: kept in `allFolders` so cwd / active-folder resolve, but
   * hidden from user-facing folder lists; their conversations route to the
   * sidebar "Chat" group and folder-bound chrome is hidden while one is active.
   */
  kind: FolderKind
  /**
   * User-supplied display alias, or null when unset. When present, the sidebar
   * folder header and conversation header render `alias [name]`
   * (see `formatFolderLabelWithAlias`). Display-only — never used for the
   * folder's real `path`/`id`.
   */
  alias: string | null
  /**
   * Sidebar folder group this folder sits in, or null for top level. Purely a
   * sidebar-organisation concept: never consulted for cwd, agent or
   * conversation resolution. Always null on worktree children — they follow
   * their repo, which is what carries the whole family into a group.
   *
   * May name a group that no longer exists (deleted in another window between
   * this snapshot and the group list's); `buildSidebarLayout` falls such a
   * folder back to the top level rather than hiding it.
   */
  group_id: number | null
}

/**
 * A sidebar folder group: a named, optionally colored band that holds folders.
 * Groups never nest and never hold conversations directly.
 *
 * `sort_order` is its position among TOP-LEVEL siblings, sharing one numeric
 * space with the `sort_order` of ungrouped folders — that shared sequence is
 * what lets groups and loose folders interleave in a single list.
 */
export interface FolderGroupDetail {
  id: number
  name: string
  /**
   * A {@link FolderThemeColor} value, or `"inherit"` for the app theme. Tints
   * only the group's own header row; member folders keep their own color.
   */
  color: string
  sort_order: number
}

/** Which kind of sidebar entry a {@link SidebarLayoutEntry} names. */
export type SidebarEntryKind = "folder" | "group"

/**
 * One row of the sidebar's desired layout, as submitted after a drag. The
 * client sends the COMPLETE visible layout — the top-level sequence followed by
 * each group's members, in render order — and the backend assigns `sort_order`
 * from a per-container counter. Positional, so the client never computes
 * `sort_order` values itself; idempotent, so a replay is a no-op.
 */
export interface SidebarLayoutEntry {
  kind: SidebarEntryKind
  id: number
  /** Only meaningful for `folder` entries: the group it lands in, or null for
   *  top level. Always null for `group` entries — groups never nest. */
  groupId: number | null
}

/**
 * Payload for the global `folder-group://changed` side-channel. Group CRUD
 * carries its detail so clients apply it without a re-fetch; `layout` carries
 * nothing on purpose — one drag rewrites `group_id`/`sort_order` across every
 * visible folder, so a single "re-read both lists" nudge is smaller and
 * order-independent compared to a burst of per-row upserts. Mirrors the Rust
 * `FolderGroupChange` (serde `tag = "kind"`).
 */
export type FolderGroupChange =
  | { kind: "upsert"; group: FolderGroupDetail }
  | { kind: "deleted"; id: number }
  | { kind: "layout" }

export const FOLDER_GROUP_CHANGED_EVENT = "folder-group://changed"

/**
 * A conversation tag: a label (name + one colour) the user can put on
 * conversations, several per conversation.
 *
 * `folder_id` is the tag's scope: `null` for a GLOBAL tag, offered on every
 * conversation (chat-mode ones included); otherwise the ROOT folder that owns
 * it, offered only on that folder's conversations and its worktrees'. A
 * worktree child never owns tags — creating one there lands on its root.
 *
 * `color` is always a normalized `#rrggbb`; both theme treatments are derived
 * from it (see `tagChipStyle`). `sort_order` is the position within the scope.
 */
export interface ConversationTagDetail {
  id: number
  folder_id: number | null
  name: string
  color: string
  sort_order: number
}

/**
 * The branch tag: every conversation's `git_branch` drawn as a chip beside its
 * tags — whether at all, and in which colour (normalized `#rrggbb`). One
 * setting for the whole app. Mirrors the Rust `ConversationBranchTag`.
 */
export interface ConversationBranchTag {
  enabled: boolean
  color: string
}

/**
 * Payload for `conversation-tag://changed` — tag DEFINITIONS, plus the branch
 * tag setting. Which tags a conversation carries rides on
 * `conversation://changed` instead (the summary's `tag_ids`). `reordered`
 * carries nothing on purpose: re-read the list. Mirrors the Rust
 * `ConversationTagChange` (serde `tag = "kind"`).
 */
export type ConversationTagChange =
  | { kind: "upsert"; tag: ConversationTagDetail }
  | { kind: "deleted"; id: number }
  | { kind: "reordered" }
  | { kind: "branch_tag"; setting: ConversationBranchTag }

export const CONVERSATION_TAG_CHANGED_EVENT = "conversation-tag://changed"

/**
 * Result of `createChatConversation`: the new conversation id plus the hidden
 * chat folder backing it, so the caller can drop the folder straight into
 * `allFolders` (resolving cwd / active-folder) without a refetch.
 */
export interface CreateChatConversationResult {
  conversationId: number
  folderId: number
  folder: FolderDetail
}

/**
 * Result of `createChatDir`: a freshly created chat-mode scratch directory
 * (filesystem only — no DB rows). Used to connect ACP at a real cwd the instant
 * "no-folder mode" is selected; the conversation is still created lazily on the
 * first send, reusing this path.
 */
export interface CreateChatDirResult {
  path: string
}

export interface OpenedTab {
  id: number
  folder_id: number
  conversation_id: number | null
  agent_type: AgentType
  position: number
  is_active: boolean
  is_pinned: boolean
}

export interface DbConversationSummary {
  id: number
  folder_id: number
  title: string | null
  /** True once the user renamed this conversation by hand; the backend then
   *  stops auto-deriving its title from the session file. */
  title_locked: boolean
  agent_type: AgentType
  status: string
  /** Mirrors `conversation.kind` — drives sidebar visibility and grouping. */
  kind: ConversationKind
  model: string | null
  git_branch: string | null
  external_id: string | null
  message_count: number
  /** Number of direct, non-deleted delegation children (computed by the backend
   *  `fill_child_counts` aggregate). `child_count > 0` means this conversation is
   *  expandable into its sub-session subtree — drives the sidebar chevron. */
  child_count: number
  created_at: string
  updated_at: string
  /** When the user pinned this conversation (ISO string), or null if not pinned.
   *  Drives the sidebar's "Pinned" section (sorted by this descending); a pinned
   *  conversation is shown there instead of in its folder group. */
  pinned_at: string | null
  /** When the latest turn ended (Unix ms, server clock), or null before any
   *  turn ended. Reported back once seen (`markConversationRead`). Always on
   *  the wire; optional only for rows built locally (drafts, fixtures). */
  turn_ended_at?: number | null
  /** The read watermark: the `turn_ended_at` of the latest turn the user has
   *  seen. See `isUnread` (`@/lib/conversation-read`). */
  read_through_at?: number | null
  parent_id?: number | null
  parent_tool_use_id?: string | null
  delegation_call_id?: string | null
  /** The directory this conversation's session was recorded in, when that
   *  differs from its current folder's path: set when it was re-parented out of
   *  a removed worktree, or moved to another project by the user (a moved chat
   *  conversation remembers its scratch dir). Drives the "original working
   *  directory" line of the hover details. */
  origin_cwd?: string | null
  /** The assistant a delegation child ran as, and its name when the
   *  delegation started (off the child row's snapshot). Absent on every other
   *  row. Prefer the assistant store's current name when it knows the id. */
  assistant_id?: number
  assistant_name?: string
  /** The owner's assistant (`uid`) a delegation child or a piece of its
   *  work ran as. */
  bot_uid?: string
  /** Where the conversation was started from, when not the window: `"cli"`
   *  for a `codeg-cli` run. Absent on every other row; another value (from a
   *  newer build) is shown as nothing. */
  source?: string | null
  /**
   * Ids of the {@link ConversationTagDetail tags} on this conversation,
   * ascending. Absent when it has none (the backend omits an empty list). May
   * name a tag this client has already seen deleted — the tag-deleted broadcast
   * is not followed by per-conversation upserts — so always resolve ids against
   * the tag store and skip unknown ones rather than trusting the count.
   */
  tag_ids?: number[]
}

/** Payload for the global `conversation://changed` side-channel that keeps
 *  every client's sidebar list/status in sync across desktop + browsers.
 *  Mirrors the Rust `ConversationChange` enum (serde `tag = "kind"`). */
export type ConversationChange =
  | { kind: "upsert"; summary: DbConversationSummary }
  | { kind: "deleted"; id: number }
  | { kind: "status"; id: number; status: string }
  /** The read watermark moved forward (on this client or another). */
  | { kind: "read"; id: number; read_through_at: number }

export const CONVERSATION_CHANGED_EVENT = "conversation://changed"

/** Why `moveConversations` left a conversation where it was. Mirrors the Rust
 *  `MoveSkipReason`. */
export type MoveSkipReason =
  | "not_found"
  | "not_movable"
  | "already_there"
  | "task_owned"
  | "busy"
  | "conflict"
  | "target_unavailable"

/** Result of `moveConversations`: the root conversations moved (their
 *  delegation children moved with them) and, per conversation, why the rest
 *  were left alone. */
export interface MoveConversationsResult {
  moved: number[]
  skipped: { conversationId: number; reason: MoveSkipReason }[]
}

/** Payload for the global `folder://changed` side-channel. A folder created or
 *  updated headlessly — e.g. the automation engine minting a per-run worktree —
 *  reaches every client's workspace list so a conversation produced inside it can
 *  be grouped/rendered in the sidebar. `deleted` is its mirror image: a folder
 *  row that is gone for good (a work task's worktree, once removed from disk) is
 *  dropped from the list without waiting for a full refetch. Mirrors the Rust
 *  `FolderChange` enum (serde `tag = "kind"`). Distinct from
 *  `folder://open-in-workspace`, whose listener also opens + focuses a tab. */
export type FolderChange =
  | { kind: "upsert"; folder: FolderDetail }
  | { kind: "deleted"; id: number }

export const FOLDER_CHANGED_EVENT = "folder://changed"

/** Payload for `folder://links-changed`: a workspace folder's set of linked
 *  directories was created, renamed, repaired, or removed. Carries only the id
 *  — listeners re-fetch, so a dropped event self-heals on the next change.
 *  Mirrors the Rust `FolderLinksChanged`. */
export interface FolderLinksChanged {
  folder_id: number
}

export const FOLDER_LINKS_CHANGED_EVENT = "folder://links-changed"

/** Global side-channel announcing a live-feedback enable/disable (payload is
 *  `FeedbackSettings`). The settings UI runs in a separate window, so the
 *  conversation feedback bar converges on this backend broadcast rather than a
 *  frontend-only cache. Mirrors the Rust `FEEDBACK_SETTINGS_CHANGED_EVENT`. */
export const FEEDBACK_SETTINGS_CHANGED_EVENT = "feedback-settings://changed"

/** Global side-channel announcing a create-from-chat switch move (payload is
 *  `ChatAuthoringSettings`). Load-bearing rather than cosmetic: these two flags
 *  share one record and have two editors — the settings form, which writes the
 *  pair, and the status-bar codeg-mcp popover, which writes one key. Without
 *  this broadcast an open settings form keeps a stale value for the switch it
 *  did not touch and reverts it on the next save. Mirrors the Rust
 *  `CHAT_AUTHORING_SETTINGS_CHANGED_EVENT`. */
export const CHAT_AUTHORING_SETTINGS_CHANGED_EVENT =
  "chat-authoring-settings://changed"

/** Global side-channel announcing a browser-tools switch move (payload is
 *  `BrowserToolsSettings`). The same two-editor problem as
 *  [CHAT_AUTHORING_SETTINGS_CHANGED_EVENT], and for the same reason: the
 *  group and `browser_eval` are two keys of one record, the settings form
 *  writes the pair, and the status-bar codeg-mcp popover — which now carries
 *  both rows — writes one key. Mirrors the Rust
 *  `BROWSER_TOOLS_SETTINGS_CHANGED_EVENT`. */
export const BROWSER_TOOLS_SETTINGS_CHANGED_EVENT =
  "browser-tools-settings://changed"

/** Global side-channel announcing a delegation-settings write (payload is
 *  `DelegationSettings`). Same two-editor problem as
 *  [CHAT_AUTHORING_SETTINGS_CHANGED_EVENT]: the settings form writes all four
 *  keys, the status-bar codeg-mcp popover writes only `enabled`. Mirrors the
 *  Rust `DELEGATION_SETTINGS_CHANGED_EVENT`. */
export const DELEGATION_SETTINGS_CHANGED_EVENT = "delegation-settings://changed"

/** Payload for the global `tabs://changed` side-channel that keeps every
 *  client's open-tab set in sync across desktop + browsers. Mirrors the Rust
 *  `TabsChanged` struct. The full conversation-bound tab set is sent as a
 *  snapshot (idempotent apply); `is_active` marks the focused tab, which is
 *  mirrored across clients. `origin` is echoed so the originator ignores its
 *  own broadcast; the sentinel `"server"` marks cascade changes every client
 *  applies. */
export interface TabsChanged {
  version: number
  origin: string
  tabs: OpenedTab[]
}

export const TABS_CHANGED_EVENT = "tabs://changed"

/** Response of `list_opened_tabs`: the persisted set + current workspace tab
 *  version (clients seed their compare-and-set / echo logic from it). */
export interface OpenedTabsSnapshot {
  items: OpenedTab[]
  version: number
}

/** Response of the `save_opened_tabs` compare-and-set. When `accepted` is false
 *  the save was stale (another client won) and `tabs` is the current truth to
 *  reconcile against. */
export interface SaveTabsOutcome {
  accepted: boolean
  version: number
  tabs: OpenedTab[]
}

export interface ImportResult {
  imported: number
  updated: number
  skipped: number
  /** Soft-deleted conversations this import brought back. Only ever non-zero
   *  for the picker, which imports sessions the user checked one by one. */
  restored: number
}

/** Mirrors Rust `ScanSessionStatus` — how one locally-discovered session
 *  reconciles against the DB by `(external_id, agent_type)`. `deleted` means
 *  only soft-deleted rows exist — deletion is a soft delete, so importing such
 *  a session RESTORES the existing row (id, history and all) instead of
 *  inserting a second one. The picker gates that behind an explicit
 *  "include deleted" opt-in so a select-all can never mass-resurrect. */
export type ScanSessionStatus = "new" | "imported" | "deleted"

/** Mirrors Rust `ScanSession`: one locally-discovered agent session in the
 *  import-picker scan. */
export interface ScanSession {
  external_id: string
  agent_type: AgentType
  title: string | null
  started_at: string
  ended_at: string | null
  message_count: number
  model: string | null
  git_branch: string | null
  status: ScanSessionStatus
}

/** Mirrors Rust `ScanFolder`: sessions sharing a normalize-matched cwd, plus
 *  how that path reconciles against the folder table. `exists_in_codeg: false`
 *  with a `folder_id` means the row is soft-deleted and import will reopen it. */
export interface ScanFolder {
  path: string
  name: string
  exists_in_codeg: boolean
  folder_id: number | null
  agent_types: AgentType[]
  sessions: ScanSession[]
}

/** Mirrors Rust `ScanResult` — response of `scan_importable_sessions`. */
export interface ScanResult {
  folders: ScanFolder[]
  /** Sessions with no cwd in their transcript — not importable, count only. */
  no_folder_count: number
  total_sessions: number
  importable_count: number
}

/** Mirrors Rust `SelectedSessionKey` (camelCase over the wire): identifies one
 *  scanned session for `import_selected_sessions`. */
export interface SelectedSessionKey {
  agentType: AgentType
  externalId: string
}

/** Mirrors Rust `ImportFolderOutcome`: per-folder tally of one batch import. */
export interface ImportFolderOutcome {
  path: string
  folder_id: number
  created: boolean
  imported: number
  updated: number
  skipped: number
  restored: number
}

/** Mirrors Rust `ImportSelectedResult` — response of
 *  `import_selected_sessions`. */
export interface ImportSelectedResult {
  imported: number
  updated: number
  skipped: number
  /** Soft-deleted conversations the user re-selected, brought back in place. */
  restored: number
  not_found: number
  failed: number
  created_folders: number
  folders: ImportFolderOutcome[]
  errors: string[]
}

/** Mirrors Rust `ImportScanProgress` — payload of the per-agent
 *  `import-scan://progress` broadcast while `scan_importable_sessions` walks
 *  the local session stores. */
export interface ImportScanProgress {
  agent_type: AgentType
  done: number
  total: number
  session_count: number
}

export const IMPORT_SCAN_PROGRESS_EVENT = "import-scan://progress"

/** Payload of the one-shot `conversations://bulk-changed` nudge a batch import
 *  broadcasts on completion. Clients respond with a single full conversation
 *  refetch (covers inserted rows and refreshed titles alike) instead of
 *  applying thousands of per-row upserts. */
export interface ConversationsBulkChanged {
  imported: number
  updated: number
  folder_ids: number[]
}

export const CONVERSATIONS_BULK_CHANGED_EVENT = "conversations://bulk-changed"

// ─── Conversation canvas ───

/** What a canvas node is bound to. Mirrors the Rust `CanvasNodeKind`. */
export type CanvasNodeKind =
  | "folder"
  | "group"
  | "agent"
  | "conversation"
  | "custom"
  | "note"
  | "file"
  | "terminal"

/** One element on the conversation canvas. Mirrors the Rust `CanvasNode`:
 *  a binding region (folder / folder group / agent / single conversation), a
 *  hand-curated `custom` region, a sticky `note`, a read-only `file` card or a
 *  `terminal`. `folder_id` / `folder_group_id` / `conversation_id` / `path` are
 *  soft references — a binding whose target is gone renders as unresolved. */
export interface CanvasNode {
  id: number
  /** The canvas (`CanvasBoard.id`) this node sits on. Fixed for the node's
   *  life — which is what lets a client scope the global event stream to the
   *  one board it shows. */
  board_id: number
  kind: CanvasNodeKind
  folder_id: number | null
  /** kind=group: the sidebar folder group this region mirrors. */
  folder_group_id: number | null
  agent_type: string | null
  conversation_id: number | null
  /** kind=custom: pinned conversation ids in insertion order; `[]` otherwise. */
  member_ids: number[]
  title: string | null
  content: string | null
  /** kind=file: the document's absolute path. kind=terminal: the working
   *  directory its shell runs in. `null` for every other kind. */
  path: string | null
  color: string | null
  collapsed: boolean
  /**
   * Region grid shape. `0` on an axis means AUTO — columns are derived from the
   * region width, rows are capped by `MAX_VISIBLE_MEMBERS`. A non-zero value
   * pins that axis, which is what makes a resize step by whole cards. Always 0
   * on pinned cards and notes.
   */
  grid_columns: number
  grid_rows: number
  x: number
  y: number
  width: number
  height: number
  created_at: string
  updated_at: string
}

/** Response of `canvas_list_nodes`: one board's full node set plus the
 *  revision it was read at (single read transaction server-side). Seeds
 *  `lastRevision`. The revision is workspace-global, not per board. */
export interface CanvasSnapshot {
  /** The board `nodes` belongs to — echoed so an answer that arrives after the
   *  client switched boards can be recognised as someone else's. */
  board_id: number
  nodes: CanvasNode[]
  revision: number
}

/** Envelope of every canvas mutation: the result plus the revision its single
 *  broadcast event carries. Responses never advance `lastRevision` — the event
 *  stream is the only ordered channel (see canvas-store). */
export interface CanvasMutation<T> {
  value: T
  revision: number
}

export interface CanvasNodeMovePayload {
  id: number
  x: number
  y: number
}

/** Payload for the global `canvas://changed` side-channel: exactly one event
 *  per committed mutation, carrying a dense server revision. Payloads are
 *  full-state and idempotent, so every client — including the originator —
 *  applies them identically. Mirrors the Rust `CanvasChange` enum. */
export type CanvasChange =
  | { kind: "upsert"; node: CanvasNode; revision: number }
  | { kind: "moved"; moves: CanvasNodeMovePayload[]; revision: number }
  | { kind: "deleted"; id: number; revision: number }
  | {
      kind: "detached"
      removed_from: number | null
      node: CanvasNode
      revision: number
    }
  | {
      kind: "grouped"
      node: CanvasNode
      /** Pinned cards the new region absorbed, deleted in the same commit. */
      deleted_ids: number[]
      revision: number
    }
  | {
      kind: "pruned"
      deleted_ids: number[]
      updated: CanvasNode[]
      revision: number
    }

export const CANVAS_CHANGED_EVENT = "canvas://changed"

/** One canvas on the canvas list. Mirrors the Rust `CanvasBoard`. `name` is
 *  null until the user names it (render a localized "Untitled canvas"). */
export interface CanvasBoard {
  id: number
  name: string | null
  description: string | null
  /** Theme-preset color name (FolderThemeColor vocabulary), or null. */
  color: string | null
  created_at: string
  /** Last change to the board OR anything on it — node writes stamp it too,
   *  which is what the list is ordered by. */
  updated_at: string
}

/** One node's footprint on a board's list card. */
export interface CanvasBoardPreviewRect {
  kind: CanvasNodeKind
  x: number
  y: number
  width: number
  height: number
  color: string | null
}

/** Row of `canvas_list_boards`: the board plus what its card shows about the
 *  nodes on it. Mirrors the Rust `CanvasBoardSummary`. */
export interface CanvasBoardSummary {
  board: CanvasBoard
  node_count: number
  /** Terminal cards on the board — shells a board delete would stop. */
  terminal_count: number
  /** Largest-first footprints, capped server-side (a thumbnail, not a render). */
  preview: CanvasBoardPreviewRect[]
}

/** Payload of the `canvas-board://changed` side-channel: a board was created
 *  or edited (full row), or deleted. Mirrors the Rust `CanvasBoardChange`. */
export type CanvasBoardChange =
  | { kind: "upsert"; board: CanvasBoard }
  | { kind: "deleted"; id: number }

export const CANVAS_BOARD_CHANGED_EVENT = "canvas-board://changed"

export interface DbConversationDetail {
  summary: DbConversationSummary
  turns: MessageTurn[]
  session_stats?: SessionStats | null
  /** See `ConversationDetail.transcript_watermark` (threaded through the DB
   *  fetch path from the same parser detail). */
  transcript_watermark?: number | null
  /**
   * Id of the persisted user turn the backend identified as the in-flight prompt
   * (present only while a turn is running on this conversation's connection). The
   * timeline uses it to locate — and, while the live reply is in hand, hide — the
   * partial assistant turn some agents (OpenCode, Gemini) persist after the prompt
   * mid-stream, which would otherwise double-render against the live reply.
   */
  in_flight_user_turn_id?: string | null
  /**
   * Turn-window metadata, present only when the request asked for a window
   * (`tailTurns`/`fromIndex`); their absence marks a legacy full response
   * (old server) and disables windowed merging. `turns` then holds
   * `full[turns_offset..]` while every other field still describes the full
   * transcript. See `src/lib/turn-window.ts` for the derivation helpers.
   */
  turns_offset?: number | null
  turns_total?: number | null
  /** Assistant turns in `full[0..turns_offset)` (baseline globalization). */
  assistant_turns_before_offset?: number | null
  /**
   * User turns in `full[0..turns_offset)`: the messages above the loaded
   * window, which the message navigator counts without loading them. Absent
   * from servers that predate the navigator outline
   * (`getFolderConversationOutline`), so it doubles as that capability flag.
   */
  user_turns_before_offset?: number | null
  /**
   * Structural fingerprint of `full[0..turns_offset)` as a fixed-width 16-hex
   * string (a raw u64 JSON number would be rounded past 2^53-1). Compared on
   * window refreshes to detect prefix rewrites (compaction), and used as the
   * seed for client-side chain extension.
   */
  prefix_hash?: string | null
  /**
   * Max timestamp across `full[0..turns_offset)`; absent when the window
   * covers the whole transcript. A background overlay turn may only be
   * retired by the watermark rule when its timestamp is STRICTLY greater
   * than this bound (its persisted twin is then provably inside the window).
   */
  uncovered_prefix_max_ts?: string | null
}

/** One page of older history for reverse infinite scroll:
 *  `full[turns_offset .. turns_offset + turns.length)`. */
export interface ConversationTurnsPage {
  turns: MessageTurn[]
  turns_offset: number
  turns_total: number
  assistant_turns_before_offset: number
  /** User turns in `full[0..turns_offset)`; absent from older servers. */
  user_turns_before_offset?: number | null
  /** H(0..turns_offset) — adopted as the window fingerprint after a prepend. */
  prefix_hash: string
  /** H(0..min(beforeIndex, total)) — must equal the client's current window
   *  fingerprint for the page to legally join the loaded window. */
  prefix_hash_before_index: string
  uncovered_prefix_max_ts?: string | null
}

/**
 * The message navigator's outline of the history above the loaded window:
 * `full[0..min(beforeIndex, total))`, one entry per turn (`turns[i]` is
 * global turn `i`), each cut down by the backend to what
 * `extractSessionFilesGrouped` reads — so it indexes exactly like the full
 * turns would. Ids, roles and timestamps are kept, so any prefix of it can be
 * fingerprinted and checked against the window before it is used.
 */
export interface ConversationOutline {
  turns: MessageTurn[]
  turns_total: number
  /** H(0..turns.length). */
  prefix_hash: string
}

export type ConversationStatus =
  | "in_progress"
  | "pending_review"
  | "completed"
  | "cancelled"

/** Mirrors Rust `ConversationKind` (src-tauri/crates/codeg-db-schema/src/db/entities/conversation.rs).
 *  `loop` rows belong to the Loop Engineering workbench and never appear in
 *  the sidebar list; `delegate` rows nest under their parent's tool-call view;
 *  `personal` rows are the personal agent's own session segments, shown on its
 *  page only; `ask` rows ("ask about this selection") nest under the
 *  conversation they were asked from (`parent_id`) and are listed in its
 *  Session Details; `check` rows — the personal agent checking a message of a
 *  conversation ("is this right?") — nest and are listed the same way under
 *  the conversation the message is in. */
export type ConversationKind =
  | "regular"
  | "chat"
  | "loop"
  | "delegate"
  | "personal"
  | "ask"
  | "check"
  | "btw"

// ─── The phone UI's inbox (`get_inbox_summary`, `inbox://changed`) ─────

/** Where an inbox row goes, in order of priority. */
export type InboxBucket = "needs_you" | "running" | "cancelled" | "done"

/** What a needs-you row waits on. */
export interface InboxBlocking {
  kind: "permission" | "question" | "plan" | (string & {})
  /** The command a permission would run, the question, the plan's first
   *  line. */
  preview: string
  since: string
  /** The delegation sub-session that waits, when not the row's own. */
  child_conversation_id?: number
}

export interface InboxItem {
  conversation_id: number
  folder_id: number
  agent_type: AgentType
  kind: ConversationKind
  title: string | null
  bucket: InboxBucket
  blocking: InboxBlocking | null
  running_since: string | null
  /** Further waits behind the one in `blocking`. */
  pending_count: number
  /** Delegation sub-sessions running or waiting right now. */
  child_count: number
  unread: boolean
  /** Why the ended turn failed, while its connection can still say. */
  last_error: string | null
  turn_ended_at: number | null
  updated_at: string
}

export interface InboxCounts {
  needs_you: number
  running: number
  cancelled: number
  done: number
  /** The tab's badge: needs_you + cancelled. */
  badge: number
}

export interface InboxSummary {
  items: InboxItem[]
  counts: InboxCounts
}

/** Mirrors Rust `FolderKind` (src-tauri/crates/codeg-db-schema/src/db/entities/folder.rs).
 *  `personal` is the personal agent's working directory: hidden everywhere,
 *  like `chat`. `loop_worktree` is reserved for M2+ — add it here when the
 *  variant lands. */
export type FolderKind = "regular" | "chat" | "personal"

export const STATUS_ORDER: ConversationStatus[] = [
  "in_progress",
  "pending_review",
  "completed",
  "cancelled",
]

export const STATUS_LABELS: Record<ConversationStatus, string> = {
  in_progress: "In Progress",
  pending_review: "Review",
  completed: "Completed",
  cancelled: "Cancelled",
}

export const STATUS_COLORS: Record<ConversationStatus, string> = {
  in_progress: "bg-yellow-400",
  pending_review: "bg-blue-500",
  completed: "bg-green-500",
  cancelled: "bg-red-500",
}

export const AGENT_DISPLAY_ORDER: BuiltinAgentType[] = [
  "codex",
  "claude_code",
  "open_code",
  "gemini",
  "open_claw",
  "cline",
  "hermes",
  "code_buddy",
  "kimi_code",
  "minimax_code",
  "pi",
  "grok",
  "cursor",
  "deepseek",
  "qoder",
  "antigravity",
  "kiro",
  "zcode",
  "trae",
  "command_code",
]

const AGENT_DISPLAY_ORDER_INDEX = new Map<AgentType, number>(
  AGENT_DISPLAY_ORDER.map((agent, index) => [agent, index])
)

/**
 * Sort built-ins into their curated order. Custom agents have no pinned
 * position, so they fall to the end and tie-break alphabetically among
 * themselves — a stable order that does not shuffle as agents are added.
 */
export function compareAgentType(a: AgentType, b: AgentType): number {
  const aIndex = AGENT_DISPLAY_ORDER_INDEX.get(a) ?? Number.MAX_SAFE_INTEGER
  const bIndex = AGENT_DISPLAY_ORDER_INDEX.get(b) ?? Number.MAX_SAFE_INTEGER
  if (aIndex !== bIndex) return aIndex - bIndex
  return a.localeCompare(b)
}

export const ALL_AGENT_TYPES: BuiltinAgentType[] = [
  "claude_code",
  "codex",
  "open_code",
  "gemini",
  "open_claw",
  "cline",
  "hermes",
  "code_buddy",
  "kimi_code",
  "minimax_code",
  "pi",
  "grok",
  "cursor",
  "deepseek",
  "qoder",
  "antigravity",
  "kiro",
  "zcode",
  "trae",
  "command_code",
]

/**
 * How a Hermes provider's credentials are supplied:
 * - `apiKey`: codeg writes the key to `~/.hermes/.env`.
 * - `oauth`: set through the terminal `--setup` flow (no API-key field).
 * - `aws`: resolved from the AWS SDK credential chain (no API-key field).
 */
export type HermesProviderKind = "apiKey" | "oauth" | "aws"

/**
 * Curated Hermes providers the settings panel edits via structured fields.
 * Mirrors the backend `HERMES_PROVIDERS` table (commands/acp.rs), whose ids and
 * `.env` key vars come from Hermes' own `hermes_cli/auth.py` PROVIDER_REGISTRY.
 * The provider choice drives the linkage between the API key (~/.hermes/.env)
 * and the general config (~/.hermes/config.yaml `model.provider`/`base_url`).
 */
export interface HermesProviderOption {
  /** Canonical `model.provider` id written to config.yaml. */
  id: string
  /** Brand display name shown in the provider dropdown (not localized). */
  label: string
  /** Whether the provider takes a user-supplied base URL (OpenAI-compatible). */
  needsBaseUrl: boolean
  kind: HermesProviderKind
}

export const HERMES_PROVIDERS: HermesProviderOption[] = [
  // API-key providers — codeg writes the key var to ~/.hermes/.env.
  {
    id: "openrouter",
    label: "OpenRouter",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "openai-api",
    label: "OpenAI / Compatible",
    needsBaseUrl: true,
    kind: "apiKey",
  },
  // Hermes' built-in `custom` provider: a user-supplied OpenAI-compatible
  // endpoint. Unlike `openai-api` (key in ~/.hermes/.env), `custom` stores its
  // key + endpoint INLINE in config.yaml (`model.api_key`/`model.base_url`);
  // the backend routes them there. Shows both API Key + API URL fields.
  {
    id: "custom",
    label: "Custom (OpenAI-compatible)",
    needsBaseUrl: true,
    kind: "apiKey",
  },
  {
    id: "anthropic",
    label: "Anthropic",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "gemini",
    label: "Google AI Studio",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "deepseek",
    label: "DeepSeek",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "xai",
    label: "xAI Grok",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "zai",
    label: "Z.AI / GLM",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "minimax",
    label: "MiniMax",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "minimax-cn",
    label: "MiniMax (China)",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "kimi-coding",
    label: "Kimi / Moonshot",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "kimi-coding-cn",
    label: "Kimi / Moonshot (China)",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "nvidia",
    label: "NVIDIA NIM",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "alibaba",
    label: "Qwen (DashScope)",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "alibaba-coding-plan",
    label: "Alibaba Coding Plan",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "copilot",
    label: "GitHub Copilot",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "lmstudio",
    label: "LM Studio",
    needsBaseUrl: true,
    kind: "apiKey",
  },
  {
    id: "azure-foundry",
    label: "Azure Foundry",
    needsBaseUrl: true,
    kind: "apiKey",
  },
  {
    id: "stepfun",
    label: "StepFun",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "arcee",
    label: "Arcee AI",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "gmi",
    label: "GMI Cloud",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "huggingface",
    label: "Hugging Face",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "kilocode",
    label: "Kilo Code",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "opencode-zen",
    label: "OpenCode Zen",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "opencode-go",
    label: "OpenCode Go",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "xiaomi",
    label: "Xiaomi MiMo",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "tencent-tokenhub",
    label: "Tencent TokenHub",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "ollama-cloud",
    label: "Ollama Cloud",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  {
    id: "novita",
    label: "Novita AI",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  // New in Hermes 0.20.0.
  {
    id: "ai-gateway",
    label: "Vercel AI Gateway",
    needsBaseUrl: false,
    kind: "apiKey",
  },
  // OAuth / external providers — credentials set via the terminal `--setup` flow.
  {
    id: "nous",
    label: "Nous Portal",
    needsBaseUrl: false,
    kind: "oauth",
  },
  {
    id: "openai-codex",
    label: "OpenAI Codex",
    needsBaseUrl: false,
    kind: "oauth",
  },
  {
    id: "minimax-oauth",
    label: "MiniMax",
    needsBaseUrl: false,
    kind: "oauth",
  },
  {
    id: "xai-oauth",
    label: "xAI Grok",
    needsBaseUrl: false,
    kind: "oauth",
  },
  {
    id: "qwen-oauth",
    label: "Qwen",
    needsBaseUrl: false,
    kind: "oauth",
  },
  {
    id: "google-gemini-cli",
    label: "Gemini CLI",
    needsBaseUrl: false,
    kind: "oauth",
  },
  {
    id: "copilot-acp",
    label: "GitHub Copilot ACP",
    needsBaseUrl: false,
    kind: "oauth",
  },
  // AWS Bedrock — credentials from the AWS SDK chain.
  {
    id: "bedrock",
    label: "AWS Bedrock",
    needsBaseUrl: false,
    kind: "aws",
  },
  // Google Vertex AI (Hermes 0.20.0) — service-account JSON / application-
  // default credentials, configured via the terminal `--setup` flow like the
  // other no-key providers, hence `oauth` (no API-key or base-URL field).
  {
    id: "vertex",
    label: "Google Vertex AI",
    needsBaseUrl: false,
    kind: "oauth",
  },
]

/**
 * Normalized Hermes config projection returned in `AcpAgentInfo.config_json`
 * for `agent_type === "hermes"` (parsed from ~/.hermes/.env + config.yaml).
 */
export interface HermesLocalConfig {
  provider?: string
  model?: string
  baseUrl?: string
  apiKey?: string
  hermesHome?: string
  setupCommand?: string
  modelCommand?: string
}

export const AGENT_LABELS: Record<BuiltinAgentType, string> = {
  claude_code: "Claude Code",
  codex: "Codex",
  open_code: "OpenCode",
  gemini: "Gemini CLI",
  open_claw: "OpenClaw",
  cline: "Cline",
  hermes: "Hermes Agent",
  code_buddy: "CodeBuddy",
  kimi_code: "Kimi Code",
  minimax_code: "MiniMax Code",
  pi: "Pi",
  grok: "Grok",
  cursor: "Cursor",
  deepseek: "DeepSeek Harness",
  qoder: "Qoder",
  antigravity: "Google Antigravity",
  kiro: "Kiro CLI",
  zcode: "ZCode",
  trae: "TRAE CLI",
  command_code: "Command Code",
}

export const AGENT_COLORS: Record<BuiltinAgentType, string> = {
  claude_code: "bg-[#D97757]",
  codex: "bg-[#7A9DFF]",
  open_code: "bg-black",
  gemini: "bg-[#3186FF]",
  open_claw: "bg-emerald-600",
  cline: "bg-purple-500",
  hermes: "bg-amber-500",
  code_buddy: "bg-[#0052D9]",
  kimi_code: "bg-[#1783FF]",
  minimax_code: "bg-[#F23F5D]",
  pi: "bg-[#0D9488]",
  grok: "bg-neutral-900",
  cursor: "bg-zinc-800",
  deepseek: "bg-[#4D6BFE]",
  qoder: "bg-[#6C4CF1]",
  antigravity: "bg-[#1A73E8]",
  kiro: "bg-[#9046FF]",
  zcode: "bg-[#111827]",
  trae: "bg-[#32F08C]",
  command_code: "bg-black",
}

// ACP connection status (matches Rust ConnectionStatus)
export type ConnectionStatus =
  | "connecting"
  | "connected"
  | "prompting"
  | "disconnected"
  | "error"

export interface PromptCapabilitiesInfo {
  image: boolean
  audio: boolean
  embedded_context: boolean
}

export type PromptInputBlock =
  | { type: "text"; text: string }
  | {
      type: "image"
      data: string
      mime_type: string
      uri?: string | null
    }
  | {
      type: "resource"
      uri: string
      mime_type?: string | null
      text?: string | null
      blob?: string | null
    }
  | {
      type: "resource_link"
      uri: string
      name: string
      mime_type?: string | null
      description?: string | null
    }

export interface PromptDraft {
  blocks: PromptInputBlock[]
  displayText: string
}

// Permission option info from agent
export interface PermissionOptionInfo {
  option_id: string
  name: string
  kind: string
  /**
   * The option's ACP `_meta`, forwarded verbatim from the wire. codex-acp
   * ≥1.1.8 and claude-agent-acp ≥0.64.1 hang
   * `permission: {version: 1, changes: [...]}` here — see
   * `parsePermissionOptionChanges` in `lib/permission-request.ts`. Absent for
   * agents that send no option metadata.
   */
  meta?: Record<string, unknown> | null
}

/** Command-line access on this runtime (Rust `cli_run::CliAccessStatus`). */
export interface CliAccessStatus {
  enabled: boolean
  /** Listening, with the endpoint file published. */
  running: boolean
  /** The endpoint file this runtime publishes, whether or not it exists. */
  endpointFile: string
  /** Why access is on but not running. */
  error?: string | null
}

/** Rust `CommandToolStatus`: the desktop app's `codeg-cli` on the user's
 *  PATH (Settings → "Install command-line tool"). */
export interface CliToolStatus {
  /** `link`, `path`, `package` (on PATH already), or `none`. */
  method: "link" | "path" | "package" | "none"
  /** `codeg-cli`, or `codeg-cli-dev` for a development build. */
  command: string
  installed: boolean
  location?: string
  /** Another `codeg-cli` in the way, left as it is. */
  conflict?: string
  note?: string
}

// Who answered a permission request (Rust `PermissionAnswerOrigin`).
export type PermissionAnswerOrigin =
  | { kind: "user" }
  | { kind: "chat_channel" }
  | { kind: "cli_policy"; run_id: string }
  /** An assistant answering a plan approval for the owner (7.3.1). */
  | { kind: "assistant"; bot_id: number }
  /** The owner answering such a plan approval on an assistant's page. */
  | { kind: "assistant_page" }
  /** An extension's permission hook or `permissions/respond` (only while the
   *  "Experimental: Extensions" switch is on). */
  | { kind: "extension"; instance: InstanceId }

/** Who answered a question or a plan approval (Rust `AnswerOrigin`). */
export type AnswerOrigin =
  | { kind: "user" }
  | { kind: "assistant_page" }
  | { kind: "assistant"; bot_id: number }
  | { kind: "chat_channel" }
  | { kind: "cli_policy" }

/** How a question or plan approval settled: the answer that took effect and
 *  whose it was — or, with neither, that it was withdrawn (Rust
 *  `AnswerResolution`). */
export interface AnswerResolution {
  answer?: unknown
  origin?: AnswerOrigin
  at: string
}

/** What the assistant that dispatched a session answers there for the owner
 *  (Rust `AskDelegate`): a window holds back its notification of those until
 *  one is forwarded. */
export interface AskDelegate {
  bot_id: number
  questions: boolean
  plans: boolean
}

/**
 * One answered permission request, as a record about its tool call (Rust
 * `ToolApprovalInfo`): live on the `tool_approval` event and the snapshot's
 * `tool_approvals`, and kept by the backend for reopened conversations.
 */
export interface ToolApprovalInfo {
  tool_call_id: string
  /** The chosen option's ACP kind (`allow_once`, `allow_always`,
   *  `reject_once`, `reject_always`), verbatim. */
  option_kind: string
  /** The chosen option's label in the agent's own words. */
  option_name: string
  /** `PermissionAnswerOrigin.kind` of whoever answered. */
  origin: string
  /** ISO timestamp. */
  decided_at: string
}

// --- ask_user_question (mirror of Rust `crate::acp::question`) ---

/** One selectable choice in an `ask_user_question` (mirror of `QuestionOption`). */
export interface QuestionOption {
  label: string
  description: string
}

/** A single multiple-choice question (mirror of Rust `QuestionSpec`). `id` is
 *  the backend-minted correlation key the answer is submitted against. Empty
 *  `options` means free-text: the card renders only its "Other" input (codex
 *  elicitation / MCP-server forms ask open questions this way). `is_secret`
 *  masks that input (absent on the wire for non-secret sources). */
export interface QuestionSpec {
  id: string
  question: string
  header: string
  multi_select: boolean
  options: QuestionOption[]
  is_secret?: boolean
  allow_other?: boolean
}

/** Awaiting-answer question set on the session (mirror of `PendingQuestionState`). */
export interface PendingQuestionState {
  question_id: string
  questions: QuestionSpec[]
  created_at: string
}

/** One question's answer submitted to `acp_answer_question`. `labels` carries
 *  the selected option labels plus any free-text "Other" the user typed. */
export interface QuestionAnswerItem {
  questionId: string
  labels: string[]
}

/** The full submission to `acp_answer_question`. `declined` is set when the
 *  user dismissed the card without choosing. */
export interface QuestionAnswer {
  answers: QuestionAnswerItem[]
  declined: boolean
}

// --- plan approval (mirror of Rust `crate::acp::plan_approval`) ---

/** Awaiting-decision Grok `exit_plan_mode` approval on the session (mirror of
 *  Rust `PendingPlanApprovalState`). The agent is blocked until the user acts. */
export interface PendingPlanApprovalState {
  approval_id: string
  tool_call_id: string
  plan_markdown: string
  created_at: string
}

/** Which action the user took on the plan-approval card (mirror of Rust
 *  `PlanApprovalDecision`). */
export type PlanApprovalDecision = "approve" | "request_changes" | "abandon"

/** The user's decision submitted to `acp_answer_plan_approval` (mirror of Rust
 *  `PlanApprovalAnswer`). `feedback` carries the freeform revision notes for a
 *  `request_changes` decision. */
export interface PlanApprovalAnswer {
  decision: PlanApprovalDecision
  feedback?: string | null
}

export interface SessionModeInfo {
  id: string
  name: string
  description?: string | null
}

export interface SessionModeStateInfo {
  current_mode_id: string
  available_modes: SessionModeInfo[]
}

export interface SessionConfigSelectOptionInfo {
  value: string
  name: string
  description?: string | null
  /** What the agent says about this entry's model's reasoning efforts — only
   *  on an entry of the model option, and only where the agent names them
   *  (claude-agent-acp 0.110.0+, codex-acp 2.10.0+). Absent otherwise. */
  reasoning_efforts?: ModelReasoningEffortsInfo | null
}

/** One model's reasoning efforts, from its entry of the `model` option
 *  (JetBrains AIR `reasoningEfforts`): known before that model is current,
 *  where the effort option lists only the current model's. */
export interface ModelReasoningEffortsInfo {
  /** Effort ids, in the order the effort option lists them once the model is
   *  current. Never empty. */
  values: string[]
  /** The one the agent recommends — one of `values` — when it names one. */
  recommended?: string | null
}

export interface SessionConfigSelectGroupInfo {
  group: string
  name: string
  options: SessionConfigSelectOptionInfo[]
}

export interface SessionConfigSelectInfo {
  current_value: string
  options: SessionConfigSelectOptionInfo[]
  groups: SessionConfigSelectGroupInfo[]
}

/** An on/off toggle config option (ACP's unstable boolean config kind). Cline
 *  3.0.50+ ships one as `auto_approve` ("Auto-approve tools"). */
export interface SessionConfigBooleanInfo {
  current_value: boolean
}

export type SessionConfigKindInfo =
  | ({ type: "select" } & SessionConfigSelectInfo)
  | ({ type: "boolean" } & SessionConfigBooleanInfo)

export interface SessionConfigOptionInfo {
  id: string
  name: string
  description?: string | null
  category?: string | null
  kind: SessionConfigKindInfo
  /** The value the AGENT recommends (JetBrains AIR `recommendedValue`; codex-acp
   *  1.11.0+ names its default model and the current model's default reasoning
   *  effort, claude-agent-acp 0.76.0+ the same pair for model and effort).
   *  A hint only — `current_value` still says what is selected, and a
   *  recommendation matching no option simply marks nothing. Absent for agents
   *  that publish none, and on payloads predating the field. */
  recommended_value?: string | null
}

export interface AgentOptionsSnapshot {
  modes: SessionModeStateInfo | null
  config_options: SessionConfigOptionInfo[]
  /** Slash commands captured during the same transient probe as modes/config
   *  (empty when the agent advertises none in the probe window). */
  available_commands: AvailableCommandInfo[]
  /** What the agent accepts in a prompt, from the same probe. Lets a composer
   *  with no live session (the to-do task boxes) encode an attached image the
   *  way this agent takes it. Null when the agent advertised none. */
  prompt_capabilities?: PromptCapabilitiesInfo | null
  /** The options the probe was asked to set but did not end up holding —
   *  `model` here means the snapshot describes the agent's OTHER model, not
   *  the one asked for (the applied options' `current_value` is rewritten to
   *  the agent's own pick, so nothing else tells). Always sent by current
   *  backends; absent only from one that predates it. */
  unapplied_config_ids?: string[]
}

export interface AgentDelegationDefaults {
  mode_id?: string | null
  config_values: Record<string, string>
}

// ─── Assistants ────────────────────────────────────────────────────────────
// Mirrors src-tauri/src/models/assistant.rs (snake_case wire form). An
// assistant is a delegation preset the composer can @-mention: an identity, an
// agent with EVERY option it advertises picked explicitly, and standing
// instructions handed to the delegated child.

/** Palette keys an avatar colour is picked from (not colours: the UI maps each
 *  to its own light/dark treatment). Same list as the backend validates. */
export const ASSISTANT_AVATAR_COLORS = [
  "slate",
  "red",
  "orange",
  "amber",
  "green",
  "teal",
  "sky",
  "blue",
  "violet",
  "pink",
] as const
export type AssistantAvatarColor = (typeof ASSISTANT_AVATAR_COLORS)[number]

export type AssistantAvatar =
  | { kind: "monogram"; color: AssistantAvatarColor }
  | { kind: "emoji"; emoji: string; color: AssistantAvatarColor }
  /** A cropped, downscaled `data:image/(png|jpeg|webp);base64,…` URL. */
  | { kind: "image"; data_url: string }

export type AssistantOptionKind = "select" | "boolean"

/** One option of a saved selection, with the names the editor showed. */
export interface AssistantOptionLabel {
  id: string
  kind: AssistantOptionKind
  name: string
  /** The picked value's display name. A boolean's is drawn from its value. */
  value_label: string
}

/** The option list a selection was saved against. The settings list reads its
 *  names without probing; the backend checks the selection is complete
 *  against it. */
export interface AssistantLabelSnapshot {
  agent: string
  mode: string | null
  options: AssistantOptionLabel[]
}

/** The agent, its complete selection and the option list — always submitted
 *  together. */
export interface AssistantAgentConfig {
  agent_type: AgentType
  agent_options: AgentDelegationDefaults
  label_snapshot: AssistantLabelSnapshot
}

export interface AssistantInfo {
  id: number
  uid: string
  name: string
  description: string
  avatar: AssistantAvatar
  agent_type: AgentType
  /** May arrive without `config_values` when empty (serde skips it). */
  agent_options: AgentDelegationDefaults
  label_snapshot: AssistantLabelSnapshot
  instructions: string
  enabled: boolean
  sort_order: number
  /** Bumped by every write; a client keeps the higher one of two copies. */
  revision: number
  created_at: string
  updated_at: string
  /** Set on a soft-deleted assistant. Tombstones are kept so history can
   *  still draw it. */
  deleted_at: string | null
}

export interface AssistantDraft {
  name: string
  description: string
  avatar: AssistantAvatar
  agent_config: AssistantAgentConfig
  instructions: string
  enabled: boolean
}

/** An edit: only the fields present change. */
export interface AssistantPatch {
  name?: string
  description?: string
  avatar?: AssistantAvatar
  agent_config?: AssistantAgentConfig
  instructions?: string
  enabled?: boolean
}

/** Payload for `assistant://changed` — always whole rows. Mirrors the Rust
 *  `AssistantChange` (serde `tag = "kind"`). `resync`: re-read the list. */
export type AssistantChange =
  | { kind: "upsert"; assistant: AssistantInfo }
  | { kind: "reordered"; assistants: AssistantInfo[] }
  | { kind: "resync" }

export const ASSISTANT_CHANGED_EVENT = "assistant://changed"

// ─── Personal agent ────────────────────────────────────────────────────────
// Mirrors src-tauri/src/models/personal_agent.rs (snake_case wire form). One
// long-lived assistant per data dir: its own page, one timeline across the
// agent sessions ("segments") it runs on, and work dispatched to the role
// assistants above.

export interface PersonalAgentSettings {
  /** 0 turns auto-compaction off. */
  auto_compact_percent: number
  compact_command: string | null
  /** The agent type the command was written for. */
  compact_command_agent: string | null
  handoff_budget_chars: number
  /** 0 = no limit. */
  dispatch_concurrency: number
  skill_enabled: boolean
  /** The UI language the owner last saved from — kept by the backend (the
   *  dialog sends its `locale` beside the settings), for the template files
   *  of a working directory made anew. */
  locale?: AppLocale | null
}

/** The things codeg draws an assistant as (10.6): the ring — the
 *  primary's — and twelve things a coder works with. */
export type BotShape =
  | "ring"
  | "terminal"
  | "braces"
  | "shield"
  | "chip"
  | "bug"
  | "cursor"
  | "gear"
  | "file"
  | "magnifier"
  | "package"
  | "rocket"
  | "mug"

export type BotColor =
  | "black"
  | "brown"
  | "red"
  | "orange"
  | "yellow"
  | "green"
  | "teal"
  | "blue"
  | "purple"
  | "magenta"
  | "gray"

/** A text avatar's colour on an assistant: one of the faces' colours (what
 *  the face editor offers), or one of the ten the collaboration settings'
 *  assistants had, which the avatars made before carry. */
export type AvatarTextColor = BotColor | AssistantAvatarColor

/** An assistant's avatar: a face (shape and colour), or one of the avatars
 *  the collaboration settings' assistants had, which the assistants made
 *  before 1.6 carry — a monogram or an emoji now in a face's colour. */
export type BotAvatar =
  | { kind: "face"; shape: BotShape; color: BotColor }
  | { kind: "monogram"; color: AvatarTextColor }
  | { kind: "emoji"; emoji: string; color: AvatarTextColor }
  | { kind: "image"; data_url: string }

/** Any avatar but a face: what `AssistantAvatar` draws. */
export type DiscAvatar = Exclude<BotAvatar, { kind: "face" }>

export interface PersonalAgentInfo {
  id: number
  /** Empty: use the localized default name. */
  name: string
  avatar: BotAvatar
  /** Its brain; `null` (all three) for an assistant converted on upgrade
   *  before there was a primary to copy one from: it can be @-mentioned,
   *  not talked to (D3). */
  agent_type: AgentType | null
  agent_options: AgentDelegationDefaults | null
  label_snapshot: AssistantLabelSnapshot | null
  /** The agent its work runs on, every option picked — its own (D1);
   *  `null` when what is stored names no agent codeg knows. */
  work: AssistantAgentConfig | null
  /** What every session its work runs in is told first; "" for none. */
  work_instructions: string
  settings: PersonalAgentSettings
  workdir: string
  workdir_custom: boolean
  folder_id: number | null
  revision: number
  created_at: string
  updated_at: string
  /** The primary assistant, or a worker. */
  kind: PersonalAgentBotKind
  uid: string | null
  /** The collaboration settings' assistant it was converted from. */
  legacy_assistant_id: number | null
}

export type PersonalAgentBotKind = "primary" | "worker"

export interface PersonalAgentDraft {
  name?: string
  avatar?: BotAvatar
  agent_config?: AssistantAgentConfig
  settings?: PersonalAgentSettings
  locale?: string
  /** The agent its work runs on (D1). The primary's first save copies the
   *  brain unless told otherwise; later saves send it only to change it. */
  work?: WorkChoice
  /** Its work's standing instructions; "" clears them. */
  work_instructions?: string
}

/** The agent an assistant's work runs on, as a page picks it (D1): a copy
 *  of the brain as it is saved — every option the same, its own from then
 *  on — or one picked apart (Rust `WorkChoice`). */
export type WorkChoice =
  | { kind: "same_as_brain" }
  | { kind: "config"; config: AssistantAgentConfig }

/** Longest standing instructions for an assistant's work, in characters
 *  (Rust `MAX_WORK_INSTRUCTIONS_CHARS`). */
export const MAX_WORK_INSTRUCTIONS_CHARS = 20_000

export type SegmentReason =
  | "first"
  | "switch"
  | "option_restart"
  | "workdir"
  | "manual"
  | "recovery"
  | "overflow"

export type TimelineKind =
  | "owner"
  | "reply"
  | "question"
  | "permission"
  | "dispatch"
  | "result"
  | "marker"
  /** A native card codeg wrote itself — a proposal waiting for the owner, a
   *  step whose outcome it cannot tell. */
  | "notice"
  /** A line codeg writes for a message between assistants: one sent ("sent a
   *  message to …") or one received ("message from …"). */
  | "exchange"

export type OwnerStatus = "queued" | "delivered" | "answered" | "interrupted"

export interface TimelineRow {
  id: number
  segment_id: number | null
  batch_id: number | null
  kind: TimelineKind
  status: OwnerStatus | null
  body: string
  /** Shaped per kind; markers carry `marker`, replies `state`. */
  data: Record<string, unknown> | null
  dispatch_id: number | null
  ref_id: string | null
  /** The row this one quotes. */
  reply_to: number | null
  /** When the assistant started on it (owner messages, result cards);
   *  `null` is unread. */
  read_at: string | null
  /** The event a result card stands for. */
  event_id: number | null
  /** When the owner saw it (an assistant reply once it settled, a result
   *  card); `null` is new to the owner. */
  seen_at: string | null
  created_at: string
  updated_at: string
  /** A reply laid out by step: what its turn wrote while it ran says where
   *  (`turn_at`). Absent or `false` on a reply from before, and on every
   *  other row. */
  ordered?: boolean
  /** Where it was written in a turn that was running: that turn's reply
   *  row and the step it was on. */
  turn_at?: TurnAt | null
}

/** Where a row was written in a running turn: a text with ordinal `n` was
 *  written before it, a step after `n` comes after it. */
export interface TurnAt {
  reply: number
  n: number
}

/** What the owner did with one button of a card in an assistant's reply
 *  (`data.card_acts` on the reply row, by element id — 9.2): it survives a
 *  reload and shows in every window. */
export interface CardAct {
  /** `pa.reply` or `pa.item`. */
  action: string
  label?: string
  /** For `pa.item`: `done`, `drop` or `snooze`. */
  op?: string
  at: string
}

/** The button of a card a message of the owner's came from (`card` on
 *  `personal_agent_send`). */
export interface CardClick {
  element: string
  label: string
}

export interface TimelinePage {
  rows: TimelineRow[]
  has_older: boolean
  /** A range read (`sinceId`) spans more rows than it returns: none came. */
  too_far: boolean
}

/** Where a read of changed rows goes on from. */
export interface TimelineCursor {
  updated_at: string
  id: number
}

export interface TimelineChanges {
  rows: TimelineRow[]
  next: TimelineCursor | null
}

/** The step a reply is on (mirrors `acp::reply_turn::ReplyStep`). */
export type ReplyStep =
  | { t: "text"; n: number; text: string }
  | {
      t: "step"
      n: number
      id?: string
      /** ACP tool kind, or `think` / `plan` / `compact` / `question`. */
      kind: string
      title: string
      status?: string
      awaiting?: boolean
    }

/** One text run of a reply's turn: its step's ordinal, and what it says. */
export interface ReplyText {
  n: number
  text: string
}

/** The reply in flight, as a snapshot carries it: the step it is on, every
 *  text run so far (the one being written last), and the version of that
 *  copy — a later copy of the same reply has a greater one. */
export interface LiveReply {
  row_id: number
  current: ReplyStep | null
  texts: ReplyText[]
  ver: number
}

export interface SegmentInfo {
  id: number
  seq: number
  agent_type: AgentType
  label_snapshot: AssistantLabelSnapshot
  conversation_id: number | null
  agent_session_id: string | null
  start_reason: SegmentReason
  end_reason: SegmentReason | null
  pending_reason: SegmentReason | null
  started_at: string
  ended_at: string | null
  handoff_size: number | null
  handoff_trimmed: boolean
  compactions_auto: number
  compactions_manual: number
  compactions_agent: number
  auto_compact_paused: boolean
}

export type DispatchMode = "task" | "chat" | "session"

export type DispatchState =
  | "queued"
  | "running"
  | "waiting_input"
  | "review"
  | "completed"
  | "failed"
  | "canceled"
  | "interrupted"
  | "handed_over"

/** What a dispatch's work runs on — its assistant's work agent, options and
 *  standing instructions — frozen when it was handed out (Rust
 *  `DispatchWorkSnapshot`). */
export interface DispatchWorkSnapshot {
  /** Its assistant's name then. */
  name: string
  /** Its assistant's uid: whose work it is, after a handover too. */
  bot_uid?: string
  agent_type: AgentType
  agent_options: AgentDelegationDefaults
  label_snapshot: AssistantLabelSnapshot | null
  instructions: string
}

/** An assistant as a line or a card names it. */
export interface BotFace {
  id: number
  name: string
  avatar: BotAvatar | null
  kind: "primary" | "worker"
}

export type BotMessageState =
  | "queued"
  | "delivered"
  | "replied"
  | "closed"
  | "stopped"
  | "looped"
  | "canceled"

/** One message of a thread between assistants. */
export interface ThreadMessage {
  id: number
  from_bot_id: number
  to_bot_id: number
  body: string
  reply_to: number | null
  wants_reply: boolean
  state: BotMessageState
  created_at: string
}

/** A dispatch made on a thread. */
export interface ThreadDispatch {
  id: number
  bot_id: number | null
  title: string
  mode: DispatchMode
  state: DispatchState
  work_task_id: number | null
  conversation_id: number | null
  /** What opens it from either end of the exchange: the folder its
   *  conversation sits in, and the agent that reads it. */
  conversation_folder_id: number | null
  agent_type: AgentType
  created_at: string
}

/** A thread between assistants: its messages, the assistants on it, and the
 *  work handed out on it. */
export interface ThreadView {
  id: number
  state: "open" | "stopped" | "looped"
  messages: ThreadMessage[]
  bots: BotFace[]
  dispatches: ThreadDispatch[]
}

/** What a dispatch was handed: its bundle of the owner's words, as far as
 *  it goes and as far as its work has it. */
export interface DispatchHandoff {
  version: number
  delivered_version?: number | null
  /** The owner's own words, the first of them, cut. */
  owner_excerpt: string | null
  /** With no words of the owner's: what codeg has the work do, cut. */
  task_excerpt?: string | null
  notes: string | null
  /** The inputs it came from (#83, m4, …). */
  sources: string[]
  /** Added to since its work last got it: on its way. */
  pending?: boolean
}

export interface DispatchInfo {
  id: number
  mode: DispatchMode
  work: DispatchWorkSnapshot
  folder_id: number | null
  folder_name: string | null
  deliverable: string | null
  title: string
  prompt: string
  work_task_id: number | null
  conversation_id: number | null
  /** The folder the conversation sits in (a chat dispatch's hidden one). */
  conversation_folder_id: number | null
  /** The connection a chat or session dispatch runs on while it does. */
  connection_id: string | null
  state: DispatchState
  result_excerpt: string | null
  error: string | null
  on_done: string | null
  turns: number
  created_at: string
  updated_at: string
  finished_at: string | null
  /** Where it stands on the PR ladder (8.5). */
  ladder: Ladder
  /** The kanban task behind a task dispatch, while it exists. */
  task: TaskFacts | null
  /** How many of its work's questions and plan approvals its assistant
   *  answered for the owner (7.3.1). */
  answered_for_you: number
  /** What it was handed: the owner's words and the assistant's notes. */
  handoff?: DispatchHandoff | null
  /** Its latest round of acceptance, when it has one (7.5). */
  acceptance?: AcceptanceInfo | null
  /** For a check codeg sent out: the dispatch it checks, and which round. */
  check_for?: number | null
  check_round?: number | null
  /** The routine whose run handed it out (6.9). */
  routine_id?: number | null
  /** Stopped: who stopped it, and the assistant's reason. */
  stopped_by?: StoppedBy
  stop_reason?: string
}

/** Where a round of acceptance stands (7.5). */
export type AcceptanceState =
  | "checking"
  | "deciding"
  | "asked"
  | "accepted"
  | "revised"
  | "stale"
  | "void"
  | "changed"

/** What the acceptance check found. */
export type CheckVerdict = "pass" | "fail" | "unverified"

/** Who concluded a round. */
export type AcceptanceDecidedBy = "assistant" | "fallback" | "owner"

/** A round of acceptance, as a dispatch card shows it (7.5). */
export interface AcceptanceInfo {
  round_id: number
  round: number
  state: AcceptanceState
  verdict: CheckVerdict | null
  unchecked: boolean
  decided_by: AcceptanceDecidedBy | null
  check_dispatch_id: number | null
  /** It is about the task's current run. */
  current: boolean
}

/** An acceptance card's `data` (Rust `acceptance_payload`). */
export interface AcceptanceCardData {
  notice: "acceptance"
  /** open = the owner's call; changed = checked again on a click; stale =
   *  no longer applies (as a void or changed round once its task moved
   *  on); acted = concluded. */
  state: "open" | "acted" | "changed" | "stale"
  /** A later round replaced this one (the work was checked again). */
  superseded?: boolean
  round_id: number
  round: number
  max_rounds: number
  /** The round's own state. */
  phase: AcceptanceState
  dispatch_id: number
  title: string
  work_task_id: number | null
  folder_id: number | null
  /** The agent the work ran on. */
  work_agent: AgentType | null
  checker_agent: AgentType | null
  check_dispatch_id: number | null
  verdict: CheckVerdict | null
  evidence: string | null
  unchecked: boolean
  decision: "accept" | "revise" | "ask_owner" | null
  decided_by: AcceptanceDecidedBy | null
  reason: string | null
  message: string | null
  question: string | null
  history: {
    round: number
    state: AcceptanceState
    verdict: CheckVerdict | null
    message: string | null
  }[]
  delivered_head: string | null
  merge_commit: string | null
  version_guaranteed: boolean | null
  pr_url: string | null
}

/** What an assistant does on a forge (7.4). */
export type ForgeAction = "comment" | "close" | "merge"

/** Where a forge action's card stands: waiting for the owner's approval,
 *  running, done, turned down by codeg's rules for a merge, refused by the
 *  forge, in doubt, not run (its premises changed on approval), declined. */
export type ForgeCardState =
  | "open"
  | "acting"
  | "done"
  | "refused"
  | "failed"
  | "unknown"
  | "not_run"
  | "dismissed"

/** Why a merge was not made, by codeg's rules of the merged version. */
export type ForgeRefusalCode =
  | "merged"
  | "closed"
  | "draft"
  | "after_acceptance"
  | "not_accepted"
  | "requirement_updated"
  | "not_delivered"
  | "checks_unreadable"
  | "checks_partial"
  | "checks_running"
  | "checks_failing"

/** The item a forge action names, resolved once. */
export interface ForgeCardTarget {
  /** The forge's display name: GitHub, GitLab, Gitea, CNB. */
  provider: string
  host: string
  repo: string
  kind: "issue" | "pr"
  number: number
  url: string | null
  account: string | null
  task_id: number | null
}

/** A forge action card's `data` (Rust `forge_acts::raise_forge_card`). */
export interface ForgeCardData {
  notice: "forge"
  action: ForgeAction
  state: ForgeCardState
  /** direct = done at once; confirm = the owner asked to approve such
   *  actions; suggest = the assistant's idea; cnb = a merge there. */
  why: "direct" | "confirm" | "suggest" | "cnb"
  target: ForgeCardTarget
  /** A comment's full text, as the assistant wrote it. */
  body: string | null
  method: "merge" | "squash" | "rebase" | null
  /** A merge: the head it merges, its checks, what vouches for it. */
  head: string | null
  checks: "green" | "none" | "unknown" | null
  version: "accepted" | "green" | null
  /** The forge holds the head with the merge (false on CNB). */
  guaranteed: boolean
  code?: ForgeRefusalCode | null
  reason: string | null
  result?: {
    url?: string | null
    merge_commit?: string | null
    comment_id?: string | null
  } | null
  error?: string | null
}

/** What a watched pull request came to (Rust `watch::PrEvent`). */
export type PrEvent =
  | "checks_failed"
  | "checks_passed"
  | "conflict"
  | "mergeable"
  | "no_conflict"
  | "merged"
  | "closed"
  /** Review feedback the owner is asked to hand to the task (7.4, phase 3). */
  | "feedback"

/** Why codeg started a round on a watched pull request (7.4, phase 3). */
export type PrFixCause = "checks" | "conflict" | "feedback"

/** One round codeg ran on a pull request, as its "fixed as often as
 *  allowed" card lists it. */
export interface PrFixRound {
  n: number
  cause: PrFixCause
  how: "followup" | "task"
  head: string
  dispatch_id: number
  task_id: number | null
  /** What its task said it did. */
  summary: string | null
  files: number | null
  additions: number | null
  deletions: number | null
}

/** What codeg does about failed checks or a conflict, on its PR card:
 *  starting / started a round (`n`, `how`, `dispatch_id`), could not
 *  (`failed`: `error`; `none`: `why`), one under way (`busy`), asking the
 *  owner (`ask`), only telling (`told`), fixing nothing (`off`), or fixed as
 *  often as allowed (`gave_up`, with the `rounds`). */
export interface PrFixState {
  state:
    | "starting"
    | "started"
    | "failed"
    | "none"
    | "busy"
    | "ask"
    | "told"
    | "off"
    | "gave_up"
  cause: PrFixCause
  n?: number
  how?: "followup" | "task"
  dispatch_id?: number
  error?: string
  why?: string
  rounds?: PrFixRound[]
}

/** A piece of review feedback on a feedback card. */
export interface PrFeedbackShown {
  id: string
  kind: "review" | "line" | "comment"
  verdict: "approved" | "changes_requested" | "commented" | "dismissed" | null
  author: string | null
  bot: boolean
  /** Its author can write to the repository. */
  writer: boolean
  path: string | null
  line: number | null
  at: string | null
  url: string | null
  /** The beginning of what it says. */
  text: string
}

/** A round on a watched pull request, as its dispatch card carries it. */
export interface PrFixMark {
  watch_id: number
  cause: PrFixCause
  n: number
  head: string
  how: "followup" | "task"
  label: string
  origin_dispatch_id: number | null
  delivered: boolean
}

/** One failing check, as a PR card names it. */
export interface PrCheckLine {
  name: string
  url?: string | null
  summary?: string | null
}

/** A head's checks, counted (Rust `watch::CheckTally`). */
export interface PrCheckTally {
  available: boolean
  partial: boolean
  total: number
  passed: number
  failed: number
  pending: number
  neutral: number
  failing: PrCheckLine[]
}

/** The card of what a watched pull request came to (7.4). */
export interface PrCardData {
  notice: "pr"
  event: PrEvent
  /** open; later: a newer card followed; stopped: no longer watched;
   *  dismissed; acted: a feedback card answered. */
  state: "open" | "later" | "stopped" | "dismissed" | "acted"
  watch_id: number
  /** `owner/repo#12` (`!12` on GitLab). */
  target: string
  provider: string
  number: number
  url: string | null
  title: string | null
  /** The head the checks are of, shortened. */
  head: string
  checks: PrCheckTally
  merge_state: string | null
  task_id: number | null
  dispatch_id: number | null
  /** What codeg does about it by itself (7.4, phase 3). */
  fix?: PrFixState
  /** A feedback card: what was written. */
  feedback?: PrFeedbackShown[]
  /** A feedback card answered: the round it went to, or that it waits. */
  forwarded?: { dispatch_id?: number; waiting?: boolean }
  /** Ready to merge, but codeg did not merge it by itself: its rules said
   *  no (`refused`), or the forge could not be read (`unread`), and why. */
  merge?: { state: "refused" | "unread"; why: string }
}

/** One setting an assistant changed from the conversation (Rust
 *  `prefs::Applied`): the options codeg filled in for a brain or an
 *  agent, and who picked each. */
export interface ChangedItem {
  key: string
  from: unknown
  to: unknown
  picked?: PickedOption[] | null
}

/** A plan answer on an ask card: send it back (`revise`) with feedback. */
export type AskPlanDecision = "approve" | "revise" | "abandon"

/** What the owner's answer on an ask card came to (7.3.1). */
export interface AskAnswerOutcome {
  state: "answered" | "already_answered" | "withdrawn" | "submitted"
  text: string
}

/** Who answered an ask, as its card says. */
export type AskAnsweredBy =
  | { kind: "assistant"; bot_id: number; name?: string | null }
  | { kind: "owner"; where?: "session" | "page" | null }
  | { kind: "channel" }
  | { kind: "policy" }

/** A question or plan approval of a piece of handed-out work, answered by
 *  the assistant that dispatched it or forwarded to the owner: an ask
 *  card's `data` (Rust `AskCard`). */
export interface AskCardData {
  notice: "ask"
  ask_id: number
  bot_id: number
  dispatch_id: number
  title: string
  agent_type: AgentType | null
  mode: DispatchMode | null
  folder_id: number | null
  conversation_id: number | null
  conversation_folder_id: number | null
  work_task_id: number | null
  request: "question" | "plan" | "plan_permission"
  request_id: string
  questions: QuestionSpec[]
  plan: string | null
  plan_actions: string[]
  state: "asking" | "forwarded" | "submitting" | "answered" | "withdrawn"
  forward_reason:
    | "assistant"
    | "settings"
    | "secret"
    | "no_brain"
    | "turn_ended"
    | "turn_failed"
    | "timeout"
    | "handed_over"
    | null
  suggestion: string | null
  reason: string | null
  answered_by: AskAnsweredBy | null
  answer: unknown
  answered_at: string | null
  asked_at: string | null
  forwarded_at: string | null
  mirror_of: {
    bot_id: number
    row_id: number | null
    ask_id: number
    name?: string | null
  } | null
}

/** Where a conversation opens: its project and the agent that reads it. */
export interface ConversationTarget {
  conversation_id: number
  folder_id: number
  agent_type: AgentType
  title: string | null
}

/** A rung of the PR ladder (8.5), as codeg reads it from the dispatch and its
 *  kanban task. Code-changing work is finished at `merged`. */
export type Ladder =
  | "working"
  | "waiting_you"
  | "checking"
  | "mergeable"
  | "merging"
  | "pr_open"
  /** A watched pull request (7.4): its head's checks running, failed; a
   *  conflict; closed without merging. */
  | "waiting_checks"
  | "checks_failed"
  | "stuck"
  | "pr_closed"
  | "merged"
  | "done"
  | "failed"
  | "paused"
  | "canceled"
  | "handed_over"

/** Where a watched pull request stands (Rust `watch::Phase`). */
export type PrPhase =
  | "waiting_checks"
  | "checks_failed"
  | "conflict"
  | "mergeable"
  | "no_conflict"
  | "open"
  | "merged"
  | "closed"

/** A watched pull request as the task card shows it (7.4, 8.5). */
export interface PrFacts {
  watch_id: number
  phase: PrPhase | null
  /** Its head's checks: passed, failed (that may not fail), running, of
   *  how many; `checks_known` false where the forge shows none (CNB). */
  passed: number
  failed: number
  pending: number
  total: number
  checks_known: boolean
  head: string | null
  merge_state: string | null
  last_read_at: string | null
  /** What was last read may be out of date (read long ago, or held back
   *  by a rate limit or a failing forge). */
  stale: boolean
  watching: boolean
}

/** The kanban task behind a task dispatch, as its card shows it. */
export interface TaskFacts {
  task_id: number
  status: WorkTaskStatus
  /** Its run and version, as a card's [Stop] read them. */
  run_seq: number
  updated_at: string
  /** The project it belongs to. */
  folder_id: number
  branch: string | null
  base_branch: string | null
  files_changed: number | null
  additions: number | null
  deletions: number | null
  /** The pull request its latest delivery reached. */
  pr_url: string | null
  pr_number: number | null
  completion_kind: "merged" | "delivered_pr" | "accepted_without_merge" | null
  conversation_id: number | null
  /** Its live round's connection, while it has one. */
  connection_id: string | null
  started_at: string | null
  finished_at: string | null
  /** Its pull request, as the watch last read it. */
  pr: PrFacts | null
  /** The board's next step for it in review, as "today" words it (A4):
   *  what its work's head offers. Absent where it was not read. */
  next?: TodayReason | null
}

export type ItemKind =
  | "dispatch"
  | "reminder"
  | "followup"
  | "question"
  /** Waiting for another assistant's answer to a message (1.4). */
  | "message"
  | "when_mentioned"
export type ItemStatus = "open" | "waiting" | "done" | "dropped"
export type WaitsFor = "owner" | "agent" | "time" | "external"

/** A day of the week, as a repeat rule names it. */
export type ItemWeekday = "mon" | "tue" | "wed" | "thu" | "fri" | "sat" | "sun"

/** How a matter with a due time comes back (6.1). */
export interface ItemRepeat {
  every: "daily" | "weekdays" | "weekly" | "monthly"
  /** `weekly`: the days it comes on. */
  days?: ItemWeekday[]
  /** `monthly`: the day of the month, 1–31 (past a month's end, its last
   *  day). */
  day?: number
  /** `HH:MM`, the owner's local time. */
  at: string
  /** `YYYY-MM-DD`, the last day it comes on (inclusive). */
  until?: string | null
}

/** What happens when a matter comes due: a reminder card for the owner, or
 *  the assistant woken to do it. */
export type ItemAtDue = "notify" | "act"

/** What the assistant said it would do when the matter comes due. */
export interface ItemActSpec {
  what: string
  dispatch?: Record<string, unknown> | null
}

export interface ItemInfo {
  id: number
  kind: ItemKind
  dispatch_id: number | null
  status: ItemStatus
  waits_for: WaitsFor | null
  summary: string
  on_done: string | null
  origin_timeline_id: number | null
  created_at: string
  updated_at: string
  dispatch_state: DispatchState | null
  /** UTC; the current occurrence's due time. */
  due_at: string | null
  repeat: ItemRepeat | null
  at_due: ItemAtDue | null
  act_spec: ItemActSpec | null
  /** When the current occurrence fired: at or after `due_at`, it did. */
  fired_at: string | null
  /** A `when_mentioned` matter's keywords and how it comes up (6.8). */
  mention?: ItemMention | null
  /** When it was settled, by whom and how: none while open, and for one
   *  settled before this was kept. */
  closed_at?: string | null
  closed_by?: ItemClosedBy | null
  closed_how?: ItemClosedHow | null
  /** A question's: the owner's message answering it, and how it stands
   *  (`linked`: the assistant has it; `interrupted`: its turn did not
   *  finish). */
  answer_row_id?: number | null
  answer_state?: "linked" | "interrupted" | null
  /** A message's: the assistant it waits on. */
  peer?: ItemPeer | null
  /** A message's: what was written, from its line (not codeg's summary of
   *  it), and which way it went. Absent for an older read: show `summary`. */
  written?: string
  direction?: "in" | "out"
}

/** Who stopped a piece of work: the owner on its card or in the
 *  conversation, in its own session, on the board; or its assistant. */
export type StoppedBy =
  | "owner"
  | "owner_in_session"
  | "owner_on_board"
  | "agent"

/** What a [Stop] came to. */
export interface StopReply {
  outcome:
    | "stopped"
    | "already_stopped"
    | "past_stopping"
    | "board_refused"
    | "changed"
  by?: StoppedBy
  reason?: string
  state?: DispatchState
  /** The dispatch as the stop wrote it. */
  updated_at?: string
}

/** Who settled a matter. */
export type ItemClosedBy = "owner" | "agent" | "codeg"

/** How a matter was settled. */
export type ItemClosedHow =
  | "done"
  | "skipped"
  | "stopped"
  | "dropped"
  | "withdrawn"
  | "stopped_waiting"
  | "plan_canceled"
  | "answered"
  | "replied"
  | "gone"
  | "used_up"
  | "expired"
  | "merged"
  | "replaced"

/** The assistant a message's matter waits on (its name when it was
 *  deleted, `gone`). */
export interface ItemPeer {
  id: number
  name: string | null
  avatar: unknown
  gone: boolean
}

/** The owner's act on a matter: the matter as it is now, what takes the
 *  panel's act back, and — a message's dropped — whether the message was
 *  taken back. */
export interface ItemActResult {
  item: ItemInfo
  undo: number | null
  withdrawn: boolean | null
}

/** What an owner's message answering a question keeps on its row
 *  (`data.answers_item`). */
export interface OwnerAnswersItem {
  id: number
  summary: string
  linked_at: string
}

/** How a matter that comes up when the owner mentions something does. */
export interface ItemMention {
  keywords: string[]
  cooldown_hours: number
  max_times: number
  /** UTC. */
  expires_at: string
  /** How many times it came up, and when it last did. */
  times: number
  last_at?: string | null
}

/** A reminder an owner's message brought up, as its row keeps it
 *  (`data.mentioned`). */
export interface MentionHit {
  item_id: number
  bot_id: number
  by: string
  keyword: string
  text: string
  times: number
  max_times: number
}

export interface UsageReading {
  percent: number
  used: number | null
  size: number | null
  source: "live" | "transcript"
}

export interface CompactCheck {
  at: string
  outcome:
    | "below"
    | "compacted"
    | "disabled"
    | "usage_unknown"
    | "no_command"
    | "paused"
    | "skipped_after_attempt"
  percent: number | null
}

export type CompactInitiator = "auto" | "owner" | "agent"

export interface PersonalAgentTurnInfo {
  batch_id: number
  kind: "delivery" | "compaction"
  started_at: string
  compaction_initiator: CompactInitiator | null
  /** It carries the owner's messages (else it gives way when they write). */
  for_owner?: boolean
  /** The notes before a compaction (7.7): it gives way to the owner. */
  flush?: boolean
}

export interface PersonalAgentStatus {
  /** `elsewhere`: another codeg process runs the agent; read-only here. */
  engine: "here" | "elsewhere"
  configured: boolean
  segment: SegmentInfo | null
  connection_id: string | null
  connected: boolean
  turn: PersonalAgentTurnInfo | null
  usage: UsageReading | null
  auto_compact_percent: number
  compact_command: string | null
  last_check: CompactCheck | null
  last_compaction: {
    at: string
    initiator: "auto" | "owner" | null
    status: "ok" | "failed" | "canceled" | "running"
    before_percent: number | null
    after_percent: number | null
  } | null
  queued_messages: number
  pending_events: number
  /** The assistants' messages the owner has not seen yet. */
  unseen: number
  dispatch_running: number
  dispatch_queued: number
  dispatch_limit: number
  pending_permission: boolean
  pending_question: boolean
  last_error: string | null
  workdir: string | null
  /** The reply being written, for a page opened mid-turn. */
  live_reply: LiveReply | null
}

export interface PersonalAgentSnapshot {
  agent: PersonalAgentInfo | null
  status: PersonalAgentStatus
  /** The account's preferences and team: the same for every assistant. */
  account: PersonalAgentAccount
}

/** The owner's preferences (13.5): the items whose feature exists. */
export interface PersonalAgentPrefs {
  reply_length: "short" | "medium" | "long"
  cards: "prefer" | "decisions" | "never"
  when_unsure: "assume" | "ask"
  chat_changes: "apply" | "show"
  confirm_dispatch: "never" | "code" | "always"
  followups: "auto" | "ask"
  messages: "auto" | "ask"
  /** 0 = no limit. */
  loop_rounds: number
  /** A dispatch a restart interrupted: retried at once, or asked first. */
  interrupt_retry: "auto" | "ask"
  /** Automatic retries of one dispatch; 0 = never. */
  retry_rounds: number
  /** A piece of work's questions: the dispatching assistant answers, or the
   *  owner. */
  exec_questions: "assistant" | "owner"
  /** A piece of work's plan approvals. */
  exec_plans: "assistant" | "owner"
  /** Code work an assistant dispatched is checked and accepted on its own
   *  (7.5). */
  auto_accept: "on" | "off"
  /** Before codeg compacts an assistant's context, it notes the day's
   *  points in its log (7.7). */
  flush: "on" | "off"
  /** Work its assistant wants changed after the check: sent back at once, or
   *  put to the owner first. */
  accept_revise: "auto" | "ask"
  /** Rounds of checks one piece of work gets; 0 sends nothing back. */
  accept_rounds: number
  /** A comment an assistant posts on a forge: posted at once, or put to the
   *  owner on an approval card first (7.4). */
  forge_comment: "auto" | "ask"
  /** An issue an assistant closes on a forge. */
  issue_close: "auto" | "ask"
  /** A pull request an assistant merges: when its head is the version to
   *  merge and its checks passed; CNB always asks. */
  pr_merge: "auto" | "ask"
  /** The work a dispatch routine hands out (6.9). */
  routine_dispatch: "auto" | "ask"
  /** A plan an assistant lays out (7.6): started at once, or shown to the
   *  owner first and started on their Start. */
  plans: "auto" | "ask"
  /** The nightly tidy-up of every assistant's memory and the process
   *  skills learned from work that went well (7.7, 7.8): made at once with a
   *  card that undoes it, kept as drafts the owner applies, or not done. */
  tidy: "auto" | "draft" | "off"
  /** A watched pull request whose checks failed (7.4): fixed by its task,
   *  the owner asked first, or only told. */
  ci_failure: "fix" | "ask" | "tell"
  /** One that conflicts with its base: its task merges the base in, or the
   *  owner is asked first. */
  pr_conflict: "auto" | "ask"
  /** Review feedback from those who can write to the repository: handed to
   *  the task at once, or the owner asked first. */
  review_feedback: "auto" | "ask"
  /** Comments from those who cannot: the assistant judges, or the owner is
   *  asked. */
  outsider_comments: "auto" | "ask"
  /** Rounds codeg starts by itself to fix one pull request; 0 is never. */
  ci_rounds: number
  /** Hours a watched pull request's checks may run with no result before
   *  it is the owner's (1–48, 6.6). */
  pr_checks_wait_hours: number
  /** Days it may wait for its review before it is (1–14). */
  pr_review_wait_days: number
  /** The owner's time zone: `system` (follow the system's) or an IANA
   *  name (1.12). */
  time_zone: string
  /** Whether codeg records when the owner is in codeg, to learn their usual
   *  hours (1.12). */
  presence: "on" | "off"
  /** Off: the assistants reach the owner only with their reminders (1.13). */
  proactive: "on" | "off"
  /** How urgent news reaches the owner. */
  urgent_via: "system_attention" | "system" | "in_page"
  /** How normal news reaches the owner. */
  normal_via: "system" | "in_page" | "today"
  /** How low news reaches the owner: only in "Today", or one merged
   *  notification at most every two hours. */
  low_via: "today" | "digest"
  /** While the owner types: minutes after they stop before normal news is
   *  sent, merged; 0 = sent as usual. */
  focus_wait: number
  /** Quiet hours: outside the usual hours (22:00–08:00 until learned), a
   *  fixed span, or none. */
  quiet_hours: "auto" | "fixed" | "none"
  /** The fixed span, `HH:MM`. */
  quiet_from: string
  quiet_to: string
  /** What still comes through in quiet hours. */
  quiet_lets: "reminders" | "urgent"
  /** "Tomorrow morning" in reminders: when the owner's day usually starts,
   *  or a fixed time. */
  morning: "hours" | "fixed"
  /** The fixed morning, `HH:MM`. */
  morning_at: string
  /** The projects the assistants keep an eye on: every open one, new ones
   *  too (`"all"`), or only these (project ids). */
  projects: "all" | number[]
  level_reminder: PersonalAgentNewsLevel
  level_forwarded: PersonalAgentNewsLevel
  level_approval: PersonalAgentNewsLevel
  level_waiting: PersonalAgentNewsLevel
  level_question: PersonalAgentNewsLevel
  level_confirm: PersonalAgentNewsLevel
  level_stuck: PersonalAgentNewsLevel
  level_done: PersonalAgentNewsLevel
  level_reply: PersonalAgentNewsLevel
  level_exchange: PersonalAgentNewsLevel
  level_changed: PersonalAgentNewsLevel
  level_answered: PersonalAgentNewsLevel
  level_acceptance: PersonalAgentNewsLevel
  level_used_up: PersonalAgentNewsLevel
  level_forge: PersonalAgentNewsLevel
  level_pr_ready: PersonalAgentNewsLevel
  level_pr: PersonalAgentNewsLevel
  level_routine: PersonalAgentNewsLevel
  level_routine_paused: PersonalAgentNewsLevel
  /** codeg's proposal cards about what is stuck on the owner (6.7). */
  level_proposal: PersonalAgentNewsLevel
  /** codeg's other proposal cards. */
  level_proposal_low: PersonalAgentNewsLevel
  /** The morning brief and the wrap-up (6.4, 6.5). */
  level_brief: PersonalAgentNewsLevel
  /** What an assistant changed in its memory, persona or rules (7.7). */
  level_memory: PersonalAgentNewsLevel
  /** A plan carried out to its end, and a stuck one (7.6). */
  level_plan: PersonalAgentNewsLevel
  level_plan_stuck: PersonalAgentNewsLevel
  /** codeg's proposal rules (6.7): each on or off, with its threshold. */
  rule_failed: "on" | "off"
  rule_failed_hours: number
  rule_review: "on" | "off"
  rule_review_hours: number
  rule_session: "on" | "off"
  rule_session_minutes: number
  rule_pr_review: "on" | "off"
  rule_pr_review_days: number
  rule_uncommitted: "on" | "off"
  rule_uncommitted_hours: number
  rule_idle: "on" | "off"
  rule_idle_days: number
  rule_behind: "on" | "off"
  rule_repeat: "on" | "off"
  rule_repeat_count: number
  /** The assistants' own suggestions (`suggest: true`). */
  rule_suggest: "on" | "off"
  /** The morning brief (6.4): whether there is one, when it is prepared —
   *  a quarter of an hour before the usual start, or at `brief_at` — its
   *  parts, and how many suggestions it may make (0: none). */
  brief: "on" | "off"
  brief_time: "hours" | "fixed"
  brief_at: string
  brief_needs: "on" | "off"
  brief_night: "on" | "off"
  brief_bots: "on" | "off"
  brief_schedule: "on" | "off"
  brief_loose: "on" | "off"
  brief_yesterday: "on" | "off"
  brief_suggestions: number
  /** The day's wrap-up (6.5): near the end of the usual day and when asked,
   *  only when asked, or never brought. */
  wrap: "auto" | "ask" | "off"
  /** "Tonight I can do" in the wrap-up. */
  wrap_tonight: "on" | "off"
  /** The computer kept awake while work chosen for tonight runs (desktop). */
  keep_awake: "on" | "off"
  /** The menu bar shows the busy assistant's face, the unread count and
   *  the recent assistants (10.10; desktop). */
  menubar: "on" | "off"
  /** The dock badge counts the assistants with unread (10.10; desktop). */
  dock_badge: "on" | "off"
  /** The time machine searches every conversation in codeg (8.2). */
  history_sessions: "on" | "off"
  /** The time machine searches the board's tasks (8.2). */
  history_tasks: "on" | "off"
  /** codeg counts how the owner answers each kind of card and lowers a
   *  proposal rule whose cards they keep dismissing (5.2). */
  reactions: "on" | "off"
  /** The weekly review (6.6): in the first morning brief of each week, in
   *  Friday's wrap-up, or not at all. */
  weekly_review: "brief" | "wrap" | "off"
  /** The weekly review asks whether to show changes first when the owner
   *  undoes many of those made at their word. */
  rule_undo: "on" | "off"
  /** The weekly review asks whether to hide or delete a work assistant
   *  not woken for two weeks. */
  rule_idle_bot: "on" | "off"
}

/** codeg's proposal rules (6.7). */
export const PROPOSAL_RULES = [
  "failed",
  "review",
  "session",
  "pr_review",
  "uncommitted",
  "idle",
  "behind",
  "repeat",
  "suggest",
  "undo",
  "idle_bot",
] as const
export type ProposalRule = (typeof PROPOSAL_RULES)[number]

/** One proposal rule's record, as the preferences show it. */
export interface ProposalRuleView {
  rule: ProposalRule
  /** ISO 8601: when the owner muted it from a card (it is off since). */
  muted_at: string | null
  /** ISO 8601: when codeg lowered it, the owner having dismissed three of
   *  its cards in a row. */
  quiet_since: string | null
  /** Its cards in the last 30 days. */
  raised: number
  acted: number
  dismissed: number
}

/** How much a kind of news may interrupt the owner (6.2). */
export type PersonalAgentNewsLevel = "urgent" | "normal" | "low"

export type PersonalAgentPrefKey = keyof PersonalAgentPrefs

/** Payload of `personal-agent://notify` (1.13): something to tell the
 *  owner, routed by the backend.
 *  - `posted`: the desktop backend posted the OS notification itself;
 *  - `toast`: a codeg window has the focus — that window shows it in page;
 *  - `system`: none has — one window or tab posts the OS notification. */
export interface PersonalAgentNotify {
  id: string
  mode: "toast" | "system" | "posted"
  level: PersonalAgentNewsLevel
  bot_id: number | null
  /** The assistant's name, or a merged title. */
  title: string
  /** The news, then a line saying why it is told now. */
  body: string
  /** The body when notification contents are hidden. */
  hidden_body: string
  /** Urgent: draw the owner back (Dock bounce, taskbar flash). */
  attention: boolean
  /** The owner wants it on the page only: never a system notification. */
  in_page: boolean
  link: PersonalAgentNotifyLink | null
  avatar: BotAvatar | null
}

export type PersonalAgentNotifyLink =
  | { kind: "bot"; bot_id: number; row_id: number | null }
  | { kind: "conversation"; conversation_id: number; folder_id: number | null }

export const PERSONAL_AGENT_NOTIFY_EVENT = "personal-agent://notify"

/** What a "Today" row waits on the owner for (today.rs `task_reason`). */
export type TodayReason =
  | "failed"
  | "accepted_queued"
  | "merge_queued"
  | "accepted_unchecked"
  | "needs_delivery"
  | "merge_ready"
  | "review"
  // Just failed: its assistant has a moment to pick it up first (B6).
  | "looking"

/** What a row of "Today" is (6.3, 1.14). */
export type TodayRowKind =
  // Waits on the owner: an assistant's card or ask, as its news is named …
  | "approval"
  | "forwarded"
  | "question"
  | "confirm"
  | "stuck"
  | "waiting"
  // … an acceptance card to answer (7.5), a routine codeg paused (6.9), a
  // watched pull request fixed as often as allowed (7.4), a plan stuck on
  // a step (7.6) …
  | "acceptance"
  | "routine_paused"
  | "used_up"
  | "plan_stuck"
  // … an assistant's suggestion, handed-out work that failed, a board task,
  // a session, a reminder that came due.
  | "proposal"
  | "failed"
  | "task"
  | "session"
  | "reminder"
  // Watching: handed-out work (and board tasks, above).
  | "dispatch"
  // The rest of the day: a matter with a time.
  | "item"
  // Done today: handed-out work, or a check of a message the owner asked
  // about (a check under acceptance is its work's, not listed).
  | "finished"
  | "checked"
  | "answered"
  | "changed"
  // What an assistant remembered (7.7).
  | "memory"
  // An assistant's nightly tidy-up, and a process skill it wrote (7.7,
  // 7.8): done today, or a draft waiting on the owner.
  | "tidy"
  | "skill"
  // Something an assistant did on a forge (7.4).
  | "forge"
  // A watched pull request: one to merge (waits on the owner), one watched,
  // one merged today.
  | "pr_ready"
  | "pr"
  | "pr_merged"
  // One codeg gave up reading today (not found, read after read): the
  // activity's done today alone (6.6).
  | "pr_gone"
  // A routine (6.9): one that runs later today, a run under way, a report.
  | "routine"
  | "routine_run"
  // One of codeg's proposal rules (6.7) whose thing no other row stands
  // for: a pull request waiting for review, changes left uncommitted, a
  // matter gone quiet, a new project.
  | "rule"
  | "routine_report"
  /** A matter settled today, with who did it and how. */
  | "matter_closed"

export interface TodayRow {
  /** The same thing keeps the same key across reads. */
  key: string
  kind: TodayRowKind
  /** How urgent a wait is, by the owner's levels. */
  level?: PersonalAgentNewsLevel
  /** The assistant it is about; `null`: the owner's own session or task. */
  bot_id: number | null
  project: { id: number; name: string } | null
  title: string
  text: string | null
  /** ISO 8601: when it began waiting, is due, ended. */
  at: string
  /** A task's status, a dispatch's state, what a session waits for
   *  (`permission` / `question` / `plan`), a matter's `<kind>:<notify|act>`,
   *  a change's `acted` / `undone`, an answer's request. */
  state: string | null
  row_id: number | null
  dispatch_id: number | null
  task_id: number | null
  conversation_id: number | null
  item_id: number | null
  notice_id: number | null
  /** The routine it is, or is a run of (6.9). */
  routine_id?: number | null
  agent_type: string | null
  /** The owner can take it back here. */
  undo: boolean
  /** What a board task or failed work waits on the owner for (today.rs
   *  `task_reason`): put into a sentence and a button. */
  reason?: TodayReason | null
  /** A setting `changed` for the owner: its card's `changes` and the
   *  `names` they use, to word it as the card does (its `title` names a
   *  setting by its key). */
  changes?: { changes: unknown; names: unknown } | null
  /** A board task being checked: the check's own work and its round (C1). */
  check_dispatch_id?: number | null
  round?: number | null
  /** An acceptance waiting on the owner whose task is queued to merge. */
  queued?: boolean
  /** A matter settled today (`matter_closed`): who settled it and how;
   *  the matter's kind is `state`. */
  closed_by?: ItemClosedBy | null
  closed_how?: ItemClosedHow | null
  /** ... a message's: the assistant it waited on. */
  peer?: ItemPeer | null
  /** ... what takes the owner's act on the panel back
   *  (`personalAgentItemUndo`), while it still can be. */
  matter_undo?: number | null
  /** ... a message's: what was written, from its line, and which way it
   *  went. */
  written?: string
  direction?: "in" | "out"
}

/** "Today": every assistant's, in four groups. */
export interface PersonalAgentToday {
  needs: TodayRow[]
  watching: TodayRow[]
  schedule: TodayRow[]
  done: TodayRow[]
  day_start: string
  day_end: string
  at: string
  /** The handed-out work rows point at. */
  dispatches: DispatchInfo[]
  /** The morning brief or the wrap-up being prepared (6.4). */
  brief?: TodayBrief | null
  /** Rows of open acceptance cards nothing can be done on any more (C1). */
  stale_acceptance?: number[]
}

/** One thing in the activity list (C1): "today"'s row of it, the matter it
 *  stands for, or a routine. */
export interface ActivityRow {
  /** Unique in the list. */
  key: string
  /** The assistant it is of: what its actions go to (another's, on the
   *  primary's page); null, the owner's own. */
  bot_id: number | null
  /** The thing it is, kept across groups and reads: what its unfolding is
   *  kept by. */
  thing: string
  today: TodayRow | null
  item: ItemInfo | null
  routine: Routine | null
  /** The card of a matter's latest firing with no "today" row. */
  card_row_id: number | null
  /** Its reminder card while it is open: what [Hand to ...] answers. */
  card_notice_id?: number | null
  /** ... handed to its assistant: what [Hand it again] answers. */
  hand_notice_id?: number
  /** Rows of the same chain it stands for: a message its sender waits on
   *  an answer to while the receiver does this work for it. */
  folded?: ActivityRow[]
  /** Why it is in its group: what it waits on (5.2). */
  why?: RowWhy
  /** Under way: what [Stop] stops (every row under way has one). */
  stop?: RowStop
  /** The card it is, as its buttons answer it. */
  notice?: RowNotice
  /** The watched pull request it is of. */
  pr?: RowPr
  /** The routine run that handed out its work. */
  run?: RunRef
  /** A board task's row: the task as it read it — what an act on it from
   *  the row holds to. */
  task?: RowTask
  /** What it asks the owner, answered on the row (7.5). */
  ask?: RowAsk
  /** A row waiting on the owner: what [Ignore] sends back — the row as it
   *  stands. Ignored, it is out of every list until it moves on. */
  dismiss?: string
}

/** Whose commands answer a row's ask: the assistant's own request
 *  (`personalAgent*`), a session's (`acp*` on its connection), an
 *  executor's forwarded to the owner (`personalAgentAskAnswer`). */
export type AskVia = "assistant" | "session" | "ask"

/** What a row waiting on the owner asks, as it is answered there (7.5). */
export type RowAsk =
  | {
      kind: "permission"
      via: AskVia
      connection_id?: string
      request_id: string
      tool_call: unknown
      options: PermissionOptionInfo[]
      queued?: number
    }
  | {
      kind: "question"
      via: AskVia
      connection_id?: string
      ask_id?: number
      question_id: string
      questions: QuestionSpec[] | null
    }
  | {
      kind: "plan"
      via: AskVia
      connection_id?: string
      ask_id?: number
      approval_id: string
      plan: string
    }
  | {
      kind: "choice"
      notice_id: number
      options: { key: string; label: string }[]
    }

/** A board task as a row read it. */
export interface RowTask {
  id: number
  run_seq: number
  updated_at: string
  /** The assistant's work it is of; null, the owner's own. */
  dispatch_id: number | null
}

/** Why a row is in its group, for its chip (5.2). */
export type RowWhy =
  | { kind: "no_reply"; peer: number }
  | { kind: "unfinished" }
  | { kind: "nobody_fixing"; cause: "checks" | "conflict" }
  | { kind: "fix_pending" }
  | { kind: "fixing" }
  | { kind: "platform_blocked" }
  | { kind: "merge_queued" }
  | { kind: "merging" }
  | { kind: "check_preparing" }
  | { kind: "check_settling" }
  | { kind: "queued"; bot: number }
  | { kind: "redelivering"; bot: number }
  | { kind: "in_turn"; bot: number }
  | { kind: "looking"; bot: number }
  | { kind: "no_trigger" }
  | { kind: "failed" }
  /** A watched pull request codeg cannot read (6.6): `auth`, `no_account`,
   *  `config`, `network`, `api`, `timeout`. */
  | { kind: "read_failed"; error: string }
  | { kind: "checks_slow"; hours: number }
  | { kind: "review_pending" }
  | { kind: "review_slow"; days: number }

/** What [Stop] on a row under way stops. */
export type RowStop =
  | { kind: "dispatch"; id: number }
  | { kind: "task"; id: number; run_seq?: number | null }
  | { kind: "turn"; bot: number; batch: number }

export interface RowNotice {
  id: number
  kind: string
  phase?: string
  /** An acceptance's: it says what sending the work back would. */
  has_message?: boolean
  /** Its notice as it stands: what an Ignore on the row answers to. */
  updated_at?: string
}

export interface RowPr {
  watch_id: number
  number: number
  provider: string
  url?: string
  head_sha?: string
  is_mr: boolean
}

export interface RunRef {
  run_id: number
  routine_id: number
  title: string
}

/** The activity's five groups (5.1), by whose turn it is. */
export interface ActivityGroups {
  /** The owner's: nobody else moves it on. */
  needs: ActivityRow[]
  /** The assistants' suggestions: one line, not counted. */
  suggestions: ActivityRow[]
  /** An agent's, at it now: each with what stops it. */
  running: ActivityRow[]
  /** Something outside's: codeg goes on with it on its own. */
  watch: ActivityRow[]
  next: ActivityRow[]
  done: ActivityRow[]
  /** `needs` counted: no suggestion among it. */
  waiting: number
  pill: { count: number; first: string | null }
}

/** The activity tab's one list (C1). */
export interface PersonalAgentActivity {
  /** The five groups; an older codeg sends the four below alone. */
  groups?: ActivityGroups
  /** What this codeg's list can do (`groups_v2`, ...). */
  capabilities?: string[]
  needs: ActivityRow[]
  watching: ActivityRow[]
  next: ActivityRow[]
  done: ActivityRow[]
  /** What waits on the owner: the badge and the group's head. */
  waiting: number
  /** The primary's pill: "today"'s count and the first of them. */
  pill: { count: number; first: string | null }
  brief: TodayBrief | null
  /** Acceptance cards on the timeline nothing can be done on any more. */
  stale_acceptance: number[]
  /** Open cards on the timeline the owner ignored as they stand: waiting
   *  on nobody. Left out by an older codeg. */
  ignored_cards?: number[]
  /** What the assistant's own prompts among `ignored_cards` were asked
   *  under (a permission's request id, a question's, a plan approval's).
   *  Left out by an older codeg. */
  ignored_prompts?: string[]
  /** The work (dispatch ids) the owner ignored that still stands as it did
   *  then: its card says it was. Left out by an older codeg. */
  ignored_work?: number[]
  dispatches: DispatchInfo[]
  day_start: string
  day_end: string
  as_of: string
}

/** A morning brief or a wrap-up "today" mentions. */
export interface TodayBrief {
  id: number
  kind: "brief" | "wrap"
  state: string
  row_id: number | null
}

/** A work assistant's line in a morning brief (6.4). */
export interface BriefBotLine {
  bot_id: number
  name: string
  done: number
  done_titles: string[]
  doing: string[]
  stuck: number
  stuck_text: string | null
}

/** A loose end in a morning brief: a matter untouched for a week, a
 *  worktree with changes left uncommitted, a session left in progress. */
export interface BriefLoose {
  kind: "item" | "worktree" | "session"
  id: number
  bot_id: number | null
  title: string
  project: string | null
  since: string
}

/** A message a "tonight" card sent, and what came back (6.5). */
export interface BriefTonightMessage {
  id: number
  to_bot_id: number
  to_name: string
  text: string
  state: string
  reply: string | null
  at: string
}

/** What codeg gathered for a morning brief or a wrap-up (6.4, 6.5): the
 *  card codeg writes itself, with no brain to write it, draws these. */
export interface BriefMaterial {
  kind: "brief" | "wrap"
  day: string
  since: string
  at: string
  needs: TodayRow[]
  night: TodayRow[]
  tonight: TodayRow[]
  tonight_messages?: BriefTonightMessage[]
  schedule: TodayRow[]
  running: TodayRow[]
  tomorrow?: TodayRow[]
  bots: BriefBotLine[]
  loose: BriefLoose[]
  yesterday: {
    date: string
    total: number
    by_project: [string, number][]
    by_agent: [string, number][]
  } | null
  hours: string | null
  suggestions: number
  dispatches: DispatchInfo[]
  off?: string[]
  /** What codeg sees of the owner lately (5.2). */
  owner?: string | null
  /** The weekly review, when this one carries it (6.6). */
  week?: BriefWeek | null
  /** The assistants' tidy-ups since the last brief, a line each (7.7). */
  tidied?: TodayRow[]
}

/** A name and how many, in the weekly review. */
export interface BriefWeekCount {
  id: number
  name: string
  n: number
}

/** One assistant's tokens in the week: its brain's and its handed-out
 *  work's. */
export interface BriefWeekTokens {
  bot_id: number
  name: string
  own: number
  handed_out: number
}

/** The weekly review (6.6, 3.1): the week's figures from codeg's records. */
export interface BriefWeek {
  label: string
  first: string
  last: string
  so_far: boolean
  dispatched: number
  by_bot: BriefWeekCount[]
  by_mode: Record<string, number>
  completed: number
  failed: number
  settled: number
  first_pass: number
  caught: number
  retried: number
  routine_done: number
  /** Rounds codeg ran by itself on a pull request's failed checks or
   *  conflict; absent from a review made before it was counted. */
  ci_fixed?: number
  merged: number
  asked: number
  plans: number
  answered_by: BriefWeekCount[]
  forwarded: number
  messages: number
  threads: number
  loops: number
  tokens: number
  tokens_by_day: [string, number][]
  tokens_by_bot: BriefWeekTokens[]
  unblock_minutes: number | null
  unblocked: number
  unblock_before: number | null
  held: { merged: number; deferred: number; kept: number }
  briefs: number
  wraps: number
  tonight: number
  proposals: number
  proposals_taken: number
  proposals_dismissed: number
  muted_rules: string[]
  lowered: string[]
  changes: number
  changes_undone: number
  memory: number
  memory_undone: number
  reminders: number
  reminders_done: number
  reminders_snoozed: number
  repeat_offers: number
  idle_items: number
  hours_note: string | null
  asks: {
    rule: "undo" | "idle_bot"
    bot_id: number | null
    name: string | null
    undone: number
    made: number
    since: string | null
  }[]
}

/** A project the projects card lists when getting to know the owner (5.4,
 *  1.15): where its remote is, and whether an account serves that forge. */
/** What codeg knows of a project's forge from this machine alone. */
export type PersonalAgentProjectForge =
  /** An account serves its host. */
  | { kind: "account"; provider: ForgeProviderId; host: string }
  /** On a public forge codeg speaks, no account for it yet. */
  | { kind: "no_account"; provider: ForgeProviderId; host: string }
  /** Another host: self-hosted, or a forge codeg does not speak. */
  | { kind: "other"; host: string }
  /** No forge remote. */
  | { kind: "none" }
  /** Not known (git or the accounts could not be read). */
  | { kind: "unknown" }

/** A project the assistants may keep an eye on (`prefs.projects`). */
export interface PersonalAgentMeetProject {
  id: number
  name: string
  path: string
  forge: PersonalAgentProjectForge
}

/** One answer on a native card of several questions: a choice's letter, or
 *  the owner's own words. */
export interface PersonalAgentChoicePick {
  key?: string
  text?: string
}

/** Whether the owner is in codeg now, as one window's beat leaves it. */
export interface PersonalAgentPresence {
  present: boolean
  /** Their last input in any window, ISO 8601. */
  last_active: string | null
}

/** One kind of day's usual hours: minutes after its midnight; `end` may
 *  pass 1440 (a late night belongs to its evening). */
export interface PersonalAgentDayHours {
  start: number
  end: number
  /** Known: learned from the record, or set by the owner; else the
   *  defaults (09:00–18:00). */
  learned: boolean
  /** The days it was learned from. */
  days: number
  /** The owner set it: it stands whatever is learned. */
  set: boolean
}

/** Where a time machine search looks (8.2). */
export type PersonalAgentHistoryScope =
  | "all"
  | "timeline"
  | "sessions"
  | "tasks"
  | "messages"

/** One thing the time machine found: a timeline row, a message between
 *  assistants, a conversation (its best matching part), a board task. */
export interface PersonalAgentHistoryHit {
  source: "timeline" | "message" | "session" | "task"
  ref_id: number
  /** Who said it: owner, assistant, agent, codeg, message, task, title,
   *  prompt. */
  role: string
  title: string | null
  /** The words around the match, each match between U+0002 and U+0003. */
  excerpt: string
  at: string
  project_id: number | null
  project: string | null
  agent_type: string | null
  bot_id: number | null
  bot_name: string | null
  peer_bot_id: number | null
  peer_name: string | null
  /** The timeline row it opens at. */
  row_id: number | null
  /** The conversation it opens. */
  conversation_id: number | null
  /** How many of its parts matched (a conversation's turns). */
  matches: number
}

/** How far the time machine's index is (About you). */
export interface PersonalAgentHistoryStatus {
  documents: number
  sessions_done: number
  sessions_total: number
  sessions_on: boolean
  tasks_on: boolean
  /** A pass over the conversations is going. */
  reading: boolean
}

export interface PersonalAgentHistoryResults {
  hits: PersonalAgentHistoryHit[]
  /** One or two characters: only the last 90 days were looked through. */
  short: boolean
  status: PersonalAgentHistoryStatus
}

/** A project the owner worked in (5.1). */
export interface PersonalAgentProjectSeen {
  folder_id: number
  name: string
  /** Conversations with activity in the last 7 / 30 days. */
  recent: number
  sessions: number
  last_at: string
  /** The owner asked codeg not to mind it. */
  excluded: boolean
}

/** An agent's share of the owner's conversations (5.1). */
export interface PersonalAgentAgentShare {
  agent_type: string
  sessions: number
  percent: number
}

/** How the owner answered one kind of card (5.1). */
export interface PersonalAgentCardReaction {
  kind: string
  raised: number
  acted: number
  dismissed: number
  muted: number
  undone: number
  expired: number
  open: number
  /** The median minutes to act. */
  act_minutes: number | null
}

/** How an assistant's handed-out work went over the last 30 days (2.11). */
export interface PersonalAgentGrade {
  dispatches: number
  settled: number
  first_pass: number
  /** Percent; `null` with nothing settled. */
  first_pass_rate: number | null
  avg_minutes: number | null
}

/** The work one assistant handed out on one agent one way (7.9). */
export interface PersonalAgentGradeCell {
  /** Who handed it out; `null` from before there were several. */
  bot_id: number | null
  agent_type: AgentType
  /** The agent's name, the latest one it went by. */
  agent: string
  mode: DispatchMode
  grade: PersonalAgentGrade
}

export interface PersonalAgentGrades {
  /** By assistant id. */
  bots: Record<string, PersonalAgentGrade>
  /** Apart: assistant × agent × mode, the most work first. */
  cells: PersonalAgentGradeCell[]
}

/** A change on the "about you" page (5.3). */
export type PersonalAgentProfileOp =
  | {
      op: "hours"
      day: "workday" | "restday"
      start?: string | null
      end?: string | null
    }
  | { op: "project"; folder_id: number; excluded: boolean }
  | { op: "clear" }

/** The "about you" page (13.5, 1.12, 2.11). */
export interface PersonalAgentProfile {
  /** As set: `system` or a zone's name. */
  time_zone: string
  /** The zone in effect. */
  zone: string
  system_zone: string
  zones: string[]
  /** The record is kept. */
  presence: boolean
  present: boolean
  last_active: string | null
  hours: {
    workday: PersonalAgentDayHours
    restday: PersonalAgentDayHours
  }
  /** What the record alone says: what the hours go back to. */
  learned_hours: {
    workday: PersonalAgentDayHours
    restday: PersonalAgentDayHours
  }
  /** The days the hours are learned from. */
  learn_days: number
  /** How the owner answers cards is counted. */
  reactions: boolean
  /** What is seen counts from here (30 days back, or since cleared). */
  seen_since: string
  cleared_at: string | null
  projects: PersonalAgentProjectSeen[]
  /** Not-minded projects not among those seen: `[id, name]`. */
  excluded: [number, string][]
  agents: PersonalAgentAgentShare[]
  /** Empty with the record of their answers off. */
  cards: PersonalAgentCardReaction[]
}

export interface PersonalAgentAccount {
  prefs: PersonalAgentPrefs
  /** What the items add up to: a preset, or `custom`. */
  automation_level: "standard" | "ask_more" | "custom"
  /** The disturbance level the notification items add up to (13.4). */
  disturb_level: "quiet" | "standard" | "more" | "custom"
}

/** One item to change: `prefs.<item>`, `prefs.automation_level`,
 *  `prefs.disturb_level`, `own.<item>`. */
export interface PersonalAgentSettingChange {
  key: string
  value: unknown
}

export interface PersonalAgentApplied {
  key: string
  from: unknown
  to: unknown
}

/** One of the owner's assistants, as the roster lists it. */
export interface PersonalAgentBotSummary {
  id: number
  kind: PersonalAgentBotKind
  uid: string | null
  name: string
  avatar: BotAvatar
  hidden: boolean
  /** Whether it has a brain yet (D3). */
  has_brain: boolean
  /** The collaboration settings' assistant it was converted from. */
  legacy_assistant_id: number | null
  /** The agent its work runs on (what an @-mention hands work to); null
   *  when codeg does not know it. Absent from an older backend. */
  work_agent_type?: AgentType | null
  created_at: string
}

/** A document an assistant wrote in its working directory. */
export interface PersonalAgentOutputDoc {
  /** Relative to the working directory. */
  path: string
  modified_at: string
  size: number
}

/** How the owner arranged an assistant on the roster (4.14). */
export interface RosterFlags {
  sort_order: number
  pinned_at: string | null
  section: string | null
  hidden: boolean
  muted: boolean
  unread_mark: boolean
  notify: boolean
}

/** What the owner does to an assistant on the roster. */
export type RosterAct =
  | { act: "pin" }
  | { act: "unpin" }
  | { act: "section"; name: string | null }
  | { act: "hide" }
  | { act: "show" }
  | { act: "mute" }
  | { act: "unmute" }
  | { act: "mark_unread" }
  | { act: "mark_read" }
  | { act: "order"; ids: number[] }
  | { act: "notify"; on: boolean }

/** Whether an assistant works now (8.3). */
export type BotWorkState = "busy" | "idle" | "done"
/** What it wants of the owner (8.3). */
export type BotAttention = "needs_you" | "unread" | "none"
/** The face the backend computes; `stuck` is the page's own (waiting on
 *  the owner past two minutes). */
export type BotFaceState =
  | "idle"
  | "thinking"
  | "working"
  | "waiting"
  | "done"
  | "failed"
  | "sleeping"
/** A face as drawn: the backend's, or `stuck`. */
export type BotLook = BotFaceState | "stuck"

/** The first of what waits on the owner, and how many. */
export interface BotNeedsYou {
  kind:
    | "question"
    | "permission"
    | "plan"
    | "confirm"
    | "uncertain"
    | "loop"
    | "choice"
    | "changed"
    | "input"
    | "acceptance"
    /** A watched pull request ready to merge (7.4). */
    | "mergeable"
    /** A routine codeg paused (6.9). */
    | "routine_paused"
    /** A watched pull request codeg fixed as often as allowed (7.4). */
    | "pr_gave_up"
    /** A plan stuck on a step (7.6). */
    | "plan_stuck"
    | string
  text: string
  since: string
  row_id: number | null
  count: number
}

/** One step in a short line (8.4): being done, or done. */
export interface StepLine {
  n: number
  kind: string
  target?: string
  status?: string
  awaiting?: boolean
  started_at: string
  added?: number
  removed?: number
  passed?: number
  failed?: number
  exit_code?: number
  hits?: number
  dispatch_id?: number
  /** That dispatch's board task: what the owner knows it by. */
  work_task_id?: number
  /** That dispatch's title: what work with no board task is shown by. */
  work_title?: string
}

export interface BotActivity {
  step: StepLine
  /** The handed-out work it is from (its brain at rest). */
  work?: { dispatch_id: number; work_task_id?: number; title: string }
  /** The brain's turn: picks the wording that rotates. */
  turn?: number
}

export interface BotHandWork {
  dispatch_id: number
  title: string
  mode: DispatchMode
  state: DispatchState
  work_task_id: number | null
  conversation_id: number | null
  /** Where it stands on the PR ladder (8.5). */
  ladder: Ladder
  /** Its pull request, watched. */
  pr: PrFacts | null
  /** The owner ignored it as it stands (its row waiting on them, or its
   *  card): still on its hands, not a line that waits on them. */
  ignored?: boolean
}

export interface BotAwaitedReply {
  message_id: number
  to_bot_id: number
  to_name: string
}

/** One assistant's live state (8.3). */
export interface BotLive {
  bot_id: number
  work: BotWorkState
  attention: BotAttention
  needs: BotNeedsYou | null
  unread: number
  activity: BotActivity | null
  /** This process can tell the activity (it runs the assistants). */
  activity_known: boolean
  work_on_hand: BotHandWork[]
  awaiting: BotAwaitedReply[]
  /** Its face at rest. */
  face: BotFaceState
  /** A turn or a piece of work just done (or failed), over `face` till
   *  `until`. */
  flash: { face: BotFaceState; until: string } | null
  connected: boolean
  last_line: { text: string; at: string } | null
  last_activity_at: string | null
  updated_at: string
  /** A busy state not renewed by then is stale. */
  expires_at: string | null
}

/** An assistant on the roster. */
export interface RosterEntry extends PersonalAgentBotSummary {
  roster: RosterFlags
  live: BotLive
  /** The head of its persona, as the team list reads it: from the first
   *  line of its `SOUL.md` on, line breaks folded, 200 characters. */
  persona: string
  /** A work assistant whose persona is still its default file. */
  persona_unwritten: boolean
}

/** Payload of `personal-agent://bots`. */
export type BotsChange =
  | { kind: "live"; bot_id: number; live: BotLive }
  | { kind: "roster" }

/** Where a value codeg picked for the owner came from (10.5). */
export type PickedFrom = "given" | "other_config" | "agent"

export interface PickedOption {
  id: string
  name: string
  value: string
  value_label: string
  from: PickedFrom
}

export interface BotCreateDraft {
  name: string
  /** The uid the page previewed the default face with. */
  uid?: string | null
  /** Its persona's first paragraph; empty: the default sentence, until it
   *  writes its own. */
  persona?: string | null
  avatar?: BotAvatar | null
  /** What its work runs on (D1); absent: a copy of its brain. */
  work?: WorkChoice | null
  locale?: string | null
}

/** A work assistant made — or, when the agent's options could not be read,
 *  what the editor opens with instead. */
export interface BotMade {
  bot: PersonalAgentBotSummary | null
  options_unavailable: { agent_type: AgentType; why: string } | null
}

/** What deleting a work assistant touches (4.14). */
export interface BotImpact {
  bot_id: number
  name: string
  /** It is the primary: its running work is stopped (nobody to hand it
   *  to), and it can be deleted only once `workers` is empty. */
  primary?: boolean
  /** The primary's only: the work assistants still there, to delete first. */
  workers?: { bot_id: number; name: string }[]
  running: {
    dispatch_id: number
    /** Its board task: what the owner knows it by. */
    work_task_id: number | null
    title: string
    mode: DispatchMode
    state: DispatchState
  }[]
  unanswered_messages: number
  /** Its plans still going: they stop (7.6). */
  plans: { plan_id: number; title: string }[]
  /** Steps of other assistants' plans handed to it, not done yet. */
  plan_steps: {
    plan_id: number
    plan_title: string
    bot_name: string
    seq: number
    title: string
  }[]
  workdir: string
  workdir_custom: boolean
}

/** Where a plan stands (7.6). */
export type PlanState =
  | "draft"
  | "running"
  | "stuck"
  | "stopped"
  | "done"
  | "canceled"

/** Where a plan's step stands. */
export type PlanStepState =
  | "pending"
  | "running"
  | "done"
  | "failed"
  | "canceled"
  | "stopped"

/** One step of a plan, as its card shows it. */
export interface PlanStepView {
  seq: number
  title: string
  /** Another assistant, or the plan's own (`self`). */
  target_kind: "bot" | "self"
  target_id: number
  target_name: string
  agent_type?: AgentType
  face?: unknown
  mode: DispatchMode | null
  project_id: number | null
  project_name: string | null
  deliverable: "change" | "report" | null
  prompt: string
  done_when: string | null
  depends_on: number[]
  state: PlanStepState
  confirmed: boolean
  ready: boolean
  ladder: string | null
  dispatch_id: number | null
  message_id: number | null
  work_task_id: number | null
  conversation_id: number | null
  conversation_folder_id: number | null
  result: string | null
  error: string | null
  started_at: string | null
  ended_at: string | null
}

/** One line of a change to a plan. */
export interface PlanChangeItem {
  kind: "added" | "changed" | "removed" | "retry" | "title" | "goal" | string
  seq?: number
  title?: string
  fields?: string[]
}

/** A change made to a plan, as its card lists it. */
export interface PlanChangeView {
  index: number
  at: string
  by: "assistant" | "owner" | string
  items: PlanChangeItem[]
  reason: string | null
  undoable: boolean
  undone: boolean
  kept: number[]
}

/** A plan, as its card shows it (7.6). */
export interface PlanView {
  id: number
  title: string
  goal: string | null
  state: PlanState
  stuck_reason: string | null
  steps: PlanStepView[]
  changes: PlanChangeView[]
  done: number
  total: number
  created_at: string
  started_at: string | null
  ended_at: string | null
}

export interface BotDeleteOptions {
  hand_over: boolean
  delete_workdir: boolean
}

/** One of the personal agent's files: a fixed one (`SOUL.md`, `AGENTS.md`,
 *  `USER.md`, and the memory index `MEMORY.md`), or an entry the index lists
 *  (`memory/<name>.md`: a fact, a reference or a lesson). */
export interface PersonalAgentFile {
  name: string
  content: string
  exists: boolean
  /** A process skill the owner turned off (7.8): kept, not loaded. */
  off?: boolean
}

export interface PersonalAgentDayStat {
  date: string
  owner_messages: number
  replies: number
  dispatches_task: number
  dispatches_chat: number
  dispatches_session: number
  dispatches_completed: number
  dispatches_failed: number
  agent_tokens: number
  dispatch_tokens: number
}

/** The work handed out on one agent. */
export interface PersonalAgentWorkStat {
  agent_type: AgentType
  /** The agent's name. */
  name: string
  dispatches: number
  completed: number
}

export interface PersonalAgentUsagePoint {
  at: string
  percent: number
  kind: "delivery" | "compaction_before" | "compaction_after" | "segment_start"
  segment_seq: number
}

export interface PersonalAgentStats {
  days: PersonalAgentDayStat[]
  agents: PersonalAgentWorkStat[]
  usage: PersonalAgentUsagePoint[]
  tokens_synced_at: string | null
}

/** Payload for `personal-agent://changed`. Timeline rows ride along whole,
 *  and so does the step the reply in flight is on. `bot_id` is the assistant
 *  it is about (0: the primary, before it is set up). */
export type PersonalAgentChange = { bot_id?: number } & (
  | { kind: "timeline"; rows: TimelineRow[] }
  | {
      kind: "reply"
      row_id: number
      current: ReplyStep | null
      /** Every text run so far, whole (not what changed). */
      texts: ReplyText[]
      ver: number
    }
  | { kind: "status" }
  | { kind: "agent" }
  | { kind: "dispatch"; id: number }
  | { kind: "item"; id: number }
  /** A routine changed, or one of its runs (6.9). */
  | { kind: "routine"; id: number }
  /** A check of a message of conversation `conversation_id` began or ended
   *  (10.3): its view marks the message. */
  | { kind: "check"; conversation_id: number }
)

/** Where a check of a message stands (10.3). */
export type MessageCheckState = "checking" | "done" | "failed"
/** What a check found the message to be. */
export type MessageCheckVerdict = "true" | "false" | "partly" | "unsure"

/** "Is this right?" (10.3): a check of a message of an ordinary
 *  conversation, as its page and the card show it. Mirrors
 *  `MessageCheckView` in models/personal_agent.rs. */
export interface MessageCheck {
  id: number
  bot_id: number
  conversation_id: number
  /** The message's fingerprint (`messageFingerprint`). */
  message_fp: string
  /** The sentence's, when one was checked; "" for the whole message. */
  quote_fp: string
  quote: string | null
  state: MessageCheckState
  verdict: MessageCheckVerdict | null
  evidence: string | null
  /** Why it is unsure for want of evidence, or why it did not finish. */
  note: string | null
  dispatch_id: number | null
  /** The checker's session, once it has one. */
  check_conversation_id: number | null
  notice_id: number | null
  /** Its card on the primary's timeline. */
  row_id: number | null
  created_at: string
  updated_at: string
}

export const PERSONAL_AGENT_CHANGED_EVENT = "personal-agent://changed"

// ─── Automations ───────────────────────────────────────────────────────────
// Mirrors src-tauri/src/models/automation.rs. Wire form is snake_case (serde
// default), matching AgentDelegationDefaults.

export type AutomationTriggerKind = "schedule" | "manual"
export type AutomationIsolation = "worktree_per_run" | "shared_in_root"
export type AutomationRunStatus =
  | "running"
  | "succeeded"
  | "failed"
  | "cancelled"
  | "skipped"

/** Display-only cache so the editor can render a value the live agent no longer
 *  offers (marked unavailable) instead of silently dropping it. */
export interface AutomationLabelSnapshot {
  agent_label?: string
  mode_label?: string
  config_labels?: Record<string, string>
  folder_label?: string
  branch_label?: string
}

/** What firing the automation does. Optional in stored configs — absent means
 *  the legacy `launch_session`. */
export type AutomationAction = "launch_session" | "enqueue_task"

/** The captured composer snapshot stored in `automation.config`. `mode_id` +
 *  `config_values` are exactly AgentDelegationDefaults; the model rides inside
 *  `config_values["model"]`, never as its own field. */
export interface AutomationConfig {
  action?: AutomationAction
  prompt_blocks: PromptInputBlock[]
  display_text: string
  mode_id?: string | null
  config_values: Record<string, string>
  label_snapshot?: AutomationLabelSnapshot | null
}

export interface Automation {
  id: number
  name: string
  enabled: boolean
  trigger_kind: AutomationTriggerKind
  cron: string | null
  timezone: string
  next_run_at: string | null
  agent_type: AgentType
  root_folder_id: number | null
  isolation: AutomationIsolation
  branch: string | null
  is_remote_branch: boolean
  // Serialized from an opaque JSON column; the backend falls back to `null`
  // when a stored blob fails to parse, so readers must guard against it.
  config: AutomationConfig | null
  last_run_at: string | null
  last_run_status: string | null
  last_run_conversation_id: number | null
  unseen_failures: number
  created_at: string
  updated_at: string
}

export interface AutomationRun {
  id: number
  automation_id: number
  status: AutomationRunStatus
  trigger: string
  scheduled_for: string | null
  started_at: string | null
  ended_at: string | null
  conversation_id: number | null
  worktree_folder_id: number | null
  stop_reason: string | null
  error: string | null
  summary: string | null
  created_at: string
}

/** Full create/update payload — the editor saves the whole automation wholesale. */
export interface AutomationDraft {
  name: string
  enabled: boolean
  trigger_kind: AutomationTriggerKind
  cron: string | null
  timezone: string
  agent_type: AgentType
  root_folder_id: number | null
  isolation: AutomationIsolation
  branch: string | null
  is_remote_branch: boolean
  config: AutomationConfig
}

// ─── Work tasks ────────────────────────────────────────────────────────────
// Mirrors src-tauri/src/models/work_task.rs. Wire form is snake_case like
// Automations. (Named WorkTask* because `Task` is taken by task-context.tsx.)

export type WorkTaskStatus =
  | "todo"
  | "queued"
  /** Out of the queue, setting up: worktree, init command, agent spawn. */
  | "preparing"
  | "running"
  | "awaiting_input"
  | "review"
  | "merging"
  | "done"
  | "failed"
  | "canceled"

/** The captured composer snapshot stored in `work_task.config`. Optional
 *  agent/mode/config fields are per-task overrides; empty = inherit the
 *  folder's task settings at launch. */
export interface WorkTaskConfig {
  prompt_blocks: PromptInputBlock[]
  display_text: string
  agent_type?: AgentType | null
  mode_id?: string | null
  config_values: Record<string, string>
  label_snapshot?: AutomationLabelSnapshot | null
  /** The branch this task is FOR: its worktree branches from that branch's tip
   *  and the merge lands back onto it. Absent/blank = the project folder's
   *  current branch when the task starts (and what every task created before
   *  the choice existed does). The branch actually used is recorded on
   *  `WorkTask.base_branch` once the worktree exists. */
  base_branch?: string | null
  /** The role assistant a personal-agent dispatch runs this task as (its name
   *  at dispatch). Display only. */
  executor_name?: string | null
  /** Server-owned: the selector tuple above is the task's own, fixed at
   *  creation or explicit edit, never re-resolved from the folder's task
   *  settings (codeg#1179). Absent on tasks from before; a client never sets
   *  it. */
  agent_config_frozen?: boolean
}

/** A bound task's conversation selection, as its next rerun runs it
 *  (`WorkTask.conversation_selection`). */
export interface WorkTaskConversationSelection {
  conversation_id: number
  folder_id: number
  agent_type: AgentType
  /** Config option values (model, effort, …) by option id. */
  config_values: Record<string, string>
  /** The conversation predates stored selections: these are what its next
   *  connect replays once and keeps. */
  legacy: boolean
  /** A legacy task whose agent was changed while bound: its next run starts a
   *  new conversation with the task's own tuple. */
  replaces_conversation: boolean
}

export interface WorkTask {
  id: number
  folder_id: number
  title: string
  // Serialized from an opaque JSON column; guard against a null parse fallback.
  config: WorkTaskConfig | null
  status: WorkTaskStatus
  /** agent_error | setup_error | verdict_blocked | interrupted */
  failure_reason: string | null
  last_error: string | null
  run_seq: number
  sort_order: number
  worktree_folder_id: number | null
  /** A worktree is recorded but unusable — its folder row was removed or its
   *  directory is gone from disk. Merge cannot run; review offers "complete"
   *  instead. Absent = false (stamped by the list/get commands). */
  worktree_missing?: boolean
  /** The agent that runs — or ran — this task, resolved by the list/get
   *  commands the way the engine resolves it at launch (the conversation that
   *  actually ran, else the task's override, else the folder's task settings,
   *  else the folder default). Absent/null = nothing configured anywhere. */
  agent_type?: AgentType | null
  conversation_id: number | null
  /** Live ACP connection of the current generation; stale after a settle —
   *  gate on status before attaching. */
  connection_id: string | null
  base_branch: string | null
  base_sha: string | null
  work_branch: string | null
  /** null = nothing pending; "failed" = worktree cleanup failed (retryable). */
  cleanup_state: string | null
  verdict: string | null
  result_summary: string | null
  files_changed: number | null
  additions: number | null
  deletions: number | null
  merge_commit: string | null
  /** How a done task ended: 'merged' | 'delivered_pr' |
   *  'accepted_without_merge'. Absent on live tasks and on rows finished
   *  before the column existed. */
  completion_kind?: string | null
  /** Acceptance red/green light of the current review, if a preflight
   *  command ran. */
  preflight: WorkTaskPreflight | null
  /** The merge this reviewed task is waiting to run — the user clicked merge
   *  while another task of the same project was landing. Absent/null = not
   *  queued; the rank comes from ordering the folder's queued tasks by
   *  `queued_at`. */
  merge_queued?: WorkTaskQueuedMerge | null
  archived_at: string | null
  /** Planned start of a to-do task (ISO); null = no plan. Consumed the moment
   *  the task is claimed, by the scheduler or by hand. */
  scheduled_at: string | null
  /** The user put this reviewed / failed task aside to handle later (ISO
   *  instant; "以后处理"): the board files it under Done and the attention badge
   *  stops counting it, while it stays as resumable as it was. Cleared by every
   *  way out of review / failed — a follow-up, retry, merge, completion or
   *  cancel. Absent/null = not put aside (read it through `isDeferred`). */
  deferred_at?: string | null
  /** Forge provenance ('forge_issue' | 'forge_pr'); absent = not forge-sourced. */
  source_kind?: string | null
  /** Canonical source key ({provider}:{host}:{owner_repo}:{kind}:{number}). */
  source_key?: string | null
  /** Source snapshot (url, title, numbers …); shape mirrors ForgeSourceMeta. */
  source_meta?: ForgeSourceMeta | null
  /** Where a task WITHOUT forge provenance delivered its work, and the pull
   *  request it opened there (mirrors Rust WorkTaskDelivery). Absent until such
   *  a task is first delivered, and always on a forge-sourced task — that
   *  one's pull request is `source_meta.result_pr`. */
  delivery?: WorkTaskDelivery | null
  /** The personal-agent dispatch that created this task, when one did. It
   *  lands as the board's settings say, like any other task. */
  personal_agent_dispatch_id?: number | null
  /** The reply drafted for each thread of a forge-sourced task, keyed by item
   *  number (JSON object keys are strings) — what the write-back posts once
   *  the task is accepted. Absent = no draft: the comment is then the outcome
   *  line alone. */
  writeback_drafts?: Record<string, string> | null
  /** The extension instance that created this task with `tasks/create`
   *  (`acme.jira`, `dev:acme.jira`). Absent = not an extension's task. Such a
   *  task never merges unattended; otherwise it is a plain local task. */
  ext_instance?: string | null
  /** What the creating extension said the task is about (`WEB-142 · Jira`).
   *  Display only (mirrors Rust WorkTaskExtSource). */
  ext_source?: WorkTaskExtSource | null
  /** Latest agent_progress milestone OF THIS GENERATION — present on live
   *  (preparing/running/awaiting/merging) rows only. Scoped by run_seq, so a
   *  merge in flight never narrates the work round it is landing. */
  latest_progress?: string | null
  /** This generation is parked on its pre-prompt context compaction: the agent
   *  is working, but on shrinking the session rather than on the task. The one
   *  thing that explains a card sitting in 准备中 / 合并中 for minutes. */
  compacting?: boolean
  /** This generation's turn has ended but the agent still has background work
   *  going (a background shell, a monitor, the turn Claude Code starts on its
   *  own to read their results, a delegation), so the engine holds the run
   *  open instead of settling it — settling would end that work (mirrors Rust
   *  WorkTaskBackgroundWait). Absent when not waiting. */
  background_wait?: WorkTaskBackgroundWait | null
  /** The bound conversation's own model / options — only on a single-task
   *  fetch (`workTaskGet`) from a server that knows them; absent otherwise. */
  conversation_selection?: WorkTaskConversationSelection | null
  created_at: string
  updated_at: string
  started_at: string | null
  settled_at: string | null
  finished_at: string | null
}

/** What an extension said a task it created is about: an item in another
 *  system, linking to it when `url` is given. Checked by the extension gateway
 *  (label ≤ 40 characters, key ≤ 80, an http(s) url ≤ 2 KB). Mirrors Rust
 *  `WorkTaskExtSource`. */
export interface WorkTaskExtSource {
  label: string
  key: string
  url?: string | null
}

/** What a run held open past its turn's end is waiting for. */
export interface WorkTaskBackgroundWait {
  /** When the turn ended and the wait began. */
  since: string
  /** The work still running then, one short description each (a snapshot). */
  tasks: string[]
}

/** Provenance snapshot of a forge-triggered task (mirrors Rust ForgeSourceMeta). */
export interface ForgeSourceMeta {
  provider: ForgeProviderId
  server_host: string
  api_base: string
  account_id: string
  owner_repo: string
  number: number
  /** Canonical html URL, server-derived. */
  url: string
  /** Issue/PR title at trigger time. */
  title: string
  /** PR-only fields (absent on issues; filled by trigger-time hydration in M8). */
  base_ref?: string | null
  head_ref?: string | null
  head_sha?: string | null
  head_repo?: string | null
  /** URL of the PR the latest delivery reached — on a `done` task the one it
   *  finished in, on a task still in review the one its next delivery pushes
   *  into. */
  result_pr?: string | null
  /** Number of `result_pr`, recorded with it (absent on older rows). */
  result_pr_number?: number | null
  /** PR head the task's last push-back went onto (where the PR ended below
   *  the task's own work); absent until a push-back. */
  pushed_onto?: string | null
  /** The trigger dialog's write-back answer, frozen at trigger time. Absent on
   *  rows minted before the choice lived here — those stay silent. */
  writeback?: boolean | null
  /** Every issue of a task made from several related issues, lead first (the
   *  lead is also `number` / `url` / `title`). Absent on a one-item task. */
  items?: ForgeSourceItem[]
  /** Which of `items` the task's pull request closes — chosen at its first
   *  delivery and fixed from then on. Absent until then, and always on a
   *  one-item task. */
  pr_closes?: number[] | null
}

/** One issue of a task made from several related issues. */
export interface ForgeSourceItem {
  number: number
  url: string
  title: string
}

/** Where a task without forge provenance delivered its work: the repository
 *  and account its first delivery resolved from the project's `origin`
 *  (pinned from then on), and the pull request it reached there. Mirrors Rust
 *  `forge::WorkTaskDelivery`. */
export interface WorkTaskDelivery {
  provider: ForgeProviderId
  server_host: string
  account_id: string
  owner_repo: string
  pr_url: string
  pr_number: number
}

export type ForgeTab = "issues" | "prs"

/** Normalized across both forges. `merged` only reaches a pull request row —
 *  GitHub reports merged ones as plain `closed`, so the backend derives it. */
export type ForgeItemState = "open" | "closed" | "merged"

/** How the workbench list is ordered (mirrors Rust ForgeSort). Four NAMED
 *  orders rather than a field/direction pair: the two forges spell their sort
 *  fields differently and accept different sets, so this is the intersection. */
export type ForgeSort =
  | "newest"
  | "oldest"
  | "recently_updated"
  | "least_recently_updated"

/** One label as the forge paints it (mirrors Rust ForgeLabel). */
export interface ForgeLabel {
  name: string
  /** `#rrggbb`, normalized from GitHub's bare digits and GitLab's hashed ones —
   *  or null when the forge sent something that is not hex (GitLab accepts CSS
   *  colour names on write). Null draws the neutral chip. */
  color: string | null
}

/** The repository's label vocabulary (mirrors Rust ForgeLabelList). */
export interface ForgeLabelList {
  labels: ForgeLabel[]
  /** The repository has more labels than one page holds — said out loud so a
   *  filter list that stops at 100 does not read as complete. */
  truncated: boolean
}

/** One row of the forge workbench list (mirrors Rust ForgeIssueRow). */
export interface ForgeIssueRow {
  number: number
  title: string
  /** Capped body from the list payload — the trigger snapshot's source. */
  body: string | null
  state: string
  /** Draft / work-in-progress pull request. Always false for issues. */
  draft: boolean
  labels: ForgeLabel[]
  author: string | null
  /** The author's picture, `http(s)` only — under the same rule (and from the
   *  same sanitizer) as `ForgeComment.author_avatar`. Rides along with the list
   *  row on both forges, so the panel's author avatar costs no request. */
  author_avatar: string | null
  updated_at: string | null
  html_url: string
  is_pr: boolean
  /** Human comments (GitHub `comments` / GitLab `user_notes_count`) — system
   *  timeline events are excluded by both, which is what makes it mean
   *  "there is a discussion here". */
  comments: number
}

/** One page of the workbench list (mirrors Rust ForgeIssueList). */
export interface ForgeIssueList {
  rows: ForgeIssueRow[]
  /** 1-based page actually served (already clamped by the backend). */
  page: number
  per_page: number
  /** Matching items, or null when the forge declines to count — GitLab omits
   *  its totals past 10k rows, and its locally-filtered closed-MR query would
   *  report a count that includes rows the user cannot see. Null means the UI
   *  must fall back to previous/next instead of page numbers. */
  total_count: number | null
  /** How many of those matches the forge will actually PAGE through, when that
   *  is fewer than `total_count`. GitHub Search serves only the first 1000
   *  results and answers 422 past them, so page NUMBERS come from this and the
   *  "N results" summary from `total_count`. Null means every match is
   *  reachable (always so on GitLab). */
  reachable_count: number | null
  has_next: boolean
  /** GitHub search timed out; this page is partial. */
  incomplete: boolean
}

/** Who a write against a folder goes out as (mirrors Rust ForgeIdentity).
 *
 *  Resolved by the backend from the origin remote's host and an optional
 *  pinned account — the panel has no way to work it out, and the default
 *  account would be the wrong answer on any folder that is not on it.
 *  Deliberately carries no token: it is derived from the value that holds one. */
export interface ForgeIdentity {
  username: string
  /** `http(s)` only, like every other avatar the panel renders. */
  avatar_url: string | null
}

/** One human comment on a work item (mirrors Rust ForgeComment).
 *
 *  "Human" is the selection rule the backend applies: GitHub's review comments
 *  live on another endpoint and GitLab's system events ("changed the
 *  milestone") are filtered out, so this thread is exactly the set
 *  `ForgeIssueRow.comments` counts. */
export interface ForgeComment {
  /** The forge's own id, stringified — a React key and the de-duplication
   *  handle across pages, never a number to do arithmetic with. */
  id: string
  author: string | null
  /** `http(s)` only; null when the forge sent nothing usable. */
  author_avatar: string | null
  body: string
  created_at: string | null
  /** Present only when the comment was EDITED — both forges stamp an
   *  `updated_at` on creation, and the backend drops the ones that merely
   *  repeat `created_at`. */
  updated_at: string | null
  html_url: string | null
}

/** One page of an item's discussion (mirrors Rust ForgeCommentList). No total:
 *  neither forge counts this collection cheaply, and the count the panel shows
 *  is `ForgeIssueRow.comments`, which the list already paid for. */
export interface ForgeCommentList {
  comments: ForgeComment[]
  page: number
  per_page: number
  /** Whether the FORGE has another page. Not "the page came back full": GitLab
   *  drops system notes after paginating, so a page can hold no comments at
   *  all and still have a discussion behind it. */
  has_next: boolean
}

/** What the panel's state button does to an item (mirrors Rust
 *  ForgeStateAction). Two VERBS rather than a target state — that is what
 *  GitLab's API takes and what a button means. Merging is deliberately absent:
 *  it is a different operation with its own preconditions, not a state. It has
 *  its own door — see `ForgeMergeMethod`. */
export type ForgeStateAction = "close" | "reopen"

/** How a change is joined to its base branch (mirrors Rust ForgeMergeMethod).
 *
 *  One vocabulary, two very different offers behind it. GitHub takes the method
 *  per merge and lets a repository forbid any of the three. GitLab takes no
 *  method at all — the PROJECT picks between a merge commit, a rebase-merge and
 *  a fast-forward — and the only thing a caller chooses is whether to squash,
 *  so `rebase` never reaches it. Which is why the menu is built from
 *  `ForgeMergeOptions` rather than from this union. */
export type ForgeMergeMethod = "merge" | "squash" | "rebase"

/** What `merge` actually DOES to the history (mirrors Rust
 *  ForgeMergeStrategy).
 *
 *  The method and the result are the same question on GitHub — `merge` writes a
 *  merge commit, full stop. On GitLab they are not: the project's own setting
 *  picks between a merge commit, a rebase-then-merge and a fast-forward, and
 *  the API offers no override. This is what stops the menu promising a merge
 *  commit to a fast-forward-only project. */
export type ForgeMergeStrategy =
  | "merge_commit"
  | "rebase_merge"
  | "fast_forward"

/** The merge methods one repository permits (mirrors Rust ForgeMergeOptions).
 *
 *  Asked for separately from `ForgeChangeDetail` and only when the panel is
 *  about to draw the button: it is a REPOSITORY fact, and folding it into the
 *  detail would spend a request on every change opened merely to read it. */
export interface ForgeMergeOptions {
  /** In the order to offer them. EMPTY means the forge would not say — a token
   *  that reads the change but not the repository's settings gets this — and
   *  the panel then offers `merge` alone rather than entries that can only
   *  fail. */
  methods: ForgeMergeMethod[]
  /** Which one starts selected. Always a member of `methods` when that is
   *  non-empty. */
  default_method: ForgeMergeMethod
  /** What `merge` will do here — see `ForgeMergeStrategy`. */
  merge_strategy: ForgeMergeStrategy
}

/** How a check ended up, in ONE vocabulary (mirrors Rust ForgeCheckState).
 *
 *  GitHub crosses `status` with `conclusion` and keeps a second legacy
 *  commit-status vocabulary; GitLab has its own eleven job statuses. All three
 *  are folded by the backend, so this switches on five values instead of
 *  eighteen. `neutral` is deliberately not `success`: a skipped required check
 *  is not a pass. */
export type ForgeCheckState =
  | "queued"
  | "running"
  | "success"
  | "failure"
  | "neutral"

/** One CI check on a change's head commit (mirrors Rust ForgeCheck). */
export interface ForgeCheck {
  id: string
  name: string
  state: ForgeCheckState
  /** One-line detail — GitHub's status description, GitLab's stage. */
  summary: string | null
  /** `http(s)` only; null when the forge sent nothing usable. */
  url: string | null
  /** A failure here does not block the change (GitLab's `allow_failure`;
   *  always false on GitHub, which has no per-check equivalent). */
  allow_failure: boolean
}

/** A change's checks, and how much of the answer arrived (mirrors Rust
 *  ForgeCheckList).
 *
 *  `available: false` is NOT "no checks ran" — it means the forge would not
 *  say (a token without `checks:read`, CI disabled). An empty list under
 *  `available: true` means nothing is configured. Collapsing the two prints
 *  "no checks" over a repository whose pipeline is red.
 *
 *  `partial` is the same distinction one level down: GitHub keeps its checks
 *  in TWO collections behind TWO fine-grained permissions, so a token granted
 *  only one of them gets a 403 from one endpoint and an empty list from the
 *  other. That half answer must not be drawn as a complete one. */
export interface ForgeCheckList {
  checks: ForgeCheck[]
  available: boolean
  /** Some checks could not be read; this list may be missing entries. Always
   *  false when `available` is false — there is no partial answer to qualify. */
  partial: boolean
}

/** What a proposed change is, beyond what its list row says (mirrors Rust
 *  ForgeChangeDetail).
 *
 *  Every counter is nullable because the two forges answer different halves:
 *  GitHub's pull object carries additions/deletions/changed_files/commits,
 *  GitLab's merge request carries none of them. A zero would claim the change
 *  touches nothing, so absent stays absent. */
export interface ForgeChangeDetail {
  number: number
  /** Where it would land. */
  base_ref: string
  /** What would land. */
  head_ref: string
  /** `owner/repo` of the head, present ONLY when it is a fork. */
  head_repo: string | null
  head_sha: string | null
  draft: boolean
  state: string
  /** Tri-state on BOTH forges: null is "the server has not worked it out yet"
   *  (GitHub computes it asynchronously, GitLab says `unchecked`), which is a
   *  different answer from false. */
  mergeable: boolean | null
  /** The forge's own word for the situation, for a tooltip — the two
   *  vocabularies do not line up and a translation would read as a diagnosis. */
  merge_state: string | null
  additions: number | null
  deletions: number | null
  changed_files: number | null
  commits: number | null
  checks: ForgeCheckList
  /** Workflow runs held for a maintainer's approval (GitHub fork changes
   *  only). Null when there is nothing to say — not GitHub, not a fork, or
   *  Actions not readable. Held runs have produced NO check yet, which is why
   *  this sits beside `checks` rather than in it. */
  workflow_approval: ForgeWorkflowApproval | null
}

/** A workflow run held for approval (mirrors Rust ForgePendingRun). */
export interface ForgePendingRun {
  id: string
  name: string
  url: string | null
}

/** Runs a change waits on a maintainer for (mirrors Rust
 *  ForgeWorkflowApproval). */
export interface ForgeWorkflowApproval {
  runs: ForgePendingRun[]
  /** The search was cut short; there may be held runs not listed here. */
  incomplete: boolean
  /** The runs cannot be tied to this change alone (another open change from
   *  the same fork branch) — approve on the forge, not here. */
  ambiguous: boolean
  /** Whether the account can push (what approving needs); null = unknown. */
  can_approve: boolean | null
}

/** What an approval did (mirrors Rust ForgeApproveResult). */
export interface ForgeApproveResult {
  approved: number
  failed: { name: string; message: string }[]
  incomplete: boolean
}

/** A whole change's CI as one word (mirrors Rust ForgeCheckVerdict). */
export type ForgeCheckVerdict = "failure" | "running" | "success" | "neutral"

/** Mirrors Rust ForgeCheckCounts. */
export interface ForgeCheckCounts {
  passing: number
  failing: number
  pending: number
  neutral: number
  total: number
}

/** One list row's CI (mirrors Rust ForgeCheckSummary). */
export interface ForgeCheckSummary {
  number: number
  /** null = the forge says this change has no checks. */
  verdict: ForgeCheckVerdict | null
  /** null where the forge gives a verdict without a breakdown. */
  counts: ForgeCheckCounts | null
  /** Workflow runs held for approval (GitHub only; 0 elsewhere). */
  awaiting_approval: number
}

/** One page's CI summaries. A change missing from `items` is UNKNOWN — not
 *  the same as `verdict: null` — and both draw nothing. */
export interface ForgeCheckSummaryList {
  available: boolean
  items: ForgeCheckSummary[]
}

/** How a file was touched (mirrors Rust ForgeFileStatus). */
export type ForgeFileStatus = "added" | "removed" | "modified" | "renamed"

/** One file a change touches (mirrors Rust ForgeChangedFile). */
export interface ForgeChangedFile {
  /** Path AFTER the change (the old one for a deletion). */
  path: string
  /** Where a rename came from; null otherwise. */
  previous_path: string | null
  status: ForgeFileStatus
  /** Null when the forge does not count — a binary file has no line counts on
   *  either forge. */
  additions: number | null
  deletions: number | null
  binary: boolean
  /** The file's own unified diff, as the forge shipped it with the page — it
   *  costs no extra request, the backend simply stopped discarding it.
   *
   *  Null means there is nothing to open onto, for either of two reasons: the
   *  content is binary, or the forge WITHHELD the diff (GitHub omits it past
   *  its own size limit while still reporting the line counts). Neither is an
   *  empty diff, which is why the row offers no reveal rather than a reveal
   *  onto nothing. */
  patch: string | null
}

/** One page of a change's file list (mirrors Rust ForgeChangedFileList). */
export interface ForgeChangedFileList {
  files: ForgeChangedFile[]
  page: number
  per_page: number
  /** From the forge's own pagination signal, never from the row count. */
  has_next: boolean
}

/** Cached image resource; account credentials and bytes stay off JSON/IPC. */
export interface ForgeImage {
  mime_type: string
  url: string
}

/** A folder's `origin` remote parsed into forge coordinates. */
export interface ForgeRemote {
  server_host: string
  owner_repo: string
  remote_url: string
  /** The instance's web root — scheme, host, port and mount path — as the
   *  account the backend reads this host with spells it (`https://{host}`
   *  when there is none). What an SSH remote's repository link is built on.
   *  Absent from a server that predates the field — a remote codeg-server can
   *  be older than the app connected to it. */
  web_origin?: string
  /** Which forge this host is — decided by the backend from the configured
   *  accounts and the hostname, never chosen here. */
  provider: ForgeProviderId
  /** Whether `provider` is KNOWN rather than assumed — an account configured
   *  for the host, or a hostname naming one of the supported forges. `false` is
   *  a remote that parsed perfectly well but lives somewhere codeg cannot read
   *  (Bitbucket, Gitee): the panel names the forges it does support rather than
   *  spending a call that fails as a raw API error. */
  supported: boolean
}

/** Latest task (any state) for a source key — the row chip's data. */
export interface ForgeTaskLink {
  source_key: string
  task_id: number
  status: WorkTaskStatus
  /** The task was put aside to handle later (see `WorkTask.deferred_at`) —
   *  the chip names that instead of its review / failure. Absent = false. */
  deferred?: boolean
  verdict: string | null
  updated_at: string
  /** The numbers of every item the task handles, lead first — more than one
   *  for a task made from several related issues. Absent on older servers. */
  items?: number[]
}

/** How the trigger dialog asks the work item to be handled. A template NAME
 *  the server resolves into its own instruction text — prompt text never
 *  crosses the wire. `fix`/`plan_first` are issue scenarios,
 *  `review_fix`/`review_only` are PR/MR scenarios.
 *
 *  Both issue templates confirm the reported problem is real before acting on
 *  it, which is why there is no "investigate only" entry: the server refuses
 *  that retired name rather than mapping it onto one of these. */
export type ForgeScenarioId =
  | "fix"
  | "plan_first"
  | "review_fix"
  | "review_only"

/** Trigger payload (client supplies coordinates + display snapshot only —
 *  the server derives everything trusted). */
export interface ForgeTaskDraftInput {
  folder_id: number
  source: {
    kind: "issue" | "pr"
    provider: ForgeProviderId
    server_host: string
    account_id?: string | null
    owner_repo: string
    number: number
  }
  snapshot: {
    title: string
    body?: string | null
    labels?: string[]
    author?: string | null
  }
  /** Absent/null = the kind's default (`fix` for issues, `review_fix` for
   *  proposed changes). */
  scenario?: ForgeScenarioId | null
  instruction?: string | null
  /** Comment the outcome back on this item once the task finishes — the
   *  trigger dialog's own box, recorded on the task and frozen at trigger
   *  time. Always sent explicitly by the dialog; ABSENT is read server-side as
   *  "silent", not as the dialog's default, because a request without it came
   *  from a client that never showed the question. */
  writeback?: boolean | null
  agent_type?: string | null
  force?: boolean
}

/** One scope's repository-panel preferences — mirrors
 *  `forge::settings::ForgePanelSettings`.
 *
 *  What lives here is the dimension this page adds on top of a folder's
 *  task-settings stage prompts: how you like an ISSUE handled, and what you
 *  always want said for a review as opposed to a fix. */
export interface ForgePanelSettings {
  /** Scenario the trigger dialog preselects for an issue; null = the built-in
   *  default. Consumed by the DIALOG — the request it then sends always names
   *  a scenario outright. */
  default_issue_scenario?: ForgeScenarioId | null
  /** Same, for a pull/merge request. */
  default_pr_scenario?: ForgeScenarioId | null
  /** What the trigger dialog's write-back switch starts as. Only the starting
   *  position: the switch is on screen every time, and what it says when the
   *  user presses Create is what the task records. */
  writeback_default: boolean
  /** End every comment codeg posts with the "🤖 Generated with Codeg" line.
   *  Optional here because a blob from a build that predates it has none,
   *  which the backend reads as on — the default. */
  comment_footer?: boolean
  /** Standing instructions appended after a scenario's built-in wording,
   *  keyed by scenario id plus the reserved `all` (every scenario). */
  scenario_prompts: Record<string, string>
  /** Auto-processing for this scope. Always sent by the backend; optional here
   *  because a blob from a build that predates it has none, which reads as
   *  auto-processing off. */
  auto?: ForgeAutoSettings
}

/** Auto-processing of one scope — mirrors `forge::settings::ForgeAutoSettings`.
 *
 *  Matching OPEN items become tasks, each at most once, picked up by a
 *  schedule, a webhook, or both. Rule patterns are case-insensitive and `*`
 *  matches any run of characters (`area/*`, `*[bot]`); exclusions always win
 *  over inclusions. */
export interface ForgeAutoSettings {
  /** Scan the repository on a timer. */
  schedule: boolean
  /** Minutes between scheduled scans (1–1440; clamped server-side). */
  interval_minutes: number
  /** Scan as soon as the forge delivers a webhook for the repository. */
  webhook: boolean
  /** What the forge signs deliveries with. Generated on save when the webhook
   *  is on and none is set; kept when it is switched off. */
  webhook_secret: string | null
  issues: boolean
  pull_requests: boolean
  /** Scenario an automatic issue task runs; null = the kind's default. */
  issue_scenario: string | null
  pr_scenario: string | null
  include_labels: string[]
  exclude_labels: string[]
  include_authors: string[]
  exclude_authors: string[]
  skip_drafts: boolean
  /** Queue the task as soon as it exists (subject to the folder's concurrency
   *  limit) instead of leaving it in To-do. */
  auto_start: boolean
  /** Comment the outcome back on the item when the task finishes. */
  writeback: boolean
  /** Also pick up items already open, untouched, before switch-on. */
  include_existing: boolean
  /** When auto-processing was switched on (ISO). SERVER-STAMPED — a value
   *  sent from here is ignored. */
  enabled_at: string | null
}

/** What set an auto-processing scan off. */
export type ForgeAutoTrigger = "schedule" | "webhook" | "manual"

/** Why a listed item was passed over — the first rule that ruled it out. */
export type ForgeAutoSkip =
  | "kind"
  | "not_open"
  | "draft"
  | "excluded_label"
  | "excluded_author"
  | "missing_label"
  | "author_not_included"

/** One scan's report — mirrors `forge::auto::ScanReport`. */
export interface ForgeAutoScanReport {
  trigger: ForgeAutoTrigger
  started_at: string
  finished_at: string
  /** Why the scan stopped before it could look at anything. */
  error: string | null
  /** The window's start; null = every open item. */
  since: string | null
  examined: number
  matched: number
  already_handled: number
  created: {
    number: number
    is_pr: boolean
    title: string
    task_id: number
    started: boolean
    start_error: string | null
  }[]
  failed: { number: number; is_pr: boolean; error: string }[]
  skipped: Partial<Record<ForgeAutoSkip, number>>
  /** The listing hit its page bound; the next scan re-reads the same window. */
  truncated: boolean
}

/** Where auto-processing stands for one folder — mirrors
 *  `forge::auto::ForgeAutoStatus`. In-memory on the backend: a restart starts
 *  the record afresh. */
export interface ForgeAutoStatus {
  /** False in a codeg that does not run auto-processing (another process
   *  holds the task engine for this data directory). */
  available: boolean
  scanning: boolean
  last_scan: ForgeAutoScanReport | null
  next_scan_at: string | null
  last_delivery_at: string | null
}

/** Every scope of the panel's preferences — mirrors
 *  `forge::settings::ForgeSettingsStore`.
 *
 *  Scoped the same way task settings are: a global row plus optional per-folder
 *  overrides, and an override wins WHOLESALE rather than merging field by
 *  field. Sent as one value because the settings dialog shows one folder while
 *  saying whether that folder is following the global row, which takes both. */
export interface ForgeSettingsStore {
  global: ForgePanelSettings
  /** Keyed by folder id (JSON has no integer keys, so they arrive as strings).
   *  A folder with no entry follows `global` — absence IS the answer, so there
   *  is no separate "follows global" flag to keep in sync. */
  folders: Record<string, ForgePanelSettings>
}

/** Reserved `scenario_prompts` key applied to every scenario. */
export const FORGE_SCENARIO_PROMPT_ALL = "all"

/** Discriminated trigger outcome — duplicate/mismatch are answers, not errors. */
export type ForgeCreateResult =
  | { outcome: "created"; task: WorkTask }
  | { outcome: "duplicate"; existing: WorkTask }
  | { outcome: "folder_mismatch"; folder_remote: ForgeRemote | null }

/** Several related issues handled as ONE task (one agent, one worktree, one
 *  pull request) — coordinates and display snapshots only, like
 *  `ForgeTaskDraftInput`. */
export interface ForgeIssuesTaskDraftInput {
  folder_id: number
  source: {
    provider: ForgeProviderId
    server_host: string
    account_id?: string | null
    owner_repo: string
  }
  /** At least two distinct issues. */
  items: {
    number: number
    snapshot: ForgeTaskDraftInput["snapshot"]
  }[]
  /** `fix` or `plan_first`; absent = `fix`. */
  scenario?: ForgeScenarioId | null
  instruction?: string | null
  /** One answer for every issue — each gets its own comment, or none does. */
  writeback?: boolean | null
  agent_type?: string | null
  force?: boolean
}

/** One issue a live task already handles, and that task. */
export interface ForgeCreateConflict {
  number: number
  existing: WorkTask
}

/** `ForgeCreateResult` for several issues: a dedup hit names every issue a
 *  live task already handles. */
export type ForgeIssuesCreateResult =
  | { outcome: "created"; task: WorkTask }
  | { outcome: "duplicate"; conflicts: ForgeCreateConflict[] }
  | { outcome: "folder_mismatch"; folder_remote: ForgeRemote | null }

/** A merge parked on a reviewed task while its project lands another one. */
export interface WorkTaskQueuedMerge {
  /** The commit message the user typed; null = the agent writes it. */
  message: string | null
  delete_worktree: boolean
  /** Extra directions for the merge agent, kept so a merge that waited its turn
   *  lands under what the user asked for when they queued it. */
  instructions?: string | null
  /** Place in line (ISO instant) — the order the engine's pump dispatches in. */
  queued_at: string
}

/** Result of the folder's preflight command for one review generation. */
export interface WorkTaskPreflight {
  status: "running" | "passed" | "failed"
  /** Display name of the folder command that ran. */
  command: string
  exit_code?: number | null
  /** Trailing combined output — present when the light is red. */
  output_tail?: string | null
  /** Which run of the command wrote this light (engine bookkeeping). */
  run_id?: string | null
}

/** How guidance sent to a running task went out (`workTaskGuide`) — at once
 *  either way: `steered` — into the agent's current turn; `new_turn` — as a
 *  new turn on the session, the running one stopped for it. */
export type WorkTaskGuideDelivery = "steered" | "new_turn"

/** One append-only timeline entry ("how the task advanced"). */
export interface WorkTaskEvent {
  id: number
  task_id: number
  kind: string
  actor: string
  payload: Record<string, unknown> | null
  created_at: string
}

export interface WorkTaskDraft {
  folder_id: number
  title: string
  config: WorkTaskConfig
}

/** A saved task blueprint (global; the folder is picked at creation time).
 *  Saving under an existing name replaces that template. */
export interface WorkTaskTemplate {
  id: number
  name: string
  title: string
  // Serialized from an opaque JSON column; guard against a null parse fallback.
  config: WorkTaskConfig | null
  created_at: string
  updated_at: string
}

/** Per-folder task defaults (work_task_settings.config). */
export interface WorkTaskFolderSettings {
  default_agent_type?: AgentType | null
  mode_id?: string | null
  config_values: Record<string, string>
  label_snapshot?: AutomationLabelSnapshot | null
  auto_process: boolean
  /** 0 = unlimited. */
  max_concurrent: number
  merge_strategy: "squash" | "merge"
  /** Land reviewed tasks automatically: when a task settles into review and is
   *  actually mergeable, the engine dispatches the same merge the button would
   *  (agent-written commit message, worktree per `delete_worktree_default`). */
  auto_merge: boolean
  delete_worktree_default: boolean
  /** Directory new task worktrees are created IN — each task still gets its
   *  own `<repo>-task-<id>` directory under it. Null/blank keeps them next to
   *  the project folder; `~` expands and a relative path resolves against the
   *  project folder. */
  worktree_root?: string | null
  /** folder_command id run in the worktree when a task settles into review
   *  (the acceptance red/green light); null = no preflight. */
  preflight_command_id?: number | null
  /** Free-form preflight shell line; wins over `preflight_command_id`. */
  preflight_command?: string | null
  /** Shell line run inside a freshly created worktree before the agent
   *  starts (deps install, env seeding). */
  init_command?: string | null
  /** Context-window occupancy (percent) at or above which a round that RESUMES
   *  the task's session compacts first: the engine sends `compact_command`,
   *  waits for that turn to land, and only then sends the round's own message.
   *  0 = off. A fresh session is never compacted — it starts empty. */
  auto_compact_percent: number
  /** The command sent to compact, verbatim (e.g. `/compact`). Null/blank
   *  resolves per agent: what the live session advertises, else a built-in
   *  default for the agents codeg knows first-hand. */
  compact_command?: string | null
  /** Extra instructions appended after the built-in prompt of a launch stage.
   *  Keys are the engine's stage ids (`work` | `retry` | `return` | `merge`)
   *  plus the reserved `all`, which applies to every stage. */
  stage_prompts?: Record<string, string> | null
}

/** Changed file of a task worktree vs its recorded base. */
export interface WorkTaskChangedFile {
  file: string
  additions: number
  deletions: number
}

/** A file a task worktree holds uncommitted — what a delivery commits first
 *  when the user agrees to. `status`: `A` added or untracked, `M` modified,
 *  `D` deleted, `R` renamed or copied. */
export interface WorkTaskUncommittedFile {
  file: string
  status: "A" | "M" | "D" | "R"
}

// --- Token usage dashboard (mirror of src-tauri/src/models/token_usage.rs) ---

export type TokenUsageBucket = "hour" | "day" | "week" | "month"

export interface TokenUsageFilter {
  /** Inclusive lower bound, ISO-8601. Omit for "since the first recorded turn". */
  start?: string | null
  /** Exclusive upper bound, ISO-8601. Omit for "up to now". */
  end?: string | null
  /** Selected folders; each is expanded server-side to its worktree children. */
  folderIds?: number[] | null
  /** `conversation.agent_type` wire names. */
  agentTypes?: string[] | null
  models?: string[] | null
  bucket: TokenUsageBucket
  /** `-new Date().getTimezoneOffset()` — all buckets are local-time buckets. */
  tzOffsetMinutes: number
  /** Also compute the equally-long window before `start`, for delta chips. */
  comparePrevious?: boolean
}

export interface TokenUsageTotals {
  input_tokens: number
  output_tokens: number
  cache_creation_tokens: number
  cache_read_tokens: number
  total_tokens: number
  turn_count: number
  conversation_count: number
  /** Summed generation time of the counted turns, not time spent in the app. */
  duration_ms: number
  active_days: number
}

export interface TokenUsagePoint {
  /** `YYYY-MM-DD` (day/week) or `YYYY-MM` (month), in the viewer's local time. */
  bucket_key: string
  start: string
  end: string
  input_tokens: number
  output_tokens: number
  cache_creation_tokens: number
  cache_read_tokens: number
  total_tokens: number
  turn_count: number
  conversation_count: number
}

export interface TokenUsageBreakdownItem {
  /** Folder id as a string, agent wire name, or model name. */
  key: string
  label: string
  input_tokens: number
  output_tokens: number
  cache_creation_tokens: number
  cache_read_tokens: number
  total_tokens: number
  turn_count: number
  conversation_count: number
}

export interface TokenUsageHeatCell {
  /** 0 = Monday … 6 = Sunday, local time. */
  weekday: number
  /** 0–23, local time. */
  hour: number
  total_tokens: number
  turn_count: number
}

export interface TokenUsageConversationItem {
  conversation_id: number
  title: string | null
  agent_type: string
  folder_label: string | null
  total_tokens: number
  turn_count: number
  last_activity_at: string
}

export interface TokenUsageStreak {
  longest_days: number
  current_days: number
  current_ends_on: string | null
}

export interface TokenUsageReport {
  range_start: string | null
  range_end: string | null
  bucket: TokenUsageBucket
  totals: TokenUsageTotals
  previous_totals: TokenUsageTotals | null
  series: TokenUsagePoint[]
  by_folder: TokenUsageBreakdownItem[]
  by_agent: TokenUsageBreakdownItem[]
  by_model: TokenUsageBreakdownItem[]
  heatmap: TokenUsageHeatCell[]
  top_conversations: TokenUsageConversationItem[]
  streak: TokenUsageStreak
  first_activity_at: string | null
  last_activity_at: string | null
  /** The scan hit its row cap — the numbers cover only the most recent slice. */
  truncated: boolean
}

export interface TokenUsageFolderFacet {
  folder_id: number
  /** Compact display name: the alias when set, else the folder name. The filter
   *  list renders `alias [ name ]` from `name` + `alias` instead. */
  label: string
  /** The folder's real (on-disk) directory name, alias or not. */
  name: string
  /** User-set display alias, or null when unset. */
  alias: string | null
  path: string
  parent_id: number | null
}

export interface TokenUsageFacets {
  folders: TokenUsageFolderFacet[]
  agents: string[]
  models: string[]
  data_start: string | null
  data_end: string | null
}

// ─── Usage limits (src-tauri/crates/codeg-acp/src/usage_limits/model.rs) ───

export type UsageSource =
  | "claude"
  | "codex"
  | "antigravity"
  | "deep_seek"
  | "zhipu"
  | "mini_max"
  | "open_router"
  | "kimi"
  | "grok"
  | "cursor"
  | "gemini"
  | "opencode"
  | "pi"
  /** An extension's usage source; `UsageReport.extension` says which. */
  | "extension"

export type UsageWindowKind = "session" | "weekly" | "monthly" | "other"

export interface UsageWindow {
  /** `five_hour` / `weekly` / `weekly_model:{name}` / `weekly_surface:{name}`
   *  / `monthly` / `monthly_spend` / vendor-specific. */
  id: string
  kind: UsageWindowKind
  /** English fallback; the page translates by `id` / `kind`. */
  label: string
  /** Model, group or surface the window is about, shown as is. */
  scope_label: string | null
  /** 0–100. */
  used_percent: number
  resets_at: string | null
  duration_mins: number | null
  /** Non-empty when only these models draw on the window. */
  model_scope: string[]
}

export type BalanceUnit =
  | { kind: "currency"; code: string }
  | { kind: "credits" }

export interface UsageBalance {
  id: string
  label: string
  unit: BalanceUnit
  used: number | null
  remaining: number | null
  limit: number | null
  topped_up: number | null
  granted: number | null
}

export interface UsageFigures {
  windows: UsageWindow[]
  balances: UsageBalance[]
  reset_credits: number | null
}

export type UsageProblem =
  | { kind: "not_signed_in" }
  | { kind: "expired"; expires_at: string | null; refreshed_by: AgentType }
  | { kind: "rejected"; status: number }
  | { kind: "rate_limited"; until: string }
  | { kind: "no_subscription"; message: string | null }
  | { kind: "outdated"; min_version: string }
  | { kind: "failed"; message: string }

export type UsageState =
  | ({ kind: "available" } & UsageFigures)
  | { kind: "unavailable"; problem: UsageProblem; last: UsageFigures | null }
  | { kind: "not_fetched" }

export interface UsageReport {
  id: string
  source: UsageSource
  provider_name: string | null
  account_label: string | null
  plan_label: string | null
  agents: AgentType[]
  state: UsageState
  checked_at: string | null
  succeeded_at: string | null
  /** Last figures a running session reported on its own. */
  live_at: string | null
  refresh: "auto" | "manual"
  retry_at: string | null
  /** The minimum interval after the last read: a refresh pressed before this
   *  does nothing. */
  next_read_at: string | null
  fetching: boolean
  /** The latest times a session of this account was turned away by a
   *  limit: the window each hit and when it resets. Newest last. */
  rejections: {
    /** The conversation whose turn was turned away. */
    conversation_id: number | null
    window_id: string
    resets_at: string | null
    at: string
  }[]
  /** The extension and the source an extension's report comes from;
   *  absent for every built-in report. */
  extension?: UsageReportExtension | null
}

/** Which extension's which `usageSources` entry a report comes from. */
export interface UsageReportExtension {
  /** The extension instance (`acme.usage`, `dev:acme.usage`). */
  instance: string
  /** The source's id in the manifest. */
  source: string
}

export type UsageNotApplicable =
  | { kind: "api_key"; var: string }
  | { kind: "provider_without_balance"; provider_name: string }
  | { kind: "provider_without_key"; provider_name: string }
  | { kind: "provider_endpoint_refused"; provider_name: string }
  | { kind: "no_source" }
  | { kind: "unknown_auth" }
  | { kind: "custom_home"; var: string }

export type AgentUsageStatus =
  | { kind: "report"; report_id: string }
  | { kind: "not_applicable"; reason: UsageNotApplicable }
  | { kind: "off" }

export interface AgentUsageRow {
  agent_type: AgentType
  status: AgentUsageStatus
}

export interface UsageLimitsSettings {
  enabled: boolean
  interval_mins: number
  disabled_agents: AgentType[]
  /** The tightest windows in the status bar. */
  status_bar: boolean
}

export interface UsageLimitsSnapshot {
  /** The backend process's run; revisions compare only within one. */
  generation: string
  /** Rises with every snapshot the backend produces. */
  revision: number
  settings: UsageLimitsSettings
  reports: UsageReport[]
  agents: AgentUsageRow[]
}

export interface TokenUsageSyncStatus {
  total_conversations: number
  synced_conversations: number
  stale_conversations: number
  fact_rows: number
  last_synced_at: string | null
  running: boolean
}

export interface TokenUsageSyncResult {
  scanned: number
  synced: number
  skipped: number
  /** Real faults — retried next pass. The only counter that warrants a toast. */
  failed: number
  /** Transcripts that are gone for good: facts kept, stamp settled, never
   *  retried. Deliberately silent — the reader cannot act on it. */
  lost: number
  turns_written: number
  tokens_written: number
  pruned_conversations: number
}

/** Payload of the `token-usage-sync://progress` event. */
export interface TokenUsageSyncProgress {
  done: number
  total: number
  current_title: string | null
  /** Present only on the final tick. */
  result: TokenUsageSyncResult | null
}

export interface PlanEntryInfo {
  content: string
  priority: string
  status: string
}

export interface AvailableCommandInfo {
  name: string
  description: string
  input_hint?: string | null
  /** The agent marks the command as a skill (claude-agent-acp's AIR
   *  `kind: "skill"`). Absent when it does not. A `/` menu shows the mark only
   *  for a list the agent has marked in full; see `skillMarkedCommands`. */
  skill?: boolean
  /** The skill's `SKILL.md`, when the agent sent its path. A skill bundled
   *  with the agent CLI has none. */
  skill_path?: string | null
  /** A codeg-synthesized command rather than an agent-advertised one (`/btw`
   *  today): the composer intercepts these instead of forwarding them. An
   *  agent that natively advertises the same name lacks this flag and keeps
   *  its forwarding behavior. Mirrors Rust `AvailableCommandInfo::client`. */
  client?: boolean
}

/** The `/btw` command's result (mirror of Rust `BtwCreateResult`): the side
 *  question's new row and its connection, so the UI can open the tab and
 *  watch the answer stream immediately. */
export interface BtwCreateResult {
  conversationId: number
  connectionId: string
}

/**
 * Claude Code's Remote Control for a session that has it on (mirror of Rust
 * `RemoteControlInfo`): the session can be continued from claude.ai/code or the
 * Claude app on a phone for as long as the agent CLI runs.
 */
export interface RemoteControlInfo {
  /** The remote session's claude.ai/code URL; `null` when Claude Code turned
   *  Remote Control on without returning one. */
  session_url: string | null
  /** Remote Control started with the session on its own
   *  (`remoteControlAtStartup`, or a rollout the user may never have chosen;
   *  claude-agent-acp 0.113.0) rather than by the user's `/remote-control`.
   *  Nobody handed the session over, so it does not keep the connection from
   *  the idle teardown (`isConnectionBusy`). Absent when false. */
  at_startup?: boolean
}

export interface SessionUsageUpdateInfo {
  used: number
  size: number
}

/**
 * Wire-level image attached to a tool call (e.g. codex image generation).
 * Mirrors Rust's `ToolCallImageInfo`. Reused by snapshot endpoints and
 * live `tool_call(_update)` events.
 */
export interface ToolCallImageWire {
  data: string
  mime_type: string
  uri?: string | null
}

// ACP events pushed from Rust backend (discriminated by "type" field)
/**
 * One background task settled by a `<task-notification>` transcript record
 * (mirror of Rust `BackgroundSettledInfo`). `task_id` is the launch ack's
 * `agentId` (async sub-agent) or `backgroundTaskId` (background shell);
 * `status` is the notification's `<status>` verbatim (`"completed"` on
 * success). The same id may settle more than once (a resumed sub-agent
 * notifies again).
 *
 * `tool_use_id`/`result` come from the same notification's `<tool-use-id>`/
 * `<result>` tags. The `background_activity` handler uses them to flip the
 * launch card in-memory (rewriting its `[[codeg-background-task]]` marker via
 * `resolveBackgroundTask`) instead of a `refetchDetail` — which double-rendered
 * the #870-held turn and raced the transcript's last write. `tool_use_id` is
 * the launching tool call's id (`toolu_…`), NOT `task_id`. A background shell's
 * notification names its `Bash` call too, whose card has no marker to flip (the
 * store leaves it alone); absent when the notification names no call (an MCP
 * call moved to the background).
 *
 * `interim` (absent unless true) marks a notification whose note says the
 * sub-agent will notify again: it stopped while background work of its own
 * still runs, or it is being resumed. Its result may be interim, it is not the
 * task's end, and it raises no "finished" notification.
 */
export interface BackgroundSettledInfo {
  task_id: string
  status: string
  summary?: string | null
  tool_use_id?: string | null
  result?: string | null
  interim?: boolean
}

/**
 * One launched-but-unresolved background task (mirror of Rust
 * `BackgroundOutstandingTask`), as the producer of `background_activity`
 * accounts it: the Claude transcript watcher, or OpenCode's / Grok's live
 * state. `task_id` is the id its settle carries; `tool_use_id` the launching
 * call (the card a row takes its title from), absent when the launch was never
 * seen; `description` the launch's own words, capped.
 *
 * `kind: "shell"` (Claude's background shells) is also on the AIR async-task
 * channel, which lists it with a stop, so the composer's running list takes
 * only `"agent"` from here.
 */
export interface BackgroundOutstandingTask {
  task_id: string
  kind: "agent" | "shell"
  tool_use_id?: string | null
  description?: string | null
  /** When the producer first saw it launched (or resumed), Unix ms. */
  started_at_ms: number
}

export type AcpEvent =
  /**
   * `parent_tool_use_id` = subagent attribution (claude-agent-acp ≥0.63 with
   * the `subagent-transcript` capability): chunks of a live subagent carry the
   * launching Agent tool call's id and route into its capsule, never the main
   * thread. Absent/null = main-thread content (every other agent, and Claude
   * main-thread chunks).
   */
  | { type: "content_delta"; text: string; parent_tool_use_id?: string | null }
  | { type: "thinking"; text: string; parent_tool_use_id?: string | null }
  | {
      type: "claude_sdk_message"
      session_id: string
      message: unknown
    }
  | {
      type: "tool_call"
      tool_call_id: string
      title: string
      kind: string
      status: string
      content: string | null
      raw_input: string | null
      raw_output: string | null
      locations?: unknown
      meta?: unknown
      /** Present iff agent attached images (e.g. codex-acp v0.14+ image gen). */
      images?: ToolCallImageWire[]
    }
  | {
      type: "tool_call_update"
      tool_call_id: string
      title: string | null
      status: string | null
      content: string | null
      raw_input: string | null
      raw_output: string | null
      raw_output_append?: boolean
      locations?: unknown
      meta?: unknown
      /**
       * Wire-level partial update: present means "replace prior images with
       * this vec", absent means "preserve prior images". Mirrors the
       * `Option<Vec<...>>` semantics on the Rust side.
       */
      images?: ToolCallImageWire[]
    }
  | {
      type: "permission_request"
      request_id: string
      tool_call: unknown
      options: PermissionOptionInfo[]
      /**
       * How many FURTHER permission requests are queued behind this card. Only
       * one card shows at a time, so this is what tells the user "the agent is
       * waiting on me three more times" instead of leaving the rest looking
       * like a hang. Optional: absent on pre-#442 persisted envelopes.
       */
      queued?: number
    }
  | {
      type: "permission_resolved"
      request_id: string
      /** The option that took effect; absent when the request was withdrawn or drained. */
      option_id?: string
      /** Who gave the answer that took effect; absent exactly when `option_id` is. */
      origin?: PermissionAnswerOrigin
    }
  | {
      /**
       * What an answer decided about the card's tool call. Follows the
       * `permission_resolved` that retired the card, only for answers.
       */
      type: "tool_approval"
      approval: ToolApprovalInfo
    }
  | {
      /**
       * Depth-only update: a new request queued up behind the visible card,
       * which publishes no `permission_request` of its own. Without this the
       * card's `queued` count would go stale.
       */
      type: "permission_queue_depth"
      depth: number
    }
  | {
      type: "turn_complete"
      session_id: string
      stop_reason: string
      origin?: "agent_initiated" | "agent_initiated_superseded"
    }
  | {
      // Synthetic notification-only event (chat-channel "user message" push).
      // The frontend reducer has no case for it — it is consumed backend-side.
      type: "user_prompt_sent"
      text_preview: string
      /** Present only on a prompt an extension sent through the host API. */
      origin?: Origin
    }
  | {
      type: "session_started"
      session_id: string
    }
  | {
      type: "conversation_linked"
      conversation_id: number
      folder_id: number
    }
  | {
      // Agent published a live ACP session title. The backend writes the
      // conversation row and broadcasts `conversation://changed`; the
      // frontend does not apply this event itself.
      type: "native_session_title"
      title: string
    }
  | {
      // Claude `/clear` rolled the on-disk transcript to a new uuid. The
      // backend re-points conversation.external_id; the frontend does not
      // apply this event itself.
      type: "transcript_rolled_over"
      transcript_id: string
    }
  | {
      type: "conversation_status_changed"
      conversation_id: number
      status: ConversationStatus
    }
  | {
      type: "session_modes"
      modes: SessionModeStateInfo
    }
  | {
      type: "session_config_options"
      config_options: SessionConfigOptionInfo[]
    }
  | {
      // The agent settled a `session/set_config_option` somewhere other than
      // where the pick asked. Correlated backend-side (see the Rust
      // `ConfigOptionRejected`) because only that side can tell a request's
      // answer from an unsolicited option update. `requested` / `actual` are
      // display labels, already resolved against the option's value list.
      type: "config_option_rejected"
      config_id: string
      option_name: string
      requested: string
      actual: string
      /** The same two as RAW value ids — what `agent-label-vocabulary` keys on.
       *  Optional so a client stays compatible with a server that predates
       *  them. */
      requested_value?: string
      actual_value?: string
    }
  | {
      type: "selectors_ready"
    }
  | {
      type: "prompt_capabilities"
      prompt_capabilities: PromptCapabilitiesInfo
    }
  | {
      type: "fork_supported"
      supported: boolean
    }
  | {
      /** The usage-limits report this session's own login draws on (its
       *  passive binding). The composer shows that report's limits instead
       *  of the agent's configured account's. Sent once, when there is one. */
      type: "usage_limits_report"
      report_id: string
    }
  | {
      /** Whether the agent offers `_session/rewind`, behind a sent message's
       *  "edit and resend" (claude-agent-acp 0.112.0, codex-acp 2.12.0). */
      type: "rewind_supported"
      supported: boolean
    }
  | {
      type: "mode_changed"
      mode_id: string
    }
  | {
      /** The composer's pending mode pick for this connection (applied by a
       *  tab at its next send, never sent to the agent from here). `null`
       *  clears it — once the agent's current mode reached it. */
      type: "composer_mode_changed"
      mode_id: string | null
      explicit?: boolean
    }
  | {
      type: "plan_update"
      entries: PlanEntryInfo[]
    }
  | {
      type: "status_changed"
      status: ConnectionStatus
    }
  | {
      type: "error"
      message: string
      agent_type: string
      /** Stable backend error identifier for localization (e.g. "initialize_timeout"). */
      code: string | null
      /**
       * Diagnostic evidence for errors the backend *inferred* rather than
       * received — the `turn_failed_empty*` family, where the agent reported
       * success and the wire carried no error. Agent stderr tail plus a
       * summary of updates the backend could not parse.
       *
       * Already redacted and length-bounded by the backend. Render it in the
       * alert detail only: it must not reach the OS notification or the
       * connection-status tooltip.
       */
      details?: string | null
    }
  | {
      // codex-acp #289: a retryable turn error that keeps the turn alive (codex
      // auto-retries). NOT a turn failure — rendered as a transient retry
      // indicator that reuses the Claude API-retry banner and clears at the
      // next turn boundary. `error_status` is the HTTP status when codex's
      // `codexErrorInfo` carried one. With AIR advertised, codex 1.2+ replaces
      // this channel with severity-"warning" `session_failure` records, so it
      // now serves only legacy paths.
      //
      // pi shares this channel (#525): pi-acp announces `auto_retry_start` as
      // ordinary prose, so the backend classifies it out of the transcript and
      // routes it here. pi sends an EMPTY `message` — it forwards no error text,
      // only the counters below — and the banner renders its own localized line
      // in that case. All three counters are absent for codex, which reports
      // none of them.
      //
      // Antigravity sends the attempt but no limit or delay for a model call
      // agy makes again itself, which the backend reads off its trajectory.
      type: "turn_retrying"
      message: string
      error_status?: number
      attempt?: number
      max_retries?: number
      retry_delay_ms?: number
      // `message` also streamed as reply text, which the reducers cut out of
      // the live message (Antigravity, before codeg asks it to continue past
      // a transient failure — same rule as `SessionFailureRecord.echoed_in_reply`).
      echoed_in_reply?: boolean
      /** The words that streamed, when they are not `message`'s. */
      echoed_text?: string
    }
  | {
      // JetBrains AIR typed session failure upsert
      // (`_meta.jetbrains.air.sessionFailure`, claude-agent-acp 0.67+/
      // codex-acp 1.2+; published because codeg advertises the client
      // capability). Wire carries UPSERTS ONLY — the reducer applies the same
      // monotonic id+revision merge as the backend snapshot store, and infers
      // resolution (warnings settle at turn boundaries; errors stay active).
      type: "session_failure"
      record: SessionFailureRecord
    }
  /**
   * One ACP Session Notice (claude-agent-acp 0.81+/codex-acp 1.13+; published
   * because codeg advertises `clientCapabilities.session.notices`).
   *
   * NOT a record — no id, no revision, no history position, and never replayed
   * (the backend drops these on the replay seam). Every emission is a distinct
   * event, so the consumer raises a toast rather than merging anything. The
   * `warning`/`error` mirror into `sessionFailures` is a presentation choice
   * made in `acp-connections-context`, not something the wire carries.
   */
  | {
      type: "session_notice"
      notice: SessionNotice
    }
  /**
   * Plugins Claude Code could not load (CLI 2.1.283+, see `PluginLoadFailure`).
   * The backend reads them off the raw SDK stream's `system/init` frames and
   * forwards a set once per connection, again only when it changes. NOT
   * replayed and not kept in the snapshot — like a notice, it is an event.
   */
  | {
      type: "plugin_load_failures"
      failures: PluginLoadFailure[]
    }
  /**
   * A JetBrains AIR async-task delta (claude + codex, and Grok workflows
   * translated to the same shape — see `AsyncTaskDelta`).
   * PARTIAL by design: the reducer merges it into the connection's task table
   * by the same rule the backend snapshot applies, and only a `spawned` delta
   * may create a row.
   */
  | {
      type: "async_task"
      delta: AsyncTaskDelta
    }
  | {
      type: "session_load_failed"
      session_id: string
      message: string
      /**
       * Stable backend identifier: `"resource_not_found"`,
       * `"session_unavailable"`, `"session_archived"`, `"session_busy"`,
       * `"provider_mismatch"`, or `"permissions_mismatch"`.
       *
       * `"permissions_mismatch"` keeps the session too: codex-acp (2.16+)
       * reopens a thread with the permissions codex stored for it and refuses
       * one that none of the modes it offers now can represent; a sandbox mode
       * set in Codex's settings is named up front and opens it.
       *
       * `"provider_mismatch"` does not mean gone either: codex (0.166+) keeps a
       * conversation on the model provider it started with and refuses it under
       * any other, and switching back opens it. `message` is then codex's own
       * sentence, which names both providers.
       *
       * The first three mean the session is gone. `"session_busy"` does not —
       * another live holder has it open (another Codex client — the app, the
       * CLI or an IDE extension — or, for about a minute after a fork, the
       * forking session, until codex unloads the parent it closed; for Kimi
       * Code, another Kimi process on the same home until it has been idle
       * for 3 s), and it clears when that one lets go.
       */
      code: string
    }
  | {
      type: "available_commands"
      commands: AvailableCommandInfo[]
    }
  | {
      type: "usage_update"
      used: number
      size: number
    }
  /**
   * The prompt the agent predicts the user will send next (claude-agent-acp
   * 0.92.0's `_meta.promptSuggestions`), offered as gray text in the empty
   * composer; Tab fills it in. `null` withdraws the one held. Current state,
   * like `usage_update`: the snapshot carries the last one, and a new prompt
   * clears it.
   */
  | {
      type: "prompt_suggestion"
      text: string | null
    }
  /**
   * Claude Code's Remote Control turned on (an object) or off (`null`), read
   * from claude-agent-acp 0.93.0's reply to a `/remote-control` prompt.
   * Current state, like `prompt_suggestion`: the snapshot carries it while it
   * is on.
   */
  | {
      type: "remote_control"
      remote_control: RemoteControlInfo | null
    }
  /**
   * Out-of-turn activity surfaced from the agent's own session transcript by
   * the backend watcher (Claude only): async sub-agent / background-shell
   * `<task-notification>` completions, the agent's continued work after them,
   * and cron//loop autonomous turns (which produce no wire events at all).
   * `turns` are UPSERTs keyed by `MessageTurn.id` into the conversation
   * runtime store's background overlay; `settled` entries each raise one OS
   * notification; `outstanding` mirrors into the connection for the idle-sweep
   * exemption, and `outstanding_tasks` — the same tasks one by one, the
   * producer's WHOLE current set on every event (absent = none) — feeds the
   * composer's running list.
   */
  | {
      type: "background_activity"
      session_id: string
      turns?: MessageTurn[]
      outstanding: number
      outstanding_tasks?: BackgroundOutstandingTask[]
      settled?: BackgroundSettledInfo[]
      watermark: number
    }
  /**
   * A live progress tick for a background sub-agent whose launch card has left
   * the live message (Grok: its launching turn ended, or a later turn runs).
   * `meta` is merged into the launch card's own `meta` in memory, the way a
   * settle rewrites its lifecycle marker; nothing is persisted.
   */
  | {
      type: "background_task_progress"
      session_id: string
      tool_use_id: string
      task_id: string
      meta: Record<string, unknown>
    }
  /**
   * A `delegate_to_agent` MCP tool call from the parent agent has spawned a
   * child sub-session and the child's prompt is in flight. Emitted as soon as
   * the broker registers the pending call. Frontend uses this to build the
   * parent ↔ child mapping the delegation row reads.
   */
  | {
      type: "delegation_started"
      parent_connection_id: string
      parent_tool_use_id: string
      child_connection_id: string
      child_conversation_id: number
      agent_type: AgentType
      /** Bounded preview of the delegated task text. Labels the card on
       *  hosts whose parent tool call never carries the arguments in
       *  `raw_input` (Cursor). Optional for older-backend tolerance. */
      task_preview?: string | null
      /** Broker-minted task id (the `task_id=` embedded in the running ack). */
      task_id?: string | null
      /** The assistant the child runs as (`agent_type` is then its agent).
       *  Absent for a plain agent delegation. */
      assistant_id?: number | null
      assistant_name?: string | null
      /** The owner's assistant it runs as (its uid); with it, `assistant_id`
       *  is that assistant's row. */
      bot_uid?: string | null
    }
  /**
   * The child sub-session has finished (or errored / timed out / been
   * canceled). The MCP tool_result has been delivered to the parent agent;
   * frontend settles the delegation row from "running" to ok/err.
   */
  | {
      type: "delegation_completed"
      parent_connection_id: string
      parent_tool_use_id: string
      child_connection_id: string
      child_conversation_id: number
      /** Child agent type. Carried so a frontend that missed the
       *  `delegation_started` event (mounted mid-flight, reconnect, or
       *  snapshot replay) can bind the correct agent instead of a default. */
      agent_type: AgentType
      result: DelegationResultSummary
      /** Mirrors `delegation_started`'s assistant identity. */
      assistant_id?: number | null
      assistant_name?: string | null
      bot_uid?: string | null
    }
  /**
   * A codeg delegation of this (parent) connection started (`running`) or
   * reached a terminal state. Lifecycle accounting only: unlike the two events
   * above it also covers a delegation whose parent tool call couldn't be
   * identified (no card), which still dies with its parent.
   */
  | {
      type: "delegation_child_running"
      child_connection_id: string
      running: boolean
    }
  /**
   * The user's submitted prompt, broadcast on the connection stream so OTHER
   * clients viewing this conversation synthesize the user turn in real time.
   * The sending client renders its own optimistic turn and ignores this echo.
   * Emitted only for root sends (delegation children synthesize kickoff text
   * separately).
   */
  | {
      type: "user_message"
      message_id: string
      blocks: UserMessageBlock[]
      /** Present only on a prompt an extension sent through the host API;
       *  absent means "not an extension". */
      origin?: Origin
    }
  /** An extension rewrote that prompt: its copy shows `display` instead. */
  | PromptRewrittenEvent
  /**
   * The user submitted a live-feedback note while the agent is mid-turn (the
   * `check_user_feedback` steering path). Broadcast so every client viewing
   * this conversation renders the pending note; also captured in the snapshot.
   */
  | {
      type: "feedback_submitted"
      item: FeedbackItem
    }
  /**
   * The agent read one or more pending feedback notes via `check_user_feedback`.
   * Carries the note ids + the delivery instant; clients flip those notes to
   * `delivered` (they already hold the text from `feedback_submitted` / snapshot).
   */
  | {
      type: "feedback_consumed"
      ids: string[]
      delivered_at: string
    }
  | { type: "feedback_failed"; id: string; message: string }
  /**
   * An agent called `ask_user_question`: a blocking multiple-choice prompt the
   * user must answer. Broadcast so every client renders the interactive card
   * above the input box; also captured in the snapshot for mid-turn attach.
   */
  | {
      type: "question_request"
      question_id: string
      questions: QuestionSpec[]
    }
  /**
   * A pending question was answered (from any client) or canceled (tool call
   * aborted / connection drained). Clients clear the matching card.
   */
  | {
      type: "question_resolved"
      question_id: string
      /** Whose answer took effect, or that it was withdrawn. */
      resolution?: AnswerResolution
    }
  /**
   * A Grok `exit_plan_mode` call: the agent finished planning and is blocked on
   * the user's approval of the plan. Broadcast so every client renders the
   * interactive plan-approval card; also captured in the snapshot for attach.
   */
  | {
      type: "plan_approval_request"
      approval_id: string
      tool_call_id: string
      plan_markdown: string
    }
  /**
   * A pending plan approval was answered (from any client) or canceled
   * (connection drained). Clients clear the matching card.
   */
  | {
      type: "plan_approval_resolved"
      approval_id: string
      resolution?: AnswerResolution
    }
  /**
   * The assistant that dispatched this session answers its questions and
   * plan approvals for the owner: a window does not notify them.
   */
  | {
      type: "ask_delegate"
      delegate?: AskDelegate | null
    }
  /**
   * A question or plan approval the assistant was answering is now the
   * owner's. The assistant notifies them itself (`personal-agent://notify`,
   * 1.13); a window has nothing more to do.
   */
  | {
      type: "ask_forwarded"
      request_id: string
      kind: "question" | "plan" | "permission"
    }
  /**
   * The agent's effective settings (env vars / model provider / native config)
   * changed AFTER this connection spawned, so the running process is still on
   * its launch-time config. The frontend shows a "restart to apply" banner.
   * `stale: false` means a prior drift was reverted (the setting was changed
   * back) and the banner should clear. Mirrored into `LiveSessionSnapshot` so a
   * snapshot attach (reconnect, refresh, new tile) recovers the state.
   */
  | {
      type: "session_config_stale"
      stale: boolean
      kind: ConfigStaleKind
    }

/** Which settings surface drifted (mirror of Rust `ConfigStaleKind`), used to
 *  word the "restart to apply" banner. */
export type ConfigStaleKind = "agent_config" | "model_provider"

/** A block of a broadcast user prompt (mirror of Rust `UserMessageBlock`).
 *  Narrower than the persisted `ContentBlock`: only what a viewer needs to
 *  render the user turn. Resource/resource-link prompt blocks are folded into
 *  `text` markdown links backend-side. */
export type UserMessageBlock =
  | { type: "text"; text: string }
  | { type: "image"; data: string; mime_type: string }

/**
 * Mirror of Rust `DelegationResultSummary`. `kind` discriminates Ok vs Err;
 * Ok carries `duration_ms` (broker-measured) and an optional `text_preview`
 * (≤ ~2 KiB of the child's final assistant text, so the parent card can render
 * the result inline without re-fetching the child session); Err carries a
 * stable code from the `DelegationError` taxonomy (e.g. `"timeout"`,
 * `"canceled"`).
 */
export type DelegationResultSummary =
  | { kind: "ok"; duration_ms: number; text_preview?: string | null }
  | { kind: "err"; error_code: string }

/**
 * Wire envelope for all ACP events. JSON shape is flat via Rust's serde
 * flatten: { seq, connection_id, type, ...variant fields }. Expressed in TS
 * as an intersection that distributes over the AcpEvent discriminated union,
 * so `envelope.type` narrows the variant fields just like on AcpEvent.
 *
 * `seq` is a monotonically-increasing per-connection sequence number. Phase 0
 * always emits 0 (placeholder); Phase 1 wires it to the real counter, after
 * which clients use it as a dedup anchor between snapshot fetches and the
 * live event stream (drop events with seq <= last_event_seq from snapshot).
 *
 * 所有 ACP 事件统一通过此 envelope 发出，详见 spec phase 0/1。
 */
export type EventEnvelope = {
  seq: number
  connection_id: string
} & AcpEvent

// --- LiveSessionSnapshot wire types (mirror src-tauri/src/acp/session_state.rs) ---

export type ToolCallStatus = "pending" | "in_progress" | "completed" | "failed"

export type ToolKind =
  | "read"
  | "edit"
  | "delete"
  | "move"
  | "search"
  | "execute"
  | "think"
  | "fetch"
  | "other"

export type ToolCallOutput =
  | { kind: "text"; content: string }
  | { kind: "error"; message: string }
  | { kind: "json"; value: unknown }

export interface ToolCallState {
  id: string
  kind: ToolKind
  label: string
  status: ToolCallStatus
  input: unknown | null
  output: ToolCallOutput | null
  content: string | null
  /** File locations affected by this tool call. Opaque pass-through. */
  locations: unknown | null
  /** ACP extensibility metadata. Opaque pass-through. */
  meta: Record<string, unknown> | null
  /**
   * Images attached to this tool call (e.g. codex-acp v0.14+ image gen).
   * Persisted on the snapshot so a frontend reconnecting mid-turn / after
   * refresh sees the same image. May be absent on older snapshots.
   */
  images?: ToolCallImageWire[]
}

export type LiveContentBlock =
  /** `parent_tool_use_id`: see `AcpEvent.content_delta` — subagent attribution. */
  | { kind: "text"; text: string; parent_tool_use_id?: string | null }
  | { kind: "thinking"; text: string; parent_tool_use_id?: string | null }
  | { kind: "tool_call_ref"; tool_call_id: string }
  | { kind: "plan"; entries: unknown }

export interface LiveMessage {
  id: string
  role: MessageRole
  content: LiveContentBlock[]
  started_at: string
  /** The turn failed, in the agent's words (a terminal `SessionFailure`
   *  applied while it ran): the reducer's closing `turn_error` block, for a
   *  client hydrating before `TurnComplete`. */
  turn_error?: string | null
}

export interface PendingPermissionState {
  request_id: string
  tool_call_id: string
  /**
   * Raw ACP tool_call JSON forwarded from the agent (rawInput / content /
   * locations / patch / plan all preserved). Frontend's
   * `parsePermissionToolCall` consumes this directly to render the approval
   * dialog after a refresh; flattening to a description loses everything
   * except the title.
   */
  tool_call: unknown
  options: PermissionOptionInfo[]
  created_at: string
  /** Requests queued behind this card; kept live by `permission_queue_depth`. */
  queued?: number
}

/**
 * Snapshot-recoverable record of an in-flight (running) sub-agent delegation,
 * keyed by `parent_tool_use_id`. Mirror of Rust `ActiveDelegationState`. Only
 * running delegations are carried here — completed ones are removed (recovered
 * instead from the child's persisted DB row via `inject_delegation_meta`, or
 * the live `DelegationProvider` binding). Unlike `active_tool_calls`, these
 * survive the parent's `TurnComplete`, so a web/server client can recover the
 * running parent↔child binding from the snapshot on any attach — even when it
 * missed the transient `delegation_started` event.
 */
export interface ActiveDelegationState {
  parent_tool_use_id: string
  child_connection_id: string
  child_conversation_id: number
  agent_type: AgentType
  /** Task label + broker task id mirrored from `delegation_started` so a
   *  snapshot re-attach reseeds the binding WITH its label (required on
   *  hosts whose tool call `raw_input` never carries the arguments). */
  task_preview?: string | null
  task_id?: string | null
  /** The assistant the child runs as, mirrored for the same reason. */
  assistant_id?: number | null
  assistant_name?: string | null
  bot_uid?: string | null
}

/** Lifecycle of a live-feedback note (mirror of Rust `FeedbackStatus`). */
export type FeedbackStatus = "pending" | "sent" | "delivered" | "failed"

/**
 * A user-submitted live-feedback ("steering") note (mirror of Rust
 * `FeedbackItem`). Turn-scoped: the backend clears the set when the next turn's
 * `user_message` arrives. `delivered_at` is set once the agent reads it.
 */
export interface FeedbackItem {
  id: string
  text: string
  created_at: string
  status: FeedbackStatus
  delivery_error?: string | null
  delivered_at?: string | null
  /** What the user actually sent, when the note carried more than plain text
   *  (image attachments). Absent for a text-only note — every pull-channel one,
   *  and the historical native one — where `text` is the whole message.
   *
   *  Needed because `text` is the DISPLAY form the composer collapses a draft
   *  into, so a steered image would otherwise reach the live transcript as
   *  words about an image. Backend-projected by `user_blocks_from_prompt`
   *  after hydration, the same shape `user_message` broadcasts. */
  blocks?: UserMessageBlock[] | null
  /** Set when an extension rewrote the note before it went out (extensions
   *  plan §7.3): `text`/`blocks` are then the approved copy. Absent for every
   *  note no extension rewrote. */
  rewrite?: FeedbackRewrite | null
}

/** How an extension rewrote a feedback note (Rust `FeedbackRewrite`). The
 *  person's own text rides the note: a note has no stored original to ask
 *  `acp_get_prompt_original` for. */
export interface FeedbackRewrite {
  send_id: string
  /** The rewriting extension instances, in chain order. */
  extensions: InstanceId[]
  /** What the person wrote. */
  original: string
}

/** An opaque one-time prompt admission handle (Rust `PromptHandle`). Only the
 *  backend mints one; send it back as `acp_prompt`'s `promptHandle`. */
export type PromptHandle = string

/** The visible copy of an admitted prompt (Rust `PromptDisplayCopy`). */
export interface PromptDisplayCopy {
  text: string
  blocks: UserMessageBlock[]
}

/** A prompt or note that was admitted but not consumed (Rust
 *  `PromptReroute`). `handle: null`: nothing was admitted — resend the
 *  caller's own draft, as before extensions. */
export interface PromptReroute {
  handle: PromptHandle | null
  display: PromptDisplayCopy
}

/** An extension refused a prompt (Rust `PromptDenial`). Nothing changed. */
export interface PromptDenial {
  reason: string
  /** The refusing extension's instance id. */
  extension?: InstanceId | null
  /** What the person wrote, for the composer to take back (CCR X3-3): only
   *  for a send by a held prompt's handle, whose queue row showed the
   *  approved display copy. Absent for every other refusal. */
  original?: PromptDisplayCopy | null
  /** Not refused but stopped: the connection was cancelled while the
   *  extensions admitted the send (plan §7.1, §7.3). Nothing went out; the
   *  draft goes back without a refusal notice. Absent for every refusal. */
  cancelled?: boolean
}

/** What `acp_prompt` answers (Rust `PromptSendOutcome`). With the
 *  "Experimental: Extensions" switch off only `admitted` occurs. */
export type PromptSendOutcome =
  | { kind: "admitted"; conversationId: number | null }
  | ({ kind: "rerouted" } & PromptReroute)
  | ({ kind: "denied" } & PromptDenial)

/** What `submit_session_feedback` answers (Rust `FeedbackSubmitOutcome`).
 *  `rerouted` stands for every case that used to fail with `NoActiveTurn`. */
export type FeedbackSubmitOutcome =
  | { kind: "submitted"; item: FeedbackItem }
  | ({ kind: "rerouted" } & PromptReroute)
  | ({ kind: "denied" } & PromptDenial)

/** What `acp_respond_permission` and `personal_agent_respond_permission`
 *  answer (Rust `PermissionSettlement`). Only `settled` means the answer took
 *  effect; `invalidState` keeps the request open (an extension's answer that
 *  may not settle it — never a person's). */
export type PermissionSettlement =
  | { kind: "settled" }
  | { kind: "invalidState"; reason: string }
  | { kind: "notFound" }

/** `prompt_rewritten` on the connection event stream (an `AcpEvent`): an
 *  extension rewrote a prompt; the optimistic copy with `message_id` shows
 *  `display` instead. Live only — a reloaded history finds the rewrite by the
 *  turn's `send_id`. */
export interface PromptRewrittenEvent {
  type: "prompt_rewritten"
  message_id: string
  display: PromptDisplayCopy
  send_id: string
  extensions: InstanceId[]
}

/** What `acp_get_prompt_original` answers for a rewritten prompt (Rust
 *  `PromptOriginal`): the text the user sent and the extensions that rewrote
 *  it, in chain order. */
export interface PromptOriginal {
  original: string
  extensions: InstanceId[]
}

/** Snapshot of the most recent ACP runtime error. */
export interface SessionLastError {
  message: string
  code?: string | null
  /** Mirrors `AcpEvent` error `details`; already redacted by the backend. */
  details?: string | null
}

/**
 * One JetBrains AIR typed session failure record (mirror of Rust
 * `SessionFailureRecord`; claude-agent-acp 0.67+/codex-acp 1.2+, published
 * only because codeg advertises `clientCapabilities._meta.jetbrains.air`).
 *
 * The wire carries UPSERTS ONLY: a record is revised in place through
 * `id`+`revision` (per-id, from 1), and adapters never publish resolution —
 * consumers reject `revision <=` the stored one and infer lifecycle
 * themselves (see `lib/session-failures.ts`): severity-"warning" records
 * settle at CLEAN (`end_turn`) turn ends only — a cancelled/failed exit did
 * not recover, and a failed turn's terminal record arrives just before its
 * `turn_complete` (riding the prompt response) as a same-id higher-revision
 * error escalation — while severity-"error" records stay active until the
 * user acts (a new prompt settles everything; a recurrence re-arms via a
 * higher revision on the same id). Entries are retained resolved so each
 * doubles as its id's revision watermark — dropping one would let a delayed
 * stale upsert resurrect it.
 */
/**
 * One ACP Session Notice (mirror of Rust `SessionNotice`) — fire-and-forget
 * advisory text from the Session Notices RFD.
 *
 * Replaces, on connections that advertise the capability, the `**bold label:**`
 * agent-message line both adapters used to fold these into, and it OUTRANKS the
 * AIR advisory lane — which is why `warning`/`error` notices are mirrored into
 * a synthetic {@link SessionFailureRecord} so the banner keeps working.
 */
export interface SessionNotice {
  /** `info` | `warning` | `error` today; an unrecognized level renders as
   *  `info` rather than being dropped. */
  severity: string
  /** Adapter-authored, non-empty, in the adapter's own English — passed through
   *  verbatim, exactly as `SessionFailureRecord.title` already is. */
  title: string
  description?: string | null
}

/**
 * One entry of Claude Code's `system/init.plugin_errors` (CLI 2.1.283+): a
 * plugin that did not load, or loaded without one of its components.
 */
export interface PluginLoadFailure {
  /** `name@marketplace`, or the positional `inline[N]` / `synced[N]` tag of a
   *  directory entry that failed before it had a name. */
  plugin: string
  /** The CLI's category, from an open set (`path-not-found`, `generic-error`,
   *  `manifest-validation-error`, `dependency-unsatisfied`, …). */
  kind: string
  /** CLI-authored English, shown verbatim. */
  message: string
  /** The entry's path, for a directory entry that did not load at all. */
  path?: string | null
}

export interface SessionFailureRecord {
  id: string
  /** Per-id upsert revision, from 1. */
  revision: number
  /** AIR category — `connection|access|limit|request|service|unknown` today;
   *  unrecognized values fall back to the `unknown` rendering. */
  category: string
  /** `"warning"` (transient, auto-recovering) or `"error"` (terminal). */
  severity: string
  /** Adapter-authored user-facing text; may be empty (the banner then falls
   *  back to the localized category label). */
  title: string
  details?: string | null
  /** Suggested recovery actions — subset of `retry|login|new_session` today;
   *  unrecognized entries are not rendered. */
  actions?: string[]
  /** Client-inferred lifecycle (never on the wire). */
  resolved?: boolean
  /** Set when the USER closed the strip (client-local, never on the wire).
   *  Implies `resolved`, but must NOT render as "recovered": the incident was
   *  silenced, not fixed — saying otherwise would be a lie whenever the
   *  connection is still down. */
  dismissed?: boolean
  /** codeg's own, never an adapter's: this terminal record was also told as
   *  one whole reply chunk of the turn it ended (Antigravity tells a dead
   *  executor that way), so the failure line takes those words' place
   *  (`dropEchoedFailureText`). */
  echoed_in_reply?: boolean
  /** With `echoed_in_reply`: the words that streamed, when they are not
   *  `title`'s (`agy acp` streams the raw executor error). */
  echoed_text?: string
}

/**
 * Cumulative cost of one async task (mirror of Rust `AsyncTaskUsage`). All
 * three counters are present together or the object is absent — the adapter
 * drops a partial one.
 */
export interface AsyncTaskUsage {
  total_tokens: number
  tool_uses: number
  duration_ms: number
}

/**
 * One JetBrains AIR async task (mirror of Rust `AsyncTaskRecord`;
 * claude-agent-acp 0.73+ and codex-acp 1.10+, published only because codeg
 * advertises the `asyncTasks` AIR capability — plus Grok's background
 * workflows, which the backend translates from Grok's own `workflow_updated`).
 *
 * The agent's NON-AGENT background work: Claude's background shells, workflows
 * and monitors; codex's background terminals; Grok's workflows. Sub-agents are
 * excluded by the adapters themselves. This is the MERGED row, not a wire
 * frame — the adapter announces a task once and then revises it with partial
 * deltas (`AsyncTaskDelta`), and the reducer applies the same merge as the
 * backend's `SessionState::apply_event` so a client hydrating from the snapshot
 * and one that saw every delta agree.
 *
 * codex fills in far less than claude: no `description`, `usage` or
 * `output_file_path`, and `task_id` simply EQUALS `tool_call_id` for a
 * root-session task. Every one of those is optional by design, so the strip
 * degrades to a name-only row rather than rendering blanks.
 */
export interface AsyncTaskRecord {
  task_id: string
  /** Adapter-authored label — claude: the workflow name, else the description;
   *  codex: the launching tool call's title, else the raw command; Grok: the
   *  workflow name. */
  name: string
  /** Already friendly: `shell` | `workflow` | `monitor` | `task`, or an
   *  unmapped future value rendered as itself. NOT the SDK's raw type.
   *  codex publishes `shell` for every background terminal. claude 0.97.0+
   *  publishes `turn` for a turn Claude Code started on its own
   *  (`AUTONOMOUS_TURN_TASK_TYPE`), and 0.98.0+ `monitor` for the task of a
   *  `Monitor` call. */
  task_type: string
  description: string
  /** Whether the task earns its own transcript card upstream. The strip renders
   *  either way and does not read this today; `false` marks work already drawn
   *  as an ordinary tool call (a background `Bash` is). */
  show_in_transcript: boolean
  /** Whether `_session/async_task/stop` is offered for this task. Always
   *  `false` for Grok, which has no such request, and for a Claude Code
   *  monitor (claude-agent-acp 0.98.0+), which the adapter will not stop. */
  can_stop: boolean
  /** `running` | `paused` | `completed` | `failed` | `stopped`. Anything
   *  outside the terminal three is treated as still live. */
  state: string
  summary?: string | null
  last_tool_name?: string | null
  usage?: AsyncTaskUsage | null
  /** Absolute path to the task's output file, when the adapter recovered one. */
  output_file_path?: string | null
  /** The tool call this task belongs to, when it has one. */
  tool_call_id?: string | null
  /** The phase a multi-step task is in (a Grok workflow's current phase).
   *  Empty = none right now. */
  phase?: string | null
  /** The child agent the task is running right now (a Grok workflow's current
   *  agent). Empty = none right now. */
  current_agent?: string | null
}

/**
 * One async-task delta as it arrived on the wire (mirror of Rust
 * `AsyncTaskDelta`). `task_id` says which row, `spawned` says whether this
 * frame may CREATE one, and every other field is an optional revision —
 * ABSENT MEANS UNCHANGED, never "clear it".
 */
export interface AsyncTaskDelta {
  task_id: string
  /** True only for a frame carrying a task's identity: AIR's
   *  `async_task_spawned`, and every Grok workflow frame (each restates the
   *  whole run). A delta naming an unknown task is dropped rather than
   *  creating a nameless placeholder row. */
  spawned: boolean
  name?: string | null
  task_type?: string | null
  description?: string | null
  show_in_transcript?: boolean | null
  can_stop?: boolean | null
  state?: string | null
  summary?: string | null
  last_tool_name?: string | null
  usage?: AsyncTaskUsage | null
  output_file_path?: string | null
  tool_call_id?: string | null
  /** Grok restates its whole workflow on every frame, so an EMPTY string here
   *  means "none any more" — absent still means unchanged. */
  phase?: string | null
  current_agent?: string | null
}

export interface LiveSessionSnapshot {
  connection_id: string
  conversation_id: number | null
  folder_id: number | null
  status: ConnectionStatus
  external_id: string | null
  live_message: LiveMessage | null
  active_tool_calls: ToolCallState[]
  pending_permission: PendingPermissionState | null
  /** Awaiting-answer `ask_user_question`, recoverable on mid-turn attach.
   *  Absent (omitted) when no question is pending. */
  pending_question?: PendingQuestionState | null
  /** Awaiting-decision Grok `exit_plan_mode` approval, recoverable on mid-turn
   *  attach. Absent (omitted) when no approval is pending. */
  pending_plan_approval?: PendingPlanApprovalState | null
  /** What the dispatching assistant answers here for the owner. Absent when
   *  nobody does. */
  ask_delegate?: AskDelegate | null
  /** In-flight user prompt for the current turn — lets a client attaching
   *  mid-turn render the user turn. Absent (omitted) when no turn is in flight. */
  pending_user_message?: {
    message_id: string
    blocks: UserMessageBlock[]
  } | null
  /** Live sub-agent delegations recoverable from the snapshot. May be absent
   *  on older server payloads (then treated as `[]`). */
  active_delegations?: ActiveDelegationState[]
  /** Child connection ids of every codeg delegation still running, card or
   *  not (see `delegation_child_running`). Absent when empty / on older
   *  servers (then treated as `[]`). */
  delegated_children?: string[]
  /** Live-feedback notes for the current turn. Absent on older payloads /
   *  when empty (then treated as `[]`). */
  feedback?: FeedbackItem[]
  /** Launched-but-unresolved background tasks (async sub-agents / background
   *  shells) accounted from the transcript. Lets a client attaching
   *  mid-episode recover the pending count the one-shot `background_activity`
   *  events won't replay. Absent / omitted when zero. */
  background_outstanding?: number
  /** Those tasks one by one (see `BackgroundOutstandingTask`). Absent /
   *  omitted when empty. */
  background_outstanding_tasks?: BackgroundOutstandingTask[]
  /** Whether this agent has the `check_user_feedback` tool (fixed at launch).
   *  The frontend gates the feedback bar on this — the agent's real capability —
   *  not the (possibly later-toggled) global setting. Absent → `false`. */
  feedback_tool_available?: boolean
  /** Whether feedback notes ride the native `_session/steering` push channel
   *  (synthesized backend-side from advertisement + registry policy + runtime
   *  version proof — the frontend must NOT re-derive it from agent type).
   *  Absent → `false`. */
  native_steering_available?: boolean
  modes: SessionModeStateInfo | null
  current_mode: string | null
  config_options: SessionConfigOptionInfo[] | null
  prompt_capabilities: PromptCapabilitiesInfo | null
  usage: SessionUsageUpdateInfo | null
  /** The follow-up prompt the agent last predicted (see the
   *  `prompt_suggestion` event). Absent when there is none. */
  prompt_suggestion?: string | null
  /** Claude Code's Remote Control while it is on (see the `remote_control`
   *  event). Absent when it is off. */
  remote_control?: RemoteControlInfo | null
  fork_supported: boolean
  /** See the `rewind_supported` event. Omitted when false. */
  rewind_supported?: boolean
  /** See the `usage_limits_report` event. Omitted when there is none. */
  usage_report_id?: string | null
  available_commands: AvailableCommandInfo[]
  selectors_ready: boolean
  /** The composer's pending mode pick (see the `composer_mode_changed`
   *  event). Absent when there is none. */
  composer_mode_id?: string | null
  /** Whether the running session is on stale (launch-time) config after a later
   *  settings save. Absent on older server payloads (then treated as `false`). */
  config_stale?: boolean
  /** Which settings surface drifted; present only while `config_stale`. */
  config_stale_kind?: ConfigStaleKind | null
  /** Latest agent/runtime error recoverable after reconnect. */
  last_error?: SessionLastError | null
  /** AIR typed session failure table — resolved entries and their revision
   *  watermarks included, so an attaching client seeds the same monotonic
   *  merge the live path applies. Absent while empty (the common case). */
  session_failures?: SessionFailureRecord[]
  /** The connection's recent approval records, oldest first, one per tool
   *  call. Absent while empty (the common case). */
  tool_approvals?: ToolApprovalInfo[]
  /** AIR async tasks, merged. Terminal rows included: they carry the ids the
   *  subsequent live deltas revise, so a client seeded without them would
   *  re-create a settled task as a running one on its next correction. Absent
   *  while empty (the common case). */
  async_tasks?: AsyncTaskRecord[]
  /** Goal-control action vocabulary the goal card gates its buttons on: the
   *  advertised `_meta.goal.actions` for neutral-goal adapters (claude has no
   *  "pause"), else the legacy ["pause","clear"] pair. `null` while the
   *  connection is still initializing (nothing known yet — stay fail-closed
   *  and re-read); absent only on a server too old to carry the field. */
  goal_actions?: string[] | null
  event_seq: number
}

// Connection info returned by acp_list_connections
export interface ConnectionInfo {
  id: string
  agent_type: AgentType
  status: ConnectionStatus
}

// Live connection bound to a conversation, returned by
// acp_find_connection_for_conversation. `null` means no live connection (read
// persisted detail instead of attaching). `event_seq` is the connection's
// progress at discovery time — informational only; viewers always cold-attach
// (full snapshot, no cursor), since they've applied no prior events.
export interface ConversationConnectionInfo {
  connection_id: string
  event_seq: number
}

// ACP agent info returned by acp_list_agents
export interface AcpAgentInfo {
  agent_type: AgentType
  /**
   * Whether this agent has a codeg-known skill store — every built-in, and
   * custom agents that declared the shared `.agents/skills` store. Gates the
   * skills matrices.
   */
  skills_capable: boolean
  registry_id: string
  registry_version: string | null
  /**
   * Whether "install a specific version" can actually fetch that version.
   *
   * NOT the same as `registry_version != null`, which is what this page used to
   * infer it from: a binary agent's custom install substitutes the requested
   * version into the pinned download URL, and Antigravity's URLs carry a Google
   * build id rather than its registry version — so the substitution is a no-op
   * and the install would relabel the same bytes under a version that was never
   * fetched. The backend answers per-platform.
   */
  supports_custom_version: boolean
  name: string
  description: string
  available: boolean
  distribution_type: string
  /**
   * Whether codeg's entry for this agent is a third-party ACP *adapter*
   * wrapping a vendor CLI of a different name (Claude Code → claude-agent-acp,
   * Codex → codex-acp). Surfaces without a preflight result use it to say "the
   * ACP adapter isn't installed" rather than "the agent isn't" — the single
   * most-reported confusion.
   */
  is_acp_adapter: boolean
  /**
   * The vendor's install page for an agent codeg launches but never installs
   * (`distribution_type === "system"`, e.g. Kiro CLI). Absent for every agent
   * codeg installs itself.
   */
  install_url?: string | null
  /** Whether that install can be upgraded from Settings through the vendor's
   * own updater (`acpUpdateSystemAgent`). */
  supports_self_update?: boolean
  /**
   * For custom agents, where the definition came from ("registry" | "manual");
   * null for built-ins. A manual definition's registry_version is user-typed,
   * so the version-status check shows only the local version for those.
   */
  custom_source: string | null
  enabled: boolean
  sort_order: number
  installed_version: string | null
  env: Record<string, string>
  /**
   * The RESOLVED `CODEG_ACP_HOST_TOOLS` verdict: whether the next launch hands
   * the `fs/*` + `terminal/*` channels — and, with them, codeg-mcp's delegation
   * tools — back to the agent. Resolved by the same Rust function the launch
   * uses, so it covers BOTH the per-agent `env` above and codeg's own process
   * env; reading `env` here would miss the second.
   */
  host_tools_agent_mode: boolean
  config_json: string | null
  config_file_path: string | null
  system_instructions_file_path?: string | null
  system_instructions_content?: string | null
  codex_auth_json: string | null
  codex_config_toml: string | null
  /** Compact structured codex model-catalog source (the custom-model list),
   *  round-tripped into the settings editor. Codex + api-key mode only. */
  codex_model_catalog: string | null
  /** Parsed sandbox / approval keys backing the Codex panel's structured
   * controls. Codex agent only; derived from codex_config_toml. */
  codex_sandbox_settings: CodexSandboxSettings | null
  cline_secrets_json: string | null
  /** Raw ~/.hermes/config.yaml text, for the Hermes panel's advanced editor. */
  hermes_config_yaml: string | null
  /** Raw ~/.grok/config.toml text, for the Grok panel's config-file editor. */
  grok_config_toml: string | null
  /** Parsed scalar settings backing the Grok panel's structured controls. Only
   * populated for the Grok agent; derived from grok_config_toml. */
  grok_settings: GrokSettings | null
  /** Raw ~/.cursor/cli-config.json text, for the Cursor panel's advanced view. */
  cursor_cli_config_json: string | null
  /** Parsed scalar settings backing the Cursor panel's structured controls
   * (sandbox / permission rules; the Run Everything permission mode is a
   * launch flag, not a config key). Cursor agent only. */
  cursor_settings: CursorSettings | null
  /** The /model picker ids codeg adds for its Claude sessions while no model
   *  provider is bound (a bound provider keeps its own in its model JSON).
   *  Claude Code only. */
  claude_model_picker?: string[] | null
  model_provider_id: number | null
  /** The format the bound provider is talked to in. */
  model_provider_protocol?: ProviderProtocol | null
  /** The agent's own model value for the bound provider, in its format:
   *  Claude Code's `ClaudeProviderModel` JSON, Codex's `CodexModelConfig`
   *  JSON, else a model id. */
  model_provider_model?: string | null
  /** Display icon for a custom ACP agent — normally an inlined
   *  `data:image/…;base64,…` URL. Always null for built-ins, which ship
   *  hand-drawn marks in `agent-icon.tsx`. */
  icon_url: string | null
  /**
   * The extension instance contributing this agent (`acme.board`, or
   * `dev:acme.board` for a development link); absent for every other agent.
   * Such an agent's `distribution_type` is `"extension"`.
   */
  extension?: InstanceId
}

/** Parsed sandbox / approval keys from ~/.codex/config.toml. Serialized
 * snake_case to match AcpAgentInfo.
 *
 * These only matter for turns codex starts SERVER-side — `/goal`, `/review`,
 * `/compact` — because codex-acp attaches its own policy to every ordinary
 * turn from the composer's mode preset. Without them a user on
 * "Agent (full access)" still gets a workspace-write sandbox inside /goal. */
export interface CodexSandboxSettings {
  /** on-request | never, or the retired `untrusted` (read so the panel can say
   * it has to go: codex refuses to load a config carrying it; never written).
   * The legacy `on-failure` spelling is a serde alias of on-request upstream
   * and is normalized on read. Null when absent or when the granular table
   * form is in use. */
  approval_policy: string | null
  /** approval_policy = { granular = { … } } — mutually exclusive with the
   * string form (the upstream enum is externally tagged). */
  granular: CodexGranularApproval | null
  /** read-only | workspace-write | danger-full-access. Null = absent, in which
   * case codex falls back to workspace-write for any directory with a
   * [projects] trust decision (read-only otherwise). */
  sandbox_mode: string | null
  /** [sandbox_workspace_write] — only consulted when the effective mode is
   * workspace-write. */
  workspace_write: CodexWorkspaceWrite
  /** default_permissions is set, so codex resolves permissions through the
   * profile pipeline and IGNORES sandbox_mode entirely. */
  shadowed_by_default_permissions: boolean
  /** A [permissions] profile table exists (a hard startup error upstream when
   * default_permissions is absent). */
  has_permissions_table: boolean
}

/** GranularApprovalConfig upstream. snake_case in BOTH directions (unlike the
 * camelCase parent payload) so one shape serves read and write. All five keys
 * are always written together: sandbox_approval / rules / mcp_elicitations have
 * no upstream default, so a partial table makes codex refuse to load. */
export interface CodexGranularApproval {
  sandbox_approval: boolean
  rules: boolean
  skill_approval: boolean
  request_permissions: boolean
  mcp_elicitations: boolean
}

/** [sandbox_workspace_write]. Every field defaults to false/empty upstream, so
 * codeg writes only the non-default ones. */
export interface CodexWorkspaceWrite {
  /** Extra writable folders. MUST be absolute: codex does not reject a
   * relative entry, it resolves it against CODEX_HOME (so "rel/dir" silently
   * becomes ~/.codex/rel/dir). */
  writable_roots: string[]
  network_access: boolean
  exclude_tmpdir_env_var: boolean
  exclude_slash_tmp: boolean
}

/** Structured-control values the Codex settings panel sends on save, merged
 * format-preservingly onto ~/.codex/config.toml server-side. camelCase on the
 * wire except the nested `granular` object.
 *
 * This is a per-field PATCH, not a snapshot: an ABSENT field leaves its key
 * exactly as the merge base has it. The panel sends the raw config.toml text
 * alongside this patch and the patch is applied last, so carrying the whole
 * group would silently revert any of these keys the user had hand-edited in the
 * raw editor — a surface the panel never parses back into its controls.
 *
 * `approvalPolicy` and `granular` move as a pair (upstream they are one
 * externally tagged key): both absent leaves it, both `null` removes it,
 * exactly one non-null writes that form. For the workspace-write fields, absent
 * leaves the key and `false`/`[]` removes it (identical to codex's defaults). */
export interface CodexSandboxStructuredConfig {
  approvalPolicy?: string | null
  granular?: CodexGranularApproval | null
  sandboxMode?: string | null
  writableRoots?: string[]
  networkAccess?: boolean
  excludeTmpdirEnvVar?: boolean
  excludeSlashTmp?: boolean
}

/** Parsed keys from ~/.grok/config.toml. `null` means the key is absent.
 * Serialized snake_case to match AcpAgentInfo. The stock per-session model is
 * NOT here — it's chosen from the composer. But a codeg-managed custom (BYO
 * endpoint) model IS: it's the `[model.<id>]` block whose id equals
 * [models].default, read back through the custom_* fields. */
export interface GrokSettings {
  default_reasoning_effort: string | null
  permission_mode: string | null
  /** The codeg-managed custom model id ([model.<id>] == [models].default). */
  custom_model_id: string | null
  /** [model.<id>].base_url — null ⇒ Grok's official xAI endpoint. */
  custom_base_url: string | null
  /** [model.<id>].api_key — inline key scoped to the custom endpoint. */
  custom_api_key: string | null
  /** [model.<id>].api_backend — chat_completions | responses | messages. */
  custom_api_backend: string | null
  /** [model.<id>].context_window — context size in tokens. */
  custom_context_window: number | null
  /** [model.<id>].reasoning_efforts — the levels the custom model declares,
   * each the lowercased `value` Grok sends to the provider, in file order.
   * Empty when absent: Grok then only has its own model catalog's levels for
   * this id (never the custom base_url's model list). */
  custom_reasoning_efforts: string[]
  /** The endpoint's other models codeg added beside the managed one: the
   * [model.<id>] tables on codeg's [model_providers.codeg]. */
  custom_extra_models?: string[]
  /** [session].auto_compact_threshold_percent — 0–100 (Grok default 85). */
  auto_compact_threshold_percent: number | null
}

/** Structured-control values the Grok settings panel sends on save. Each
 * non-null value sets its config.toml key; each null removes it. camelCase on
 * the wire to match the request body. A non-empty customModelId writes (or
 * renames to) [model.<id>] + [models].default; empty/null removes the managed
 * block. Within an active model, an empty sub-field omits its key. */
export interface GrokStructuredConfig {
  defaultReasoningEffort: string | null
  permissionMode: string | null
  customModelId: string | null
  customBaseUrl: string | null
  customApiKey: string | null
  customApiBackend: string | null
  customContextWindow: number | null
  /** The custom model's reasoning_efforts levels. Unlike the fields above,
   * null leaves the key as it is (the panel sends levels only once its chips
   * moved, so a list typed into the raw editor survives); an empty list
   * removes it. */
  customReasoningEfforts: string[] | null
  /** The endpoint's other models to offer beside the managed one; null keeps
   * the ones codeg added, a list makes them exactly those. */
  customExtraModels?: string[] | null
  autoCompactThresholdPercent: number | null
}

/** Parsed keys from ~/.cursor/cli-config.json (shared with the Cursor CLI's
 * own /config UI). Only the codeg-managed subset is projected; everything
 * else is preserved verbatim on write. */
export interface CursorSettings {
  /** sandbox.mode — "enabled" | "disabled". */
  sandbox_mode: string | null
  /** permissions.allow rules, e.g. Shell(ls). */
  permissions_allow: string[]
  /** permissions.deny rules. */
  permissions_deny: string[]
}

/** Structured-control values the Cursor settings panel sends on save. Null
 * fields leave the key untouched; non-null fields replace it (lists
 * wholesale; an empty-string scalar removes the key). camelCase on the wire
 * to match the request body. */
export interface CursorStructuredConfig {
  sandboxMode?: string | null
  permissionsAllow?: string[] | null
  permissionsDeny?: string[] | null
}

/** Result of probing `cursor-agent status --format json` (auth card). */
export interface CursorAuthStatus {
  installed: boolean
  is_authenticated: boolean
  raw_status: string | null
  email: string | null
  membership: string | null
  error: string | null
  /** Absolute path to the cursor-agent binary codeg would launch; the panel
   * builds a copy-pasteable `"<binary_path>" login` command from it (the
   * managed binary isn't on PATH). Null when not installed. */
  binary_path?: string | null
  /** Whether the stored login actually worked against Cursor's backend, as
   * opposed to merely existing on disk. `is_authenticated` only means "both
   * tokens are present" — the CLI never checks the access token's expiry there,
   * while the ACP path does and has no refresh-token grant to recover with. So
   * `false` here is the state where the card would otherwise show a green
   * "signed in" next to sessions that all fail with `Authentication required`.
   * Null when there is no login to verify. */
  credential_verified?: boolean | null
}

/** One `cursor-agent models` entry: `<id> - <label> [(default)]`. The picker
 * shows `label` (falling back to `id`) and passes `id` to the CLI as --model. */
export interface CursorModelInfo {
  id: string
  label: string
  is_default: boolean
}

/** Result of `cursor-agent models` (model picker). */
export interface CursorModelsResult {
  models: CursorModelInfo[]
  default_model: string | null
  error: string | null
}

/** Result of probing `qoder status -o json` (auth card). A probe that could
 * not run reports `error` with `logged_in: false`; the panel renders that as
 * "could not check", never as "signed out". */
export interface QoderAuthStatus {
  installed: boolean
  logged_in: boolean
  username: string | null
  email: string | null
  /** Account tier, e.g. `personal_standard`. */
  user_type: string | null
  /** Version the probed binary reports — the one that would actually launch,
   * not necessarily the version codeg's registry pins. */
  version: string | null
  allow_byok: boolean | null
  error: string | null
  /** Absolute path to the qoder binary codeg would launch; the panel builds a
   * copy-pasteable `"<binary_path>" login` command from it. */
  binary_path?: string | null
}

// The newest upstream release of an agent, newer than codeg's pinned version,
// returned by acp_fetch_agent_latest_release. Unreviewed by codeg; `version` is
// already in the form Custom install accepts.
export interface AgentLatestRelease {
  version: string
}

// Lightweight agent status returned by acp_get_agent_status
export interface AcpAgentStatus {
  agent_type: AgentType
  available: boolean
  enabled: boolean
  installed_version: string | null
  /** See AcpAgentInfo.is_acp_adapter. */
  is_acp_adapter: boolean
}

// Environment diagnostics (returned by acp_env_diagnostics). Mirrors the Rust
// AgentDiagnosticsReport in src-tauri/src/acp/types.rs (snake_case response DTO).
export type DiagLevel = "ok" | "warn" | "fail" | "info"

export interface DiagCheck {
  label: string
  value: string
  status: DiagLevel
  hint: string | null
}

export interface DiagSection {
  title: string
  checks: DiagCheck[]
}

export interface DiagnosticsVerdict {
  level: DiagLevel
  // Stable id localized via DiagnosticsSettings.verdict.<code>.
  code: string
  // Pre-formatted English sentence; used only in plain_text (copy blob).
  summary: string
}

export interface AgentDiagnosticsReport {
  generated_at: string
  agent_type: AgentType | null
  verdict: DiagnosticsVerdict
  sections: DiagSection[]
  // Backend-rendered text for the "copy all" button.
  plain_text: string
}

export type AgentSkillScope = "global" | "project"
export type AgentSkillLayout = "markdown_file" | "skill_directory"

export interface AgentSkillLocation {
  scope: AgentSkillScope
  path: string
  exists: boolean
}

export interface AgentSkillItem {
  id: string
  name: string
  scope: AgentSkillScope
  layout: AgentSkillLayout
  path: string
  description: string | null
  read_only: boolean
  /** Where the entry's link points; `null` for a real folder or file. Absent
   *  from a backend older than the skills engine. */
  link_target?: string | null
  /**
   * Whose skill it is: Codeg's, linked from one of its packs, from a Harness
   * install or from a Custom skill (`pack`, `harness`, `custom` — read only in
   * place), the agent's own (`agent`), a link outside Codeg's store
   * (`linked_elsewhere`), or a dangling link (`broken`, listed only when asked
   * for). Absent from an older backend.
   */
  owner?: string
  /** `owner: "pack"`: which pack. */
  pack?: string | null
  /** A copy Codeg made where no link could be made. */
  codeg_copy?: boolean
  /** A Harness plugin's member skill (`owner: "harness"`): the plugin's
   *  install name. It is managed with the plugin, as a whole. */
  plugin?: string | null
}

export interface AgentSkillsListResult {
  supported: boolean
  message: string | null
  locations: AgentSkillLocation[]
  skills: AgentSkillItem[]
}

export interface AgentSkillContent {
  skill: AgentSkillItem
  content: string
}

/**
 * Built-in expert skills, sourced from obra/superpowers v7.0.2 and bundled into
 * the codeg binary. Experts live in a central store at `~/.codeg/skills/`
 * and are linked into agent skill directories on demand.
 */
export interface ExpertMetadata {
  id: string
  category: string
  icon: string | null
  sort_order: number
  display_name: Record<string, string>
  description: Record<string, string>
  bundled_hash: string
}

export interface ExpertListItem {
  metadata: ExpertMetadata
  installed_centrally: boolean
  user_modified: boolean
  central_path: string
  /** A skill of another origin holds this expert's id in the store: the pack
   *  leaves it alone. Absent from an older backend. */
  name_taken?: boolean
}

export type ExpertLinkState =
  | "not_linked"
  | "linked_to_codeg"
  | "linked_elsewhere"
  | "blocked_by_real_directory"
  | "broken"

export interface ExpertInstallStatus {
  expertId: string
  agentType: AgentType
  state: ExpertLinkState
  linkPath: string
  targetPath: string | null
  expectedTargetPath: string
  copyMode: boolean
}

/** A single enable/disable request for one (skill, agent) pair. For office
 *  tools, `expertId` carries the office skill id. */
export interface LinkOp {
  expertId: string
  agentType: AgentType
  enable: boolean
}

/** Per-op outcome of a batch apply. A failed op never aborts the rest. */
export interface LinkOpResult {
  expertId: string
  agentType: AgentType
  ok: boolean
  /** Present on a successful enable; null for disables and failures. */
  status: ExpertInstallStatus | null
  error: string | null
  /** A failure's stable code (`acknowledgement_required`, `name_taken`, …).
   *  Absent from an older backend. */
  code?: string | null
}

/**
 * A user-authored "custom" skill. The fourth skill pack: unlike the bundled
 * experts/science/office packs, these are created/edited/imported/deleted by
 * the user, but live in the SAME central store (`~/.codeg/skills/<id>/`) and
 * reuse the experts link primitives. A skill is "custom" iff its central-store
 * directory id is not claimed by any bundled pack. Link statuses reuse
 * `ExpertInstallStatus`/`LinkOp`/`LinkOpResult` (the `expertId` field carries
 * the custom skill id).
 */
export interface CustomSkillItem {
  id: string
  /** Frontmatter `name:` if present, else the id. */
  name: string
  /** Best-effort one-line description from the SKILL.md frontmatter. */
  description: string | null
  central_path: string
}

/** Per-skill outcome of a batch delete (delete is skill-scoped, not per-agent). */
export interface CustomDeleteResult {
  id: string
  ok: boolean
  error: string | null
  /** A failure's stable code. Absent from an older backend. */
  code?: string | null
}

/**
 * Per-skill outcome of importing an agent's own skills into the central store.
 * `skipped` means the skill is already in the shared store (a linked built-in
 * skill or one imported earlier) — an idempotent no-op, not a failure.
 */
export interface CustomImportResult {
  id: string
  name: string
  ok: boolean
  skipped: boolean
  error: string | null
  /** A failure's stable code. Absent from an older backend. */
  code?: string | null
}

/**
 * Built-in scientific-research skills, curated from
 * K-Dense-AI/scientific-agent-skills and bundled into the codeg binary. They
 * share the central store (`~/.codeg/skills/`) and link primitives with
 * experts; link statuses reuse `ExpertInstallStatus`/`LinkOp`/`LinkOpResult`
 * (the `expertId` field carries the science skill id).
 */
export interface ScienceMetadata {
  id: string
  category: string
  icon: string | null
  sort_order: number
  /** Primary workflow requires an external API key. */
  needs_key: boolean
  /** Ships scripts that may need a Python/uv environment. */
  needs_env: boolean
  display_name: Record<string, string>
  description: Record<string, string>
  bundled_hash: string
}

export interface ScienceListItem {
  metadata: ScienceMetadata
  installed_centrally: boolean
  user_modified: boolean
  central_path: string
  /** A skill of another origin holds this skill's id in the store. */
  name_taken?: boolean
}

export interface OfficecliInfo {
  installed: boolean
  version: string | null
  path: string | null
  // Set when the binary file is present (`installed = true`) but running it
  // failed — e.g. a missing system library (libicu) on a slim Linux server.
  // Carries an actionable diagnostic; null when officecli runs fine.
  runtimeError: string | null
}

export interface OfficecliSkill {
  id: string
  category: string
  icon: string
  sortOrder: number
  displayName: Record<string, string>
  description: Record<string, string>
  installedCentrally: boolean
  /** A skill of the user's holds this id in the store: Sync leaves it alone.
   *  Absent from an older backend. */
  nameTaken?: boolean
}

export interface SkillSyncReport {
  synced: number
  errors: string[]
  /** The same problems with their codes (`name_taken`, `command_failed`, …).
   *  Absent from an older backend. */
  issues?: { code: string; path?: string; detail?: string }[]
}

export interface SystemProxySettings {
  enabled: boolean
  proxy_url: string | null
  // Hosts that bypass the proxy, comma-separated. Optional because a server
  // that predates the setting (a remote workspace) never sends it.
  no_proxy?: string | null
}

export type AppLocale =
  | "en"
  | "zh_cn"
  | "zh_tw"
  | "ja"
  | "ko"
  | "es"
  | "de"
  | "fr"
  | "pt"
  | "ar"
export type LanguageMode = "system" | "manual"

export interface SystemLanguageSettings {
  mode: LanguageMode
  language: AppLocale
}

export interface SystemTerminalSettings {
  default_shell: string | null
  /**
   * Force ANSI color out of agent-run commands (`CLICOLOR=1`,
   * `CLICOLOR_FORCE=1`, `FORCE_COLOR=1` and `TERM=xterm-256color` on the agent
   * process) so their output renders colored in the transcript's terminal card.
   * Off by default: those are inherited by every command the agent runs, the
   * force flags outrank `NO_COLOR`, and so they break machine parsing of things
   * like `gh … --json`.
   */
  colorize_command_output: boolean
}

export interface TerminalShellOption {
  id: string
  label_key: string
  value: string | null
  exists: boolean
  accepts_custom_path: boolean
}

export interface AvailableTerminalShells {
  options: TerminalShellOption[]
  resolved_shell: string
}

export interface SystemRenderingSettings {
  disable_hardware_acceleration: boolean
}

/** "Launch at login". The OS registration is the source of truth, so an update
 * returns the state the system actually settled on — which can differ from what
 * was requested (e.g. Windows Task Manager vetoing the Run entry). */
export interface SystemAutostartSettings {
  enabled: boolean
}

/**
 * What the main window's close button does.
 *
 * `ask` is the shipped default and exists for discoverability: codeg has always
 * hidden to tray, and a user who believes the app exited never goes looking for
 * a preference. The first close offers the choice, then pins itself to one of
 * the other two.
 */
export type CloseWindowBehavior = "ask" | "minimize" | "exit"

/**
 * What the settings UI reads: the stored preference plus a live platform
 * capability, same shape of pairing as {@link LogSettingsView}. `tray_available`
 * is never persisted — where the tray is unusable (Linux without one, failed
 * tray install) hiding the window would strand the workspace, so the close
 * button force-exits and the preference cannot apply; the UI disables the
 * control and says so.
 *
 * Named for the Rust `SystemCloseBehaviorSettingsView` it mirrors: the Rust
 * `SystemCloseBehaviorSettings` is the stored row alone and has no
 * `tray_available`.
 */
export interface SystemCloseBehaviorSettingsView {
  behavior: CloseWindowBehavior
  tray_available: boolean
}

/**
 * `ask` — offer both actions plus "remember my choice".
 * `confirm_terminals` — the action is already pinned to exit; confirm the loss
 * of `running_terminals` live terminals.
 */
export interface CloseRequestPayload {
  mode: "ask" | "confirm_terminals"
  running_terminals: number
}

// --- Logging ---

export type LogLevel = "off" | "error" | "warn" | "info" | "debug" | "trace"

/** A per-target level override, e.g. `codeg_lib::acp` at `debug` while the
 * global level stays `info`. `target` is a tracing target (a Rust module path). */
export interface TargetDirective {
  target: string
  level: LogLevel
}

export interface LogSettings {
  level: LogLevel
  /** Omitted by the backend when empty; treat `undefined` as `[]`. */
  targets?: TargetDirective[]
}

/** What the Logs settings UI reads: the persisted level + per-target overrides,
 * plus whether an env var (CODEG_LOG/RUST_LOG) currently locks the controls
 * (env owns the live level). */
export interface LogSettingsView {
  level: LogLevel
  targets: TargetDirective[]
  env_locked: boolean
}

/** One enclosing span in an event's scope: its name + recorded fields. Ordered
 * root→leaf in `LogRecord.spans`. */
export interface SpanInfo {
  name: string
  fields: Record<string, string>
}

/** One captured log event. `level` is tracing's uppercase string
 * ("ERROR".."TRACE"); `target` is the emitting module path. `fields` holds the
 * event's own key-value fields and `spans` the enclosing span chain; both are
 * empty for plain-message logs. */
export interface LogRecord {
  seq: number
  timestamp_ms: number
  level: string
  target: string
  message: string
  fields: Record<string, string>
  spans: SpanInfo[]
}

export interface LogFileInfo {
  name: string
  size_bytes: number
  modified_ms: number
}

// --- Version Control ---

export interface GitCredentials {
  username: string
  password: string
}

export interface GitDetectResult {
  installed: boolean
  version: string | null
  path: string | null
}

export interface PackageManagerInfo {
  name: string
  installed: boolean
  version: string | null
}

/** Per-agent install status of the HyperFrames agent skills. */
export interface HyperframesSkillAgent {
  agent: string
  installed: boolean
}

export interface GitSettings {
  custom_path: string | null
}

/** A stored forge credential. Despite the name (kept for the wire format),
 *  this is any host's account — GitHub, GitLab, or a plain git remote. */
export interface GitHubAccount {
  id: string
  server_url: string
  username: string
  scopes: string[]
  avatar_url: string | null
  is_default: boolean
  created_at: string
  /** Which forge the token is for. Absent on accounts stored before GitLab
   *  support (and on plain git credentials), where it keeps meaning "a
   *  credential for this host, whichever forge lives there". */
  provider?: ForgeProviderId | null
}

/** Mirrors `forge::ForgeProvider`. `"gitea"` covers Forgejo too — it is a
 *  Gitea fork serving the same `/api/v1`, and one wire value keeps one
 *  instance's accounts and provenance keys from splitting in two. `"cnb"` is
 *  Tencent's CNB (cnb.cool), whose OpenAPI lives on its own host. */
export type ForgeProviderId = "github" | "gitlab" | "gitea" | "cnb"

export interface GitHubAccountsSettings {
  accounts: GitHubAccount[]
}

export interface GitHubTokenValidation {
  success: boolean
  username: string | null
  scopes: string[]
  avatar_url: string | null
  message: string | null
}

export type McpAppType =
  | "claude_code"
  | "codex"
  | "gemini"
  | "open_claw"
  | "open_code"
  | "cline"
  | "hermes"
  | "code_buddy"
  | "kimi_code"
  | "minimax_code"
  | "grok"
  | "cursor"
  | "deepseek"
  | "qoder"
  | "antigravity"
  | "kiro"
  | "zcode"
  | "trae"
  | "command_code"
  | "pi"

export interface LocalMcpServer {
  id: string
  spec: Record<string, unknown>
  apps: McpAppType[]
}

/** One agent whose MCP config the scan could not read. */
export interface LocalMcpSourceWarning {
  app: McpAppType
  message: string
}

/**
 * A local MCP scan: everything codeg could read, plus a warning per source it
 * could not. A single unreadable config degrades to a warning instead of
 * failing the whole scan (issue #632).
 */
export interface LocalMcpScan {
  servers: LocalMcpServer[]
  warnings: LocalMcpSourceWarning[]
}

export interface McpMarketplaceProvider {
  id: string
  name: string
  description: string
}

export interface McpMarketplaceItem {
  provider_id: string
  server_id: string
  name: string
  description: string
  homepage: string | null
  remote: boolean
  verified: boolean
  icon_url: string | null
  latest_version: string | null
  protocols: string[]
  owner: string | null
  namespace: string | null
  downloads: number | null
  score: number | null
  is_deployed: boolean | null
}

export interface McpMarketplaceInstallParameter {
  key: string
  label: string
  description: string | null
  required: boolean
  secret: boolean
  kind: string
  default_value: unknown | null
  placeholder: string | null
  enum_values: string[]
  location: string | null
}

export interface McpMarketplaceInstallOption {
  id: string
  protocol: string
  label: string
  description: string | null
  spec: Record<string, unknown>
  parameters: McpMarketplaceInstallParameter[]
}

export interface McpMarketplaceServerDetail {
  provider_id: string
  server_id: string
  name: string
  description: string
  homepage: string | null
  remote: boolean
  verified: boolean
  icon_url: string | null
  latest_version: string | null
  protocols: string[]
  owner: string | null
  namespace: string | null
  downloads: number | null
  score: number | null
  is_deployed: boolean | null
  default_option_id: string | null
  install_options: McpMarketplaceInstallOption[]
  spec: Record<string, unknown>
}

export interface FolderCommand {
  id: number
  folder_id: number
  name: string
  command: string
  sort_order: number
  /** Run by the desktop app on its own machine, detached, instead of in a
   *  terminal on the folder's host. Absent from older servers' rows (then
   *  treated as `false`). */
  run_local?: boolean
  created_at: string
  updated_at: string
}

export interface QuickMessage {
  id: number
  title: string
  content: string
  sort_order: number
  created_at: string
  updated_at: string
}

export interface GitStatusEntry {
  status: string
  file: string
}

/**
 * A file's raw bytes at a git ref (mirrors Rust `GitBlobBase64`). The binary
 * counterpart of `gitShowFile`, which refuses anything with a NUL byte — image
 * diffs read their "before" side through this.
 */
export interface GitBlobBase64 {
  /** False when the path does not exist at that ref: an added or deleted file. */
  exists: boolean
  /** True when the *revision* is what did not resolve, rather than the path in
   *  it — only the caller knows whether that is expected (the parent of a root
   *  commit) or a failure (a branch that stopped resolving). */
  ref_missing: boolean
  /** Base64 of the blob; empty when `exists` is false or `too_large` is true. */
  data: string
  /** Size git records for the blob, reported even when the bytes were skipped. */
  byte_size: number
  too_large: boolean
}

export type GitResetMode = "soft" | "mixed" | "hard" | "keep"

export interface GitBranchList {
  local: string[]
  remote: string[]
  /** Branches checked out in some *other* worktree than the queried path. */
  worktree_branches: string[]
  /**
   * The branch checked out in the repo's main working tree, when that is not the
   * queried path itself. It appears in `worktree_branches` like any other — but
   * its checkout is the repo, so it can neither be deleted nor removed.
   */
  main_worktree_branch: string | null
}

/**
 * State of a working tree's HEAD (mirrors Rust `GitHeadInfo`). Distinguishes a
 * non-repo, a detached HEAD, and being on a branch — the branch-only
 * `getGitBranch` contract collapsed the last two into `null`, hiding git
 * operations for detached repos (issue #279).
 */
export interface GitHeadInfo {
  is_repo: boolean
  /** Branch name when on a branch (incl. unborn); null when detached or non-repo. */
  branch: string | null
  detached: boolean
  /** Short commit hash, present when detached. */
  short_sha: string | null
}

/**
 * Where a branch is checked out, resolved against registered folders (mirrors
 * Rust `WorktreeResolution`). `path` is the canonical worktree/main-tree path
 * hosting the branch, or null when it is not checked out in any worktree.
 * `folder_id` is the registered folder owning that path, or null for an
 * external/unregistered worktree. Drives the branch selector's navigate-vs-
 * checkout decision.
 */
export interface WorktreeResolution {
  path: string | null
  folder_id: number | null
}

/**
 * What removing a worktree actually did (mirrors Rust `GitWorktreeRemoval`).
 * `worktree_path` is null when the branch had no worktree left to remove — what
 * a retry after a partially applied removal sees. `folder_id` is the workspace
 * folder dropped along with the directory (only the "…and branch" variant drops
 * one), and `reparented` counts the conversations it moved to the repo folder.
 */
export interface GitWorktreeRemoval {
  worktree_path: string | null
  branch_deleted: boolean
  folder_id: number | null
  reparented: number
}

export interface GitConflictInfo {
  has_conflicts: boolean
  conflicted_files: string[]
  operation: string
  upstream_commit?: string | null
}

export interface GitPullResult {
  updated_files: number
  conflict?: GitConflictInfo | null
}

export interface GitPushResult {
  pushed_commits: number
  upstream_set: boolean
}

export interface GitPushInfo {
  branch: string
  remotes: GitRemote[]
  tracking_remote: string | null
}

export interface GitMergeResult {
  merged_commits: number
  conflict?: GitConflictInfo | null
}

export interface GitRebaseResult {
  message: string
  conflict?: GitConflictInfo | null
}

export interface GitConflictFileVersions {
  base: string
  ours: string
  theirs: string
  merged: string
}

export interface GitCommitResult {
  committed_files: number
}

/** How the commit message generator runs (`commit_message` on the backend).
 *  With no agent it follows the active session, then the folder's default. */
/** How commit messages are written: globally, or for one project folder,
 *  whose own settings replace the global ones whole. */
export interface CommitMessageSettings {
  /** The agent that writes them with every option it offers picked — an
   *  assistant's kind of selection. `null` follows the active session. */
  agent: AssistantAgentConfig | null
  /** Standing instructions, e.g. "write in Chinese". */
  instructions: string
  /** Commit as soon as the message is written. */
  auto_commit: boolean
}

export interface GeneratedCommitMessage {
  message: string
  agent_type: AgentType
  /** The settings the run used want the message committed right away. */
  auto_commit: boolean
}

/** How a task's pull request title and description are written
 *  (`work_task::pr_text` on the backend): globally, or for one project
 *  folder, whose own settings replace the global ones whole. */
export interface PrTextSettings {
  /** The agent that writes them, with every option it offers picked. `null`
   *  follows the agent the task ran with. */
  agent: AssistantAgentConfig | null
  /** Standing instructions, e.g. "write in Chinese". */
  instructions: string
  /** Read the latest comments of the issues the task came from. */
  include_issue_comments: boolean
  /** Write one as a delivery dialog opens with an empty description. */
  auto_generate: boolean
}

/** Something the generation's context could not include in full. */
export type PrTextNote =
  | "commentsUnavailable"
  | "diffTrimmed"
  | "contextTrimmed"

export interface GeneratedPrText {
  title: string
  body: string
  agent_type: AgentType
  notes: PrTextNote[]
}

export interface GitRemote {
  name: string
  url: string
}

export interface GitStashEntry {
  index: number
  message: string
  branch: string
  date: string
  ref_name: string
}

export type FileTreeNode =
  | { kind: "file"; name: string; path: string }
  | {
      kind: "dir"
      name: string
      path: string
      children: FileTreeNode[]
      /**
       * The directory is a symlink on disk. Omitted (rather than `false`) for
       * ordinary directories to keep the broadcast tree snapshot small. The
       * backend does not descend through links, so `children` arrives empty
       * and the panel lazy-loads it on expand.
       */
      symlink?: boolean
    }

/** Flat gitignore-aware workspace entry returned by `list_workspace_files`. */
export interface WorkspaceFileEntry {
  name: string
  /** Path relative to the workspace root, always forward-slashed. */
  path: string
  kind: "file" | "dir"
}

/**
 * A directory the user symlinked into a workspace folder, turning one root into
 * a multi-folder workspace. `name` is the subdirectory the link occupies inside
 * the root; `targetPath` is the real directory it points at.
 */
export interface FolderLinkDetail {
  id: number
  folderId: number
  name: string
  targetPath: string
  status: FolderLinkStatus
}

/**
 * Live state of a link, recomputed from disk on every list.
 * - `ok` — the symlink is there and resolves to `targetPath`
 * - `missing` — nothing at `<root>/<name>` any more
 * - `conflicted` — a real directory (or a link elsewhere) took the name
 * - `broken` — the link is there but its target no longer resolves
 */
export type FolderLinkStatus = "ok" | "missing" | "conflicted" | "broken"

/** Why a picked directory cannot be linked. */
export type FolderLinkRejection =
  | "not_found"
  | "not_a_directory"
  | "same_as_root"
  | "ancestor_of_root"
  | "inside_root"
  | "already_linked"
  | "name_unavailable"

/**
 * Dry-run result for one picked directory: the name it would get and why it
 * would be skipped. Computed server-side so the dialog reflects what is
 * actually on disk rather than guessing.
 */
export interface FolderLinkPlan {
  targetPath: string
  /** Name derived from the directory, before disambiguation. */
  baseName: string
  /** Name that would be created; empty when `rejection` is set. */
  name: string
  /** True when `name` had to differ from `baseName`. */
  renamed: boolean
  /** The collision was with a real entry already in the root, not another link. */
  collidesWithExistingEntry: boolean
  rejection: FolderLinkRejection | null
  /** Name of the existing link, when `rejection` is `already_linked`. */
  existingLinkName: string | null
}

/** One directory to link, with an optional user-chosen name. */
export interface FolderLinkRequestItem {
  path: string
  name?: string
}

export interface DirectoryEntry {
  name: string
  path: string
  hasChildren: boolean
}

export interface DirectoryItem {
  name: string
  path: string
  isDir: boolean
  hasChildren: boolean
  size: number | null
}

export interface UploadAttachmentResult {
  path: string
  name: string
  size: number
  mimeType: string | null
}

export interface FilePreviewContent {
  path: string
  content: string
}

export interface FileEditContent {
  path: string
  content: string
  etag: string
  mtime_ms: number | null
  readonly: boolean
  line_ending: "lf" | "crlf" | "mixed" | "none"
}

export interface FileSaveResult {
  path: string
  etag: string
  mtime_ms: number | null
  readonly: boolean
  line_ending: "lf" | "crlf" | "mixed" | "none"
}

export interface WorkspaceGitEntry {
  path: string
  status: string
  additions: number
  deletions: number
}

export type WorkspaceDelta =
  | { kind: "tree_replace"; nodes: FileTreeNode[] }
  | { kind: "git_replace"; entries: WorkspaceGitEntry[] }
  | { kind: "meta"; reason: string }

export interface WorkspaceDeltaEnvelope {
  seq: number
  kind: "fs_delta" | "git_delta" | "meta" | "resync_hint" | string
  payload: WorkspaceDelta[]
  requires_resync: boolean
  changed_paths?: string[]
}

export interface WorkspaceStateEvent {
  root_path: string
  seq: number
  version: number
  kind: "fs_delta" | "git_delta" | "meta" | "resync_hint" | string
  payload: WorkspaceDelta[]
  requires_resync: boolean
  changed_paths?: string[]
}

export interface WorkspaceSnapshotResponse {
  root_path: string
  seq: number
  version: number
  full: boolean
  tree_snapshot: FileTreeNode[] | null
  git_snapshot: WorkspaceGitEntry[] | null
  deltas: WorkspaceDeltaEnvelope[]
  degraded: boolean
  is_git_repo: boolean
}

export interface GitLogResult {
  entries: GitLogEntry[]
  has_upstream: boolean
}

export interface GitLogEntry {
  hash: string
  full_hash: string
  author: string
  date: string
  message: string
  files: GitLogFileChange[]
  pushed: boolean | null
}

export interface GitLogFileChange {
  path: string
  status: string
  additions: number
  deletions: number
}

// Terminal types
export interface TerminalInfo {
  id: string
  title: string
}

export interface TerminalEvent {
  terminal_id: string
  data: string
  /** Cumulative chunk counter, this chunk included. A viewer that subscribes
   *  before asking for a `TerminalSnapshot` uses it to drop the events the
   *  snapshot already contains (`seq <= snapshot.seq`). Absent on the exit
   *  event, which carries no output. */
  seq?: number
  generation?: string
}

/** Recent output of a live or completed terminal.
 *  When `alive` is false, `exists` distinguishes retained final output
 *  from a missing session. */
export interface TerminalSnapshot {
  /** False after a backend restart or explicit close. Absent on old servers. */
  exists?: boolean
  /** Process exit code when a completed PTY reported one. */
  exit_code?: number | null
  generation?: string | null
  alive: boolean
  data: string
  seq: number
  /** The PTY's size, which `data` was laid out for. Absent on old servers. */
  cols?: number | null
  rows?: number | null
}

export interface TokenBreakdown {
  input: number
  output: number
  cache_input: number
  cache_output: number
}

export interface DailyTokenStats {
  date: string
  breakdown: TokenBreakdown
  total: number
}

// Preflight check types
export type FixActionKind =
  | "open_url"
  | "redownload_binary"
  | "retry_connection"
  | "open_agents_settings"
  | "manage_opencode_plugins"
  | "install_uv"

export interface FixAction {
  label: string
  kind: FixActionKind
  payload: string
}

export type CheckStatus = "pass" | "fail" | "warn"

export interface CheckItem {
  check_id: string
  label: string
  status: CheckStatus
  message: string
  fixes: FixAction[]
}

/**
 * Structured explainer data for agents whose codeg entry is a third-party ACP
 * adapter rather than the vendor's own CLI (Claude Code, Codex). The backend
 * ships only facts — the wording lives in i18n, the same way buildVersionCheck
 * owns the version card's copy.
 */
export interface AdapterInfo {
  /** npm spec codeg installs, e.g. "@agentclientprotocol/codex-acp@1.3.0". */
  adapter_package: string
  /** Command the launch gate resolves, e.g. "codex-acp". */
  adapter_cmd: string
  adapter_installed: boolean
  /** The vendor CLI, e.g. "codex". */
  native_cmd: string
  /** Display name for the vendor CLI, e.g. "Codex CLI". */
  native_label: string
  /** Where the vendor CLI was found; required runtimes use this installation. */
  native_path: string | null
  native_required?: boolean
  /** Config dir both read, so installing the adapter needs no second login. */
  shared_config_dir: string
  docs_url: string
}

export interface PreflightResult {
  agent_type: AgentType
  agent_name: string
  passed: boolean
  checks: CheckItem[]
  /** Null unless this agent is an ACP adapter. Never affects `passed`. */
  adapter: AdapterInfo | null
}

// ─── OpenCode Plugins ───

/**
 * What an OpenCode plugin entry names: an npm or git package (OpenCode
 * installs it itself when a session starts), a local plugin directory, or a
 * directive (`-name` turns a plugin off; `*`, `name.*` and `opencode.*` select
 * built-in plugins).
 */
export type OpencodePluginKind = "package" | "path" | "directive"

/** What is at the directory a local plugin entry resolves to. */
export type OpencodePluginPathState = "directory" | "missing" | "not_directory"

export interface OpencodePluginEntry {
  /** As declared: the string, or the `package` of an object or 1.x pair. */
  spec: string
  kind: OpencodePluginKind
  /** Declared under OpenCode 1's `plugin` key rather than `plugins`. */
  legacy: boolean
  has_options: boolean
  /** For a local plugin: the directory OpenCode 2 loads. */
  resolved_path: string | null
  path_state: OpencodePluginPathState | null
}

export interface OpencodePluginList {
  config_path: string
  /** In the order OpenCode applies them: 1.x `plugin` entries first. */
  plugins: OpencodePluginEntry[]
}

// ─── OpenCode Provider Catalog (models.dev) ───

/** A model entry under a catalog provider, normalized from models.dev. */
export interface OpenCodeCatalogModel {
  id: string
  name: string
  reasoning: boolean
  tool_call: boolean
  context: number | null
  cost_in: number | null
  cost_out: number | null
  cost_cache_read: number | null
  cost_cache_write: number | null
}

/**
 * One provider from the models.dev catalog (the same registry OpenCode reads).
 * `auth_kind` is `"oauth"` for providers OpenCode signs into via a browser flow
 * (ChatGPT, GitHub Copilot, GitLab Duo), `"api"` otherwise.
 */
export interface OpenCodeCatalogProvider {
  id: string
  name: string
  npm: string | null
  env: string[]
  doc: string | null
  auth_kind: "api" | "oauth"
  models: OpenCodeCatalogModel[]
}

export type AgentInstallEventKind = "started" | "log" | "completed" | "failed"

export interface AgentInstallEvent {
  task_id: string
  kind: AgentInstallEventKind
  payload: string
}

export type OfficecliInstallEventKind =
  | "started"
  | "log"
  | "completed"
  | "failed"

export interface OfficecliInstallEvent {
  task_id: string
  kind: OfficecliInstallEventKind
  payload: string
}

// ─── Chat Channels ───

export type ChannelType = "lark" | "telegram" | "weixin"

/** One configured event-notification webhook sink. */
export interface WebhookConfig {
  url: string
  enabled: boolean
}

export type ChannelConnectionStatus =
  | "connected"
  | "connecting"
  | "disconnected"
  | "error"

export interface ChatChannelInfo {
  id: number
  name: string
  channel_type: ChannelType
  enabled: boolean
  config_json: string
  event_filter_json: string | null
  daily_report_enabled: boolean
  daily_report_time: string | null
  created_at: string
  updated_at: string
}

export interface ChannelStatusInfo {
  channel_id: number
  name: string
  channel_type: ChannelType
  status: ChannelConnectionStatus
}

export interface ChatChannelMessageLog {
  id: number
  channel_id: number
  direction: "outbound" | "inbound"
  message_type: string
  content_preview: string
  status: "sent" | "failed"
  error_detail: string | null
  created_at: string
}

/** The wire format a provider endpoint speaks (Rust `ProviderProtocol`). */
export type ProviderProtocol =
  | "anthropic_messages"
  | "openai_chat"
  | "openai_responses"
  | "gemini"

export const PROVIDER_PROTOCOLS: readonly ProviderProtocol[] = [
  "anthropic_messages",
  "openai_chat",
  "openai_responses",
  "gemini",
]

/** One format a provider serves, at its base URL. */
export interface ProviderEndpoint {
  protocol: ProviderProtocol
  baseUrl: string
}

/** A model a provider serves: a suggestion for the agents bound to it. */
export interface ProviderModelEntry {
  id: string
  name?: string
  contextWindow?: number
}

export interface ProviderBoundAgent {
  agentType: AgentType
  protocol: ProviderProtocol | null
}

export interface ModelProviderInfo {
  id: number
  name: string
  api_key: string
  api_key_masked: string
  /** One base URL per format the provider serves. */
  endpoints: ProviderEndpoint[]
  models: ProviderModelEntry[]
  preset_id: string | null
  /** The agents bound to it, and the format each talks it in. */
  bound_agents: ProviderBoundAgent[]
  created_at: string
  updated_at: string
}

/** Result of `updateModelProvider` (mirror of Rust `UpdateModelProviderResult`):
 *  the updated provider plus how many running sessions the credential/model
 *  cascade left on stale (launch-time) config — for the settings-side
 *  "N sessions need restart" toast. */
export interface UpdateModelProviderResult {
  provider: ModelProviderInfo
  affectedRunningSessions: number
}

export interface ClaudeProviderModel {
  main?: string
  reasoning?: string
  haiku?: string
  sonnet?: string
  opus?: string
  fable?: string
  /** ANTHROPIC_CUSTOM_MODEL_OPTION — id of a custom entry appended to the
   *  in-session /model picker (e.g. a model the gateway serves). */
  customOption?: string
  /** ANTHROPIC_CUSTOM_MODEL_OPTION_NAME — display name for that entry. */
  customOptionName?: string
  /** ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION — description for that entry. */
  customOptionDescription?: string
  /** Extra /model picker rows codeg adds for codeg's own Claude sessions
   *  (src-tauri/src/acp/claude_model_picker.rs). */
  pickerModels?: string[]
}

/** Trimmed ids, each once, in order. */
export function normalizeModelIds(ids: readonly string[]): string[] {
  const seen = new Set<string>()
  const out: string[] = []
  for (const raw of ids) {
    const id = raw.trim()
    if (!id || seen.has(id)) continue
    seen.add(id)
    out.push(id)
  }
  return out
}

export function parseClaudeProviderModel(
  raw: string | null
): ClaudeProviderModel {
  if (!raw) return {}
  try {
    const parsed = JSON.parse(raw)
    if (!parsed || typeof parsed !== "object") return {}
    const out: ClaudeProviderModel = {}
    const keys: Exclude<keyof ClaudeProviderModel, "pickerModels">[] = [
      "main",
      "reasoning",
      "haiku",
      "sonnet",
      "opus",
      "fable",
      "customOption",
      "customOptionName",
      "customOptionDescription",
    ]
    for (const k of keys) {
      const v = (parsed as Record<string, unknown>)[k]
      if (typeof v === "string" && v.trim()) out[k] = v.trim()
    }
    const picker = (parsed as Record<string, unknown>).pickerModels
    if (Array.isArray(picker)) {
      const ids = normalizeModelIds(
        picker.filter((id): id is string => typeof id === "string")
      )
      if (ids.length > 0) out.pickerModels = ids
    }
    return out
  } catch {
    return {}
  }
}

export function serializeClaudeProviderModel(
  obj: ClaudeProviderModel
): string | null {
  const cleaned: ClaudeProviderModel = {}
  if (obj.main?.trim()) cleaned.main = obj.main.trim()
  if (obj.reasoning?.trim()) cleaned.reasoning = obj.reasoning.trim()
  if (obj.haiku?.trim()) cleaned.haiku = obj.haiku.trim()
  if (obj.sonnet?.trim()) cleaned.sonnet = obj.sonnet.trim()
  if (obj.opus?.trim()) cleaned.opus = obj.opus.trim()
  if (obj.fable?.trim()) cleaned.fable = obj.fable.trim()
  if (obj.customOption?.trim()) cleaned.customOption = obj.customOption.trim()
  if (obj.customOptionName?.trim())
    cleaned.customOptionName = obj.customOptionName.trim()
  if (obj.customOptionDescription?.trim())
    cleaned.customOptionDescription = obj.customOptionDescription.trim()
  const picker = normalizeModelIds(obj.pickerModels ?? [])
  if (picker.length > 0) cleaned.pickerModels = picker
  return Object.keys(cleaned).length === 0 ? null : JSON.stringify(cleaned)
}

// ── Codex structured model catalog ──
//
// Codex custom models are stored as a compact list (each entry = a snapshot
// `base` slug + sparse `overrides`) inside the same single `model` string
// column used for Claude. The backend expands each entry into a full codex
// `ModelInfo` (cloning `base` from the bundled snapshot, forcing
// `visibility:"list"` + `supported_in_api:true`) and writes a
// `model_catalog_json` file. See src-tauri/src/acp/codex_model_catalog.rs.

/** A codex `ModelInfo` entry (from `codex debug models`). Friendly fields are
 *  typed; the rest stay opaque for the advanced editor + catalog cloning. */
export interface CodexModelInfo {
  slug: string
  display_name?: string
  description?: string | null
  context_window?: number | null
  max_context_window?: number | null
  visibility?: string
  [key: string]: unknown
}

/** One user-configured **custom** codex model, stored compactly. Heavy
 *  ModelInfo fields are cloned from `base` (a live-catalog slug) at
 *  catalog-generation time; `overrides` holds only fields the user changed. */
export interface CodexCustomEntry {
  slug: string
  displayName?: string
  contextWindow?: number
  base: string
  overrides?: Record<string, unknown>
}

/** The shape a provider's model list came in: codex's own catalog
 *  (`{models:[{slug,…}]}`) or an OpenAI-style id list (`{data:[{id}]}`). */
export type CodexCatalogFormat = "native" | "openai_list"

/** Where the officials come from when they are the provider's — fetched
 *  from `base_url + "/models"` with the key, and published as a snapshot.
 *  Mirrors the Rust `CodexCatalogIntent`. */
export interface CodexCatalogSource {
  /** The list URL; omitted ⇒ derived from the base URL. */
  url?: string
  /** The shape the provider answered with when the list was applied. */
  format?: CodexCatalogFormat
  /** OpenAI list only: the ids the user picked (an allowlist, in order). */
  selected?: string[]
}

/** The compact codex model config stored in a provider's `model` column / the
 *  codex agent's catalog source sidecar. Mirrors the Rust `CodexModelConfig`.
 *  Official models are auto-included from the live catalog (or, with
 *  `catalog`, from the provider's list), so only the user's deviations
 *  (custom additions + removed officials) and the source are persisted. */
export interface CodexModelConfig {
  customs: CodexCustomEntry[]
  excludedOfficials?: string[]
  default?: string
  /** Present ⇒ the officials come from the provider. */
  catalog?: CodexCatalogSource
}

function parseCatalogSource(raw: unknown): CodexCatalogSource | undefined {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined
  const obj = raw as Record<string, unknown>
  const source: CodexCatalogSource = {}
  if (typeof obj.url === "string" && obj.url.trim()) source.url = obj.url.trim()
  if (obj.format === "native" || obj.format === "openai_list")
    source.format = obj.format
  if (Array.isArray(obj.selected)) {
    const selected = uniqueIds(obj.selected)
    if (selected.length) source.selected = selected
  }
  return source
}

/** Trimmed, non-empty, first occurrence kept: the user's order is the
 *  picker's order. */
function uniqueIds(ids: unknown[]): string[] {
  const out: string[] = []
  const seen = new Set<string>()
  for (const id of ids) {
    if (typeof id !== "string") continue
    const trimmed = id.trim()
    if (!trimmed || seen.has(trimmed)) continue
    seen.add(trimmed)
    out.push(trimmed)
  }
  return out
}

/** Recursively sort object keys so serialized `overrides` are byte-stable (the
 *  edit dialog diffs `provider.model !== serialize(state)`). */
function sortJsonValue(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(sortJsonValue)
  if (v && typeof v === "object") {
    const out: Record<string, unknown> = {}
    for (const k of Object.keys(v as Record<string, unknown>).sort()) {
      out[k] = sortJsonValue((v as Record<string, unknown>)[k])
    }
    return out
  }
  return v
}

/** Parse one custom entry (new `customs` shape or legacy `models` shape — they
 *  are structurally identical). Returns null for a slug-less entry. */
function parseCustomEntry(m: unknown): CodexCustomEntry | null {
  if (!m || typeof m !== "object") return null
  const e = m as Record<string, unknown>
  const slug = typeof e.slug === "string" ? e.slug.trim() : ""
  if (!slug) return null
  const entry: CodexCustomEntry = {
    slug,
    base: typeof e.base === "string" && e.base.trim() ? e.base.trim() : slug,
  }
  if (typeof e.displayName === "string" && e.displayName.trim())
    entry.displayName = e.displayName.trim()
  if (typeof e.contextWindow === "number" && Number.isFinite(e.contextWindow))
    entry.contextWindow = e.contextWindow
  if (
    e.overrides &&
    typeof e.overrides === "object" &&
    !Array.isArray(e.overrides) &&
    Object.keys(e.overrides as object).length > 0
  ) {
    entry.overrides = e.overrides as Record<string, unknown>
  }
  return entry
}

function legacyBareSlug(raw: string): CodexModelConfig {
  const slug = raw.trim()
  return slug
    ? { customs: [{ slug, base: slug }], default: slug }
    : { customs: [] }
}

/** Parse the compact codex model config, with migration:
 *  - new shape `{customs,excludedOfficials,default}` → parsed;
 *  - legacy `{models}` → each model migrated to a custom;
 *  - a bare slug string → a single custom (matches the Rust `parse_model_config`
 *    back-compat so pre-existing providers keep working). */
export function parseCodexModelConfig(raw: string | null): CodexModelConfig {
  if (!raw || !raw.trim()) return { customs: [] }
  let parsed: unknown
  try {
    parsed = JSON.parse(raw)
  } catch {
    return legacyBareSlug(raw)
  }
  if (typeof parsed === "string") return legacyBareSlug(parsed)
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    return legacyBareSlug(raw)
  }
  const obj = parsed as Record<string, unknown>
  const rawList = Array.isArray(obj.customs)
    ? obj.customs
    : Array.isArray(obj.models)
      ? obj.models
      : null
  const customs: CodexCustomEntry[] = []
  for (const m of rawList ?? []) {
    const entry = parseCustomEntry(m)
    if (entry) customs.push(entry)
  }
  const result: CodexModelConfig = { customs }
  if (Array.isArray(obj.excludedOfficials)) {
    const excluded = obj.excludedOfficials
      .filter((s): s is string => typeof s === "string" && !!s.trim())
      .map((s) => s.trim())
    if (excluded.length) result.excludedOfficials = excluded
  }
  if (typeof obj.default === "string" && obj.default)
    result.default = obj.default
  const catalog = parseCatalogSource(obj.catalog)
  if (catalog) result.catalog = catalog
  return result
}

/** Serialize the compact codex model config to canonical JSON (fixed key order,
 *  sorted `overrides` + `excludedOfficials`), or `null` when the user has made
 *  no deviations (no customs, no removed officials, codex's own list as the
 *  source). `serialize(parse(x)) === x` for any canonical `x`, so an unedited
 *  form never reports a spurious change. */
export function serializeCodexModelConfig(
  obj: CodexModelConfig
): string | null {
  const customs = (obj.customs ?? [])
    .filter((m) => m.slug && m.slug.trim())
    .map((m) => {
      const entry: Record<string, unknown> = { slug: m.slug.trim() }
      if (m.displayName?.trim()) entry.displayName = m.displayName.trim()
      if (
        typeof m.contextWindow === "number" &&
        Number.isFinite(m.contextWindow)
      )
        entry.contextWindow = m.contextWindow
      entry.base = m.base?.trim() || m.slug.trim()
      if (m.overrides && Object.keys(m.overrides).length > 0)
        entry.overrides = sortJsonValue(m.overrides)
      return entry
    })
  const excluded = Array.from(
    new Set(
      (obj.excludedOfficials ?? [])
        .filter((s) => s && s.trim())
        .map((s) => s.trim())
    )
  ).sort()
  const catalog = obj.catalog ? serializeCatalogSource(obj.catalog) : null
  // No deviations from codex's own catalog → feature off.
  if (customs.length === 0 && excluded.length === 0 && !catalog) return null
  const out: Record<string, unknown> = { customs }
  if (excluded.length) out.excludedOfficials = excluded
  // Preserve the user's `default` verbatim (it may name an official the
  // serializer can't see); the backend validates it against the live catalog at
  // expand time and falls back if it names no listed model.
  if (obj.default && obj.default.trim()) out.default = obj.default.trim()
  if (catalog) out.catalog = catalog
  return JSON.stringify(out)
}

function serializeCatalogSource(
  source: CodexCatalogSource
): Record<string, unknown> {
  const out: Record<string, unknown> = {}
  if (source.url?.trim()) out.url = source.url.trim()
  if (source.format) out.format = source.format
  const selected = uniqueIds(source.selected ?? [])
  if (selected.length) out.selected = selected
  return out
}

// ── Codex: the provider's model list ──
//
// Mirrors `src-tauri/src/commands/codex_catalog.rs` (the commands) and
// `src-tauri/src/acp/codex_catalog_commit` (what is published).

/** A failed fetch or check. `code` is stable and localized as
 *  `CodexModelEditor.catalogSource.codexCatalog.<code>`. */
export interface CodexCatalogError {
  code: string
  message: string
  params?: Record<string, string>
}

/** Where the key for a fetch comes from. A bound provider's list is always
 *  fetched with the provider's key (the backend refuses `codexAuth` then). */
// ─── OpenCode 2 integrations and credentials ───
// Mirrors `acp::opencode_credentials` (src-tauri). OpenCode lists every
// integration it knows (models.dev providers, providers declared in its
// config, OpenCode Console/Go, …) with the methods that connect it and the
// connections it has. Nothing here ever carries a secret.

/** One field an integration's connect method asks for besides the key
 *  (Azure's resource name, a Cloudflare account id, …): OpenCode's form
 *  schema, passed through. */
export interface OpenCodeFormField {
  key: string
  type: string
  title?: string
  description?: string
  required?: boolean
  /** Not asked interactively: OpenCode uses `default` unless answered. */
  hidden?: boolean
  placeholder?: string
  default?: unknown
  options?: Array<{ value: string; label?: string; description?: string }>
}

export interface OpenCodeIntegrationMethod {
  /** "key", "env", "oauth", "external" or "command". */
  type: string
  id?: string
  label?: string
  form?: OpenCodeFormField[]
  /** The environment variables an "env" method reads. */
  names?: string[]
}

export interface OpenCodeConnection {
  /** "credential" (stored by OpenCode) or "env" (a variable it found). */
  type: string
  /** The credential id, for a stored credential. */
  id?: string
  label?: string
  /** "key", "oauth" or "external", for a stored credential. */
  method?: string
  /** The variable's name, for an environment connection. */
  name?: string
  status?: { status: string; message: string; url?: string }
  /** Whether OpenCode uses this connection (the first one it lists). */
  active: boolean
}

export interface OpenCodeIntegration {
  id: string
  name: string
  methods: OpenCodeIntegrationMethod[]
  connections: OpenCodeConnection[]
}

export interface OpenCodeConnectKeyRequest {
  integrationId: string
  key: string
  /** Answers to the key method's extra form fields. */
  answer?: Record<string, unknown> | null
  /** Replace the integration's stored credentials instead of adding one. */
  replace?: boolean
}

export interface OpenCodeCredentialChange {
  integrations: OpenCodeIntegration[]
  /** Running OpenCode sessions that need a restart to see the change. */
  stale_sessions: number
}

/** A provider's wire protocol, for listing its models. Mirrors
 *  `ModelsProtocol` in src-tauri/src/acp/provider_models.rs. */
export type ProviderModelsProtocol = "openai" | "anthropic" | "gemini"

/** How the key travels, when not the protocol's usual way (`KeyHeader`). */
export type ProviderModelsKeyHeader = "bearer" | "x_api_key" | "x_goog_api_key"

export type ProviderModelsKeySource =
  | { kind: "inline"; apiKey: string }
  | { kind: "provider"; providerId: number; apiKey?: string | null }
  /** The key pi keeps for one of its providers (its auth.json). */
  | { kind: "piAuth"; provider: string }
  /** The key OpenCode 2 stores for one of its integrations, read by the
   *  backend through OpenCode; the panel never sees it. */
  | { kind: "opencodeCredential"; integrationId: string }

export interface ProviderModelsRequest {
  protocol: ProviderModelsProtocol
  baseUrl: string
  keySource: ProviderModelsKeySource
  keyHeader?: ProviderModelsKeyHeader | null
}

/** One model a provider lists (`ListedModel`). */
export interface ListedProviderModel {
  id: string
  displayName?: string
  contextWindow?: number
}

/** A provider's list (`ModelList`): the URL that answered, and the models in
 *  the provider's order. */
export interface ProviderModelList {
  url: string
  models: ListedProviderModel[]
}

export type CodexKeySource =
  | { kind: "inline"; apiKey: string }
  | { kind: "provider"; providerId: number; apiKey?: string }
  | { kind: "codexAuth" }

export interface CodexCatalogRequest {
  baseUrl: string
  catalogUrl?: string | null
  keySource: CodexKeySource
  /** The draft config.toml (its provider `query_params` / `http_headers`). */
  configToml?: string | null
  /** Only a list in this shape counts. */
  format?: CodexCatalogFormat | null
}

/** Which metadata an OpenAI-list id is built from. */
export interface CodexSynthTemplate {
  kind: "official" | "prefix" | "compat"
  slug: string
}

export interface CodexOpenAiIdView {
  id: string
  contextWindow: number | null
  template: CodexSynthTemplate | null
}

export interface CodexCatalogCounts {
  total: number
  listed: number
  usable: number
}

export interface CodexCatalogDiff {
  added: string[]
  removed: string[]
}

/** One fetched (or published, or cached) provider list. */
export interface CodexEndpointCatalogView {
  url: string
  host: string
  format: CodexCatalogFormat
  models: CodexModelInfo[] | null
  ids: CodexOpenAiIdView[] | null
  /** Picked ids the provider no longer returns, as last seen. */
  missing: CodexOpenAiIdView[]
  counts: CodexCatalogCounts
  bytes: number
  elapsedMs: number
  clientVersion: string
  clientVersionConfirmed: boolean
  requestSeq: number
  requestStartedAt: string
  fetchedAt: string
  diff: CodexCatalogDiff
  keyDigest: string
  warnings: string[]
}

export interface CodexCatalogLookup {
  catalog: CodexEndpointCatalogView | null
  /** Why there is none: nothing there, another request, another shape. */
  mismatch: "none" | "request" | "format" | null
}

export interface CodexValidatedRuntime {
  version: string
  codexJs: string
}

/** Provenance of what codeg published (`codeg-model-catalog.meta.json`). */
export interface CodexCatalogMeta {
  version: number
  intentHash: string
  binding: string
  snapshotId?: string | null
  validatedBy: CodexValidatedRuntime[]
  conflict?: CodexValidatedRuntime[]
  officialsVersion?: string
  defaultModel?: string
  counts: CodexCatalogCounts
  url?: string
  format?: CodexCatalogFormat
  clientVersion?: string
  clientVersionConfirmed?: boolean
  requestSeq?: number
  requestStartedAt?: string
  fetchedAt?: string
  /** The last time the provider confirmed its list. */
  checkedAt?: string
  bytes?: number
  /** Why the published list is a stand-in, when it is one. */
  degraded?: string
  /** The list came from another key, parameters or codex version. */
  stale: boolean
  diff: CodexCatalogDiff
  /** A refresh answered in the other shape; not published until re-picked. */
  pendingFormat?: CodexCatalogFormat
}

export interface CodexRefreshStatus {
  inProgress: boolean
  lastAttemptAt: string | null
  lastError: CodexCatalogError | null
  lastErrorAt: string | null
  consecutiveFailures: number
  nextRefreshAt: string | null
  paused: string | null
  scheduled: boolean
}

/** The configuration published under codeg's CODEX_HOME. */
/** What saving a Codex draft would make of the keys codeg manages
 *  (`PlanPreview`). */
export interface CodexPlanPreview {
  finalToml: string
  managesCatalog: boolean
  defaultModel: string | null
  counts: CodexCatalogCounts | null
  warnings: string[]
}

export interface CodexCatalogStatus {
  meta: CodexCatalogMeta | null
  source: CodexCatalogSource | null
  publishesCatalog: boolean
  refresh: CodexRefreshStatus
  refreshHours: number | null
  pendingLocalChanges: boolean
  catalogUrlHint: boolean
  foreignProvider: string | null
  missingSelected: string[]
  newIds: string[]
  runtime: {
    version: string
    confirmed: boolean
    adapterVersion: string | null
  }
  /** "Refresh now" only: why the provider could not be asked. */
  fetchError: CodexCatalogError | null
}

/** Whether a catalog entry is offered in codex's model picker. Codex flips
 *  retired models to `hide` rather than deleting them (they keep an `upgrade`
 *  migration stub), so "official the user can see" always means listable. */
function isListableModel(m: CodexModelInfo): boolean {
  return (m.visibility ?? "list") === "list"
}

/** Drop `excludedOfficials` entries that no longer name a **listable** official.
 *
 *  Codex retires models by flipping them to `visibility:"hide"` (0.147 did this
 *  to `gpt-5.4` / `gpt-5.4-mini`), which turns a past removal into a *ghost*: it
 *  is invisible in the editor yet still counts as a customization, so codeg goes
 *  on replacing codex's whole model table for no benefit. Pruning lets the
 *  config heal itself on the next save.
 *
 *  `officials` empty (catalog still loading, or codex unreachable) means "we
 *  can't tell" — the config is returned untouched so an offline session never
 *  destroys the user's removals. The trade-off when we *can* tell: temporarily
 *  running an older codex that lacks a model forgets that model's removal. That
 *  is rarer and far less harmful than ghosts accumulating forever. */
export function pruneCodexGhostExclusions(
  config: CodexModelConfig,
  officials: CodexModelInfo[]
): CodexModelConfig {
  const excluded = config.excludedOfficials ?? []
  if (!excluded.length || !officials.length) return config
  const listable = new Set(officials.filter(isListableModel).map((m) => m.slug))
  const kept = excluded.filter((slug) => listable.has(slug))
  if (kept.length === excluded.length) return config
  const next: CodexModelConfig = { ...config }
  if (kept.length) next.excludedOfficials = kept
  else delete next.excludedOfficials
  return next
}

/** Whether the user has deviated from codex's own catalog in a way that still
 *  applies — i.e. what actually justifies taking over `model_catalog_json`.
 *  Ghost exclusions (see [[pruneCodexGhostExclusions]]) don't count. */
export function hasCodexCustomization(
  config: CodexModelConfig,
  officials: CodexModelInfo[]
): boolean {
  if (config.customs.length > 0 || config.catalog) return true
  return (
    (pruneCodexGhostExclusions(config, officials).excludedOfficials ?? [])
      .length > 0
  )
}

/** ModelInfo overrides that make a cloned GPT entry speak **plain** OpenAI
 *  Responses, for third-party gateways that only implement the public API.
 *
 *  Verified by capturing what codex 0.147 actually puts on the wire: a stock
 *  `gpt-5.6-sol` sends `tools: []` plus a non-standard `additional_tools`
 *  developer input item, no `instructions`, and `reasoning.context` — nothing a
 *  compatible endpoint can serve. With these overrides the same request becomes
 *  standard: `instructions` + a plain `function` tool array + `reasoning:
 *  {effort}`. `apply_patch_tool_type:null` additionally drops the
 *  `type:"custom"` freeform-grammar tool.
 *
 *  Not included on purpose: the residual `tool_search` / `web_search` /
 *  `namespace` tools come from codex's global feature flags, not from ModelInfo,
 *  so a per-model template cannot (and shouldn't) touch them. */
export const CODEX_COMPAT_OVERRIDES: Record<string, unknown> = {
  tool_mode: null,
  multi_agent_version: null,
  use_responses_lite: false,
  apply_patch_tool_type: null,
  supports_image_detail_original: false,
}

/** Apply (or clear) the compatibility bundle on an entry's overrides, keeping
 *  the sparse-write rule the editor uses everywhere: a value equal to the clone
 *  base carries no override, so `serialize` stays byte-stable. Overrides outside
 *  the bundle are left alone. Clearing drops the bundle keys so each field falls
 *  back to the base again. */
export function applyCodexCompatOverrides(
  entry: CodexCustomEntry,
  base: Record<string, unknown>,
  enabled: boolean
): Record<string, unknown> | undefined {
  const next = { ...(entry.overrides ?? {}) }
  for (const [key, value] of Object.entries(CODEX_COMPAT_OVERRIDES)) {
    if (!enabled || Object.is(value, base[key])) delete next[key]
    else next[key] = value
  }
  return Object.keys(next).length ? next : undefined
}

/** Whether an entry's **effective** values (override, else clone base) match the
 *  compatibility bundle. Derived rather than stored, so the persisted shape
 *  stays "sparse overrides only" — and a base that already ships a compat value
 *  (e.g. `gpt-5.2` has `use_responses_lite:false`) still reads as compatible
 *  even though no override records it. */
export function isCodexCompatEntry(
  entry: CodexCustomEntry,
  base: Record<string, unknown>
): boolean {
  const overrides = entry.overrides ?? {}
  return Object.entries(CODEX_COMPAT_OVERRIDES).every(([key, value]) =>
    Object.is(key in overrides ? overrides[key] : base[key], value)
  )
}

// ── DeepSeek Harness model catalog ──
//
// Mirrors `src-tauri/src/commands/deepseek_settings.rs`, which reads and writes
// the `llm-deepseek.models` section of `$DSH_HOME/settings.yaml` — the advisory
// catalog `deepseek-acp` turns into the composer's model dropdown. Field names
// are the document's own, so the wire shape and the YAML shape are one thing.

/** One entry of the DeepSeek Harness advisory model catalog. Every field but
 *  `id` is optional, and an absent field is not the same as an empty one: the
 *  agent falls back to its own default for what is missing. */
export interface DeepSeekCatalogModel {
  /** Wire model id sent to the endpoint. Required, unique within the list. */
  id: string
  /** Selector label; the agent shows `id` when absent. */
  name?: string
  /** Selector detail, for deployments carrying similar variants. */
  description?: string
  /** Combined request/response capacity, in tokens. */
  contextWindow?: number
  /** Per-request output cap, in tokens. */
  maxTokens?: number
  /** Accepted request modalities; absent means text-only, and sending an image
   *  to a model without `image` here is refused by the agent. */
  inputModalities?: ("text" | "image")[]
  /** Total-pixel budget for one request preview, or `"low"` for the agent's
   *  named low-detail tier (512×512). Vision entries only. */
  imagePixelBudget?: number | "low"
  /** Encoded-byte cap for one request preview. Vision entries only. */
  imageMaxBytes?: number
  /** How the system prompt is delivered to this route; the agent accepts only
   *  `"in-history"`, and its own default entry declares it.
   *
   *  The editor has no control for this — it carries the value through
   *  untouched. Dropping it does not fail: it silently moves that model to the
   *  other delivery mode, which is why it must survive a round trip. */
  systemPromptUpdate?: "in-history"
  /** How a mid-session change to the tool list reaches this route (DSH 0.2,
   *  deepseek-acp 0.12.0 on). Carried through untouched like
   *  `systemPromptUpdate`; the agent's own default model declares
   *  `"addition-only"`, which keeps the cached prompt prefix. */
  toolUpdate?: "in-history" | "addition-only"
}

/** What the settings panel reads about the stored catalog. */
export interface DeepSeekModelCatalog {
  /** Resolved `settings.yaml` path (shown so the file can be found by hand). */
  path: string
  /** Whether that document exists at all. */
  exists: boolean
  /** Whether it declares `llm-deepseek.models`. `false` means `models` below is
   *  the agent's built-in list, inherited rather than stored. */
  configured: boolean
  /** The effective catalog: what is stored, else the built-in defaults. */
  models: DeepSeekCatalogModel[]
  /** Why the stored document could not be read. Set only when the file exists
   *  and is unusable — editing is refused rather than overwriting it blind. */
  error: string | null
  /** Why the stored list is one the agent refuses (duplicate ids, a
   *  non-positive context window, image limits on a text-only entry…). The
   *  document was understood, so the rows stay editable — but until they are
   *  fixed, sessions run on the agent's built-in catalog instead. */
  invalid: string | null
}

// ── routines (6.9) ──────────────────────────────────────────────────────────

/** `brain` wakes its assistant; `dispatch` hands out its template's work. */
export type RoutineKind = "brain" | "dispatch"
export type RoutineTrigger = "schedule" | "event"

/** The coding events a routine can run on. */
export const ROUTINE_EVENT_KINDS = [
  "dispatch_ended",
  "task_status",
  "session_waiting",
  "pr_checks_failed",
  "pr_checks_passed",
  "pr_conflict",
  "pr_mergeable",
  "pr_no_conflict",
  "pr_merged",
  "pr_closed",
  "pr_review",
  "forge_issue",
] as const
export type RoutineEventKind = (typeof ROUTINE_EVENT_KINDS)[number]

/** An event trigger: its kind, and which of those events. */
export interface RoutineEventSpec {
  kind: RoutineEventKind | string
  project_id?: number | null
  /** A dispatch's or a board task's states. */
  states?: string[]
  /** Only the assistant's own work. */
  mine?: boolean
  /** `forge_issue`: a label, and issues or pull requests. */
  label?: string | null
  what?: "issue" | "pr" | null
}

/** The work a dispatch routine hands out. */
export interface RoutineDispatchTemplate {
  mode?: DispatchMode | null
  project_id?: number | null
  title?: string | null
  prompt?: string | null
  deliverable?: "change" | "report" | null
  done_when?: string | null
}

/** What a run looks at before it wakes anyone. */
export type RoutinePrecheck =
  | { kind: "none" }
  | { kind: "commits"; project_id: number; branch?: string | null }
  | {
      kind: "forge_new"
      project_id: number
      what?: "issue" | "pr" | null
      label?: string | null
    }
  | { kind: "items_waiting"; hours: number }
  | { kind: "changes"; project_id: number }

/** A routine as the editor writes it. */
export interface RoutineDraft {
  title?: string | null
  what?: string | null
  kind?: RoutineKind | null
  cron?: string | null
  /** An IANA zone; left out, the owner's. */
  timezone?: string | null
  event?: RoutineEventSpec | null
  dispatch?: RoutineDispatchTemplate | null
  precheck?: RoutinePrecheck | null
}

export type RoutineRunOutcome =
  | "running"
  | "skipped"
  | "silent"
  | "reported"
  | "failed"
  | "missed"
  | "asked"
  | "declined"
  | "stopped"

export interface RoutineRun {
  id: number
  routine_id: number
  seq: number
  /** `schedule` | `event` | `now` | `trial` */
  trigger: string
  due_at: string | null
  started_at: string
  ended_at: string | null
  outcome: RoutineRunOutcome
  note: string | null
  dispatch_id: number | null
  notice_id: number | null
  /** Its assistant's reply, to scroll to. */
  row_id: number | null
}

export interface Routine {
  id: number
  bot_id: number
  title: string
  what: string
  kind: RoutineKind
  trigger: RoutineTrigger
  cron: string | null
  /** As set; `null` follows the owner's zone. */
  timezone: string | null
  /** The zone it runs in now. */
  zone: string
  event: RoutineEventSpec | null
  dispatch: RoutineDispatchTemplate | null
  precheck: RoutinePrecheck | null
  enabled: boolean
  /** `failures` | `work_agent` | `owner` */
  paused_reason: string | null
  source: string
  next_run_at: string | null
  last_run_at: string | null
  runs: number
  failures: number
  created_at: string
  /** Its latest runs, newest first. */
  last: RoutineRun[]
}

/** The owner's buttons on a routine. */
export type RoutineAction = "run_now" | "pause" | "resume" | "delete"

/** One file of an assistant's memory a turn changed (7.7). */
export interface MemoryFileChange {
  path: string
  status: "added" | "modified" | "deleted"
  kind: "entry" | "index" | "user" | "soul" | "rules"
  /** An entry's title as the persona page shows it; a fixed file's name. */
  title: string
}

/** An entry of its memory a reply used (7.7). */
export interface ReplyMemory {
  /** `memory/<name>.md`. */
  name: string
  title: string
}

/** One `llm-pi-ai` provider route: a provider a DeepSeek session may serve
 *  models from, keyed by the route id a request selects with. */
export interface DeepSeekProviderRoute {
  /** Route id (any non-empty key). A stored sign-in addresses it as a
   *  credential-key segment, so catalog ids follow `[a-z][a-z0-9-]*`. */
  id: string
  /** Selector label; absent falls back to the provider's own name. */
  displayName?: string
  /** Credential reference resolved through `$DSH_HOME/.credentials.yaml`;
   *  absent defers to pi-ai's ambient environment discovery for the provider. */
  apiKeyEnv?: string
  /** Wire protocol override; absent takes the pi-ai catalog's protocol. */
  api?:
    | "openai-completions"
    | "openai-responses"
    | "anthropic-messages"
    | "google-generative-ai"
  /** Endpoint override; absent takes the pi-ai catalog's endpoint. */
  baseURL?: string
}

/** What the settings panel reads about the stored provider routes. */
export interface DeepSeekProviderRoutes {
  /** Where a save lands: `$DSH_HOME/deepseek-acp/settings.yaml`. */
  path: string
  /** Whether that document exists at all. */
  exists: boolean
  /** Whether the effective document declares `llm-pi-ai.providers`. */
  configured: boolean
  /** The document the routes on screen came from — the bridge's own document,
   *  or a legacy harness document it imports from until this panel writes one. */
  source: string | null
  routes: DeepSeekProviderRoute[]
  /** Why the effective document could not be read; editing is refused. */
  error: string | null
  /** Why the stored routes are ones the agent refuses. Editable, but sessions
   *  keep the routes they had until the rows are fixed. */
  invalid: string | null
}
