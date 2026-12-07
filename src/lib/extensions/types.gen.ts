/* eslint-disable */
/**
 * PROVISIONAL: written by hand from the exported JSON Schemas
 * (`src-tauri/crates/codeg-extension/schema/*.schema.json`) before the
 * generator could run. CP0 regenerates this file with
 * `scripts/ext/gen-extension-types.mjs`; after that it is never edited by
 * hand. Only the types the Codeg frontend uses are written out here; the
 * generated file holds every `$defs` entry.
 *
 * Wire conventions (schema/README.md): camelCase fields, ids are strings,
 * times are Unix epoch milliseconds, tagged unions use `kind`. Readers ignore
 * unknown fields and treat unknown enum values as "other".
 *
 * Types the backend sends but the schemas do not export yet (the command
 * results of CCR K0b-rt-1) are in `./types.pending`, re-exported at the end.
 */

// ---------------------------------------------------------------------------
// ids.rs, text.rs, error.rs, platform_key.rs
// ---------------------------------------------------------------------------

/** A manifest `id`: `<publisher>.<name>`. */
export type ExtensionId = string
/** Which copy: `acme.board` (installed) or `dev:acme.board` (a development link). */
export type InstanceId = string
/** One activation of an instance; opaque. */
export type ActivationId = string
/** A panel's frontend id: `ext:<instance>:<panel>`. */
export type PanelKey = string
/** 64 lowercase hex digits: the tree hash of a package. */
export type ContentSha256 = string
/** A development link's generation. */
export type LinkGeneration = number

/**
 * Text by locale, e.g. {"en": "Board", "zh-CN": "看板"}. Shown in the current
 * language, else `en`, else the first entry.
 */
export interface LocalizedText {
  [k: string]: string
}

/** A failed call: the JSON-RPC 2.0 error object. */
export interface ExtError {
  /** What kind of failure this is (see `EXT_ERROR_CODES`). */
  code: number
  message: string
  data?: unknown
}

export type PlatformKey =
  | "darwin-aarch64"
  | "darwin-x86_64"
  | "linux-aarch64"
  | "linux-x86_64"
  | "windows-aarch64"
  | "windows-x86_64"

// ---------------------------------------------------------------------------
// capability.rs
// ---------------------------------------------------------------------------

export type Capability =
  | "conversations:read"
  | "conversations:write"
  | "permissions:respond"
  | "folders:read"
  | "tasks:read"
  | "tasks:write"
  | "automations:read"
  | "automations:write"
  | "notify"
  | "agents:read"
  | "usage:read"
  | "hooks:session"
  | "hooks:prompt"
  | "hooks:permission"
  | "hooks:hostTool"
  | "events:session"
  | "events:turn"
  | "events:tool"
  | "events:permission"
  | "events:task"
  | "events:automation"
  | "events:git"
  | "events:conversation"

export type HookEvent =
  | "session.open.before"
  | "prompt.before"
  | "permission.request"
  | "hostTool.before"

export type EventName =
  | "session.started"
  | "session.closed"
  | "session.error"
  | "turn.completed"
  | "tool.called"
  | "tool.updated"
  | "permission.requested"
  | "permission.resolved"
  | "task.changed"
  | "automation.run.started"
  | "automation.run.finished"
  | "git.committed"
  | "git.pushed"
  | "conversation.changed"

// ---------------------------------------------------------------------------
// hooks/mod.rs
// ---------------------------------------------------------------------------

/** Where an action comes from. */
export type Origin =
  | { kind: "user" }
  | { kind: "automation" }
  | { kind: "task" }
  | { kind: "chatChannel" }
  | { kind: "assistant" }
  | { kind: "delegation" }
  | { kind: "cli" }
  | {
      kind: "extension"
      /** Which extension (`dev:` prefixed for a linked development folder). */
      instance: InstanceId
    }

// ---------------------------------------------------------------------------
// manifest/
// ---------------------------------------------------------------------------

/** A semantic version (SemVer 2.0), e.g. `1.2.0` or `2.0.0-beta.1`. */
export type PackageVersion = string
/** A semver range, e.g. `>=0.53.0`. */
export type VersionRange = string
/** A relative path inside the package. */
export type PackagePath = string
/** 1 to 64 letters, digits, `.`, `_` or `-`, starting with a letter or digit. */
export type ContributionId = string
/** A package path to an image, or a lucide icon name. */
export type IconRef = string
/** `Mod+Shift+L` style. */
export type Keybinding = string
/** `[A-Za-z0-9_.-]{1,128}` */
export type SettingKey = string
/** `node`, or a package path. */
export type McpCommand = string
/** `"all"` (the default), or the wire ids of the agents that get this server. */
export type McpAgents = "all" | string[]

/** Theme token values (light or dark). */
export interface ThemeTokens {
  [k: string]: string
}

/** xterm theme colors as hex: #rgb, #rrggbb or #rrggbbaa. */
export interface TerminalColors {
  [k: string]: string
}

export interface Manifest {
  format: number
  id: ExtensionId
  version: PackageVersion
  codeg: VersionRange
  api: number
  title: LocalizedText
  description?: LocalizedText | null
  icon?: IconRef | null
  runtime?: RuntimeSpec | null
  capabilities?: Capability[]
  contributes?: Contributes
  recommends?: Recommendation[]
}

export interface Recommendation {
  ref: string
}

/** `{node, main}` for a node runtime, or `{binary: {<platform>: <path>}}`. */
export interface RuntimeSpec {
  node?: VersionRange | null
  main?: PackagePath | null
  binary?: { [k: string]: PackagePath } | null
}

export interface Contributes {
  settings?: SettingsSchema | null
  tools?: ToolContribution[]
  commands?: CommandContribution[]
  panels?: PanelContribution[]
  statusBar?: StatusBarContribution[]
  hooks?: HookContribution[]
  events?: EventName[]
  mcp?: McpServerContribution[]
  agents?: AgentContribution[]
  themes?: ThemeContribution[]
  terminalThemes?: TerminalThemeContribution[]
  quickMessages?: QuickMessageContribution[]
  automationTemplates?: AutomationTemplateContribution[]
}

export interface SettingsSchema {
  version: number
  migrate?: boolean
  fields?: SettingField[]
}

export type SettingType = "string" | "number" | "integer" | "boolean"

export interface SettingField {
  key: SettingKey
  type: SettingType
  title: LocalizedText
  description?: LocalizedText | null
  placeholder?: LocalizedText | null
  default?: unknown
  enum?: unknown[] | null
  enumTitles?: LocalizedText[] | null
  secret?: boolean
  multiline?: boolean
  required?: boolean
  min?: number | null
  max?: number | null
}

export interface ToolContribution {
  id: ContributionId
  description: LocalizedText
  input: unknown
  output?: unknown
}

export interface CommandContribution {
  id: ContributionId
  title: LocalizedText
  keybinding?: Keybinding | null
}

export type PanelPlacement = "workspace" | "page"

export type PanelUi = "declarative" | "frame"

export interface PanelNav {
  badge?: boolean
}

export interface PanelContribution {
  id: ContributionId
  title: LocalizedText
  icon?: IconRef | null
  placements: PanelPlacement[]
  nav?: PanelNav | null
  ui: PanelUi
  entry?: PackagePath | null
}

export type StatusBarAlignment = "left" | "right"

export interface StatusBarContribution {
  id: ContributionId
  alignment?: StatusBarAlignment
}

export type HookOnError = "pass" | "deny"

export interface HookContribution {
  event: HookEvent
  onError?: HookOnError
  timeoutMs?: number | null
}

export interface McpServerContribution {
  id: ContributionId
  command: McpCommand
  args?: string[]
  env?: { [k: string]: string }
  agents?: McpAgents
}

export interface AgentContribution {
  id: string
  name: string
  version?: string | null
  description?: string | null
  icon?: IconRef | null
  repository?: string | null
  website?: string | null
  authors?: string[]
  license?: string | null
  distribution: AgentDistribution
}

/** Externally tagged: exactly one of the keys. */
export type AgentDistribution =
  | { npx: NpxDistribution }
  | { uvx: UvxDistribution }
  | { binary: { [k: string]: BinaryArtifact } }
  | { bundled: BundledDistribution }

export interface NpxDistribution {
  package: string
  args?: string[]
  env?: { [k: string]: string }
  cmd?: string | null
}

export interface UvxDistribution {
  package: string
  args?: string[]
  env?: { [k: string]: string }
  cmd?: string | null
}

export interface BinaryArtifact {
  archive: string
  sha256: string
  cmd: string
  args?: string[]
  env?: { [k: string]: string }
}

export interface BundledDistribution {
  node?: PackagePath | null
  binary?: { [k: string]: PackagePath }
  args?: string[]
  env?: { [k: string]: string }
}

export interface QuickMessageContribution {
  id: ContributionId
  title: LocalizedText
  content: string
}

export type AutomationTrigger = "schedule" | "manual"

export type AutomationIsolation = "worktree" | "shared"

export interface AutomationTemplateContribution {
  id: ContributionId
  title: LocalizedText
  description?: LocalizedText | null
  icon?: IconRef | null
  prompt: string
  trigger: AutomationTrigger
  cron?: string | null
  isolation?: AutomationIsolation
}

export interface ThemeContribution {
  id: ContributionId
  title: LocalizedText
  light?: ThemeTokens
  dark?: ThemeTokens
}

export interface TerminalThemeContribution {
  id: ContributionId
  title: LocalizedText
  light?: TerminalColors
  dark?: TerminalColors
}

// ---------------------------------------------------------------------------
// runtime.rs (Revision, RevokeReason)
// ---------------------------------------------------------------------------

export type Revision =
  | { kind: "installed"; contentSha256: ContentSha256 }
  | { kind: "dev"; linkGeneration: LinkGeneration }

export type RevokeReason =
  | "disabled"
  | "uninstalled"
  | "updated"
  | "reloaded"
  | "unlinked"
  | "paused"
  | "suspended"
  | "approvalWithdrawn"
  | "shutdown"
  | "failed"

// ---------------------------------------------------------------------------
// api/notify.rs, api/logging.rs
// ---------------------------------------------------------------------------

export type ToastTone = "info" | "success" | "warning" | "error"

export type NotifyTarget =
  | { kind: "conversation"; conversationId: string }
  | { kind: "task"; taskId: string }
  | { kind: "panel"; panel: string }
  | { kind: "url"; url: string }

export type LogLevel = "error" | "warn" | "info" | "debug" | "trace"

// ---------------------------------------------------------------------------
// protocol/messages.rs
// ---------------------------------------------------------------------------

/** Where a panel is shown when it makes a request. */
export interface PanelContext {
  /** The workspace folder the window shows, if any. */
  folderId?: string | null
  /** The conversation the window shows, if any. */
  conversationId?: string | null
}

// ---------------------------------------------------------------------------
// protocol/jsonrpc.rs (the iframe bridge's port speaks it too)
// ---------------------------------------------------------------------------

export type RequestId = number | string

export interface Request {
  jsonrpc: "2.0"
  id: RequestId
  method: string
  params?: unknown
}

export interface Notification {
  jsonrpc: "2.0"
  method: string
  params?: unknown
}

/** Exactly one of `result` and `error`. */
export type Response =
  | { jsonrpc: "2.0"; id: RequestId; result: unknown }
  | { jsonrpc: "2.0"; id: RequestId | null; error: ExtError }

/** One protocol message: a request, a notification or a response. */
export type Message = Request | Notification | Response

// ---------------------------------------------------------------------------
// contrib.rs
// ---------------------------------------------------------------------------

/** A json-render spec: the root element's key and the elements by key. */
export interface PanelSpec {
  root: string
  elements: { [k: string]: unknown }
  state?: { [k: string]: unknown } | null
}

export type StatusBarTone =
  | "neutral"
  | "attention"
  | "success"
  | "warning"
  | "error"

export interface CommandRef {
  id: string
  args?: unknown
}

export type NavBadgeTone = "attention" | "error"

/**
 * Every enabled extension's contributions and current UI state, taken
 * atomically with `seq`.
 */
export interface ContributionSnapshot {
  /** The backend generation; `seq` restarts in a new one. */
  generation: string
  /** The last seq included. */
  seq: number
  etag: string
  /** The activation table at `seq`. */
  activations: ActivationEntry[]
  extensions: ExtensionContributions[]
}

export interface ActivationEntry {
  instance: InstanceId
  activation: ActivationId
  revision: Revision
}

export interface ExtensionContributions {
  instance: InstanceId
  activation: ActivationId
  revision: Revision
  version: string
  title: LocalizedText
  icon?: IconRef | null
  /** Package path → data URL, for every image the contributions name. */
  media: { [k: string]: string }
  themes: ThemeContribution[]
  terminalThemes: TerminalThemeContribution[]
  quickMessages: QuickMessageContribution[]
  automationTemplates: AutomationTemplateContribution[]
  commands: CommandContribution[]
  settings?: SettingsSchema | null
  panels: PanelView[]
  statusBar: StatusBarItem[]
  navBadges: NavBadge[]
}

export interface PanelView {
  key: PanelKey
  panel: PanelContribution
  /** The current, validated spec (declarative panels). */
  spec?: PanelSpec | null
  /** The current state, patches applied. */
  state?: { [k: string]: unknown } | null
}

export interface StatusBarItem {
  id: string
  alignment: StatusBarAlignment
  text: string
  icon?: string | null
  tone: StatusBarTone
  tooltip?: string | null
  command?: CommandRef | null
  hidden: boolean
}

export interface NavBadge {
  panel: string
  count: number
  tone: NavBadgeTone
}

export interface ContributionDelta {
  generation: string
  seq: number
  instance: InstanceId
  change: DeltaChange
}

export type DeltaChange =
  | {
      kind: "panelPost"
      activation: ActivationId
      revision: Revision
      panel: string
      spec?: PanelSpec | null
      state?: { [k: string]: unknown } | null
    }
  | {
      kind: "statusBar"
      activation: ActivationId
      revision: Revision
      item: StatusBarItem
    }
  | {
      kind: "navBadge"
      activation: ActivationId
      revision: Revision
      badge: NavBadge
    }
  | {
      kind: "activation"
      change: ActivationChange
      activation?: ActivationId | null
      revision?: Revision | null
      reason?: RevokeReason | null
    }

export type ActivationChange = "enabled" | "reloaded" | "invalidated"

/** `extensions://changed`: refetch the snapshot. */
export interface ContributionsChanged {
  generation: string
  seq: number
}

export interface ContributionDeltasQuery {
  generation: string
  after: number
}

export interface ContributionDeltas {
  generation: string
  deltas: ContributionDelta[]
  /** False: the buffer does not reach back to `after`; refetch the snapshot. */
  complete: boolean
}

/** `extensions://open-panel` */
export interface OpenPanelRequest {
  key: PanelKey
  placement?: PanelPlacement | null
  folderId?: string | null
}

/** Which host method an `ExtensionNotification` comes from. */
export type NotificationKind = "toast" | "system"

/** `extensions://notify`: `notify/toast`, or `notify/system` on a server
 *  backend (a desktop client shows a system notification, a browser a
 *  toast). */
export interface ExtensionNotification {
  instance: InstanceId
  kind: NotificationKind
  message: string
  /** Always set for `system`. */
  title?: string | null
  /** `info` for `system`. */
  tone: ToastTone
  /** What clicking it opens. */
  open?: NotifyTarget | null
}

/** `extensions://installs-changed`: refetch the extensions list. */
export interface InstallsChanged {
  /** The instance that changed; absent = refetch everything. */
  instance?: InstanceId | null
}

// ---------------------------------------------------------------------------
// frame.rs
// ---------------------------------------------------------------------------

export interface ApiVersion {
  major: number
  minor: number
}

/** Injected into the iframe document as `<script id="codeg-frame-bootstrap">`. */
export interface FrameBootstrap {
  version: number
  credential: string
}

/** Posted by the frame to its parent with a MessagePort. */
export interface FrameWindowMessage {
  type: "codeg-frame-hello"
  version: number
  credential: string
}

export interface FrameReadyParams {
  api: ApiVersion
  instance: InstanceId
  panel: string
  frameId: string
  methods: string[]
  context: FrameContext
}

export interface FrameContext {
  theme: FrameTheme
  locale: string
  workspace?: FrameWorkspace | null
  conversation?: FrameConversation | null
}

export interface FrameTheme {
  mode: ThemeMode
  variables: { [k: string]: string }
}

export type ThemeMode = "light" | "dark"

export interface FrameWorkspace {
  folderId: string
  name: string
  path: string
}

export interface FrameConversation {
  conversationId: string
  title?: string | null
}

export interface FrameRequestParams {
  name: string
  input?: unknown
}

export interface FrameResizeParams {
  height: number
}

export interface FrameRevokedParams {
  reason: FrameRevokeReason
}

export type FrameRevokeReason = "deactivated" | "replaced" | "closed"

/** What `extensions_frame_open` answers. */
export interface FrameDocument {
  frameId: string
  instance: InstanceId
  panel: string
  activation: ActivationId
  /** The entry HTML, CSP `<meta>` and bootstrap already injected. */
  html: string
  credential: string
  /** Host API methods this frame may call. */
  methods: string[]
}

// Not exported by the schemas yet; see the file comment.
export type * from "./types.pending"
