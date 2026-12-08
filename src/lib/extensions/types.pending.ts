/**
 * PROVISIONAL: wire types the extension commands answer that the exported
 * schemas do not contain yet (CCR K0b-rt-1 asks `frontend.schema.json` to
 * export every command's params and result). Written by hand from the Rust
 * source of `codeg-extension` (`cli_wire.rs`, `settings.rs`, `grants.rs`,
 * `install/`, `runtime.rs`) and from `ccr/K0b-rt-1.md` (the `install::view`
 * types, not in the crate yet).
 *
 * Never import from here: `./types.gen` re-exports this file. A name the
 * generated file declares itself shadows the one here, so once the schemas
 * export a type its entry here is dead and can go; the file goes when it is
 * empty (and the re-export line with it — the generator appends it only
 * while this file exists).
 */

import type {
  ActivationId,
  Capability,
  ContentSha256,
  EventName,
  ExtError,
  ExtensionId,
  HookEvent,
  InstanceId,
  LinkGeneration,
  LocalizedText,
  LogLevel,
  Manifest,
  McpAgents,
  PackageVersion,
  SettingType,
  SettingsSchema,
  PanelSpec,
  StatusBarTone,
} from "./types.gen"

/** An install record's generation. */
export type RecordGeneration = number

/** 64 lowercase hex digits: the consent fingerprint. */
export type ConsentSha256 = string

export interface ActivationRef {
  instance: InstanceId
  activation: ActivationId
}

/**
 * JSON-RPC error code. Standard: -32700 parse_error, -32600 invalid_request,
 * -32601 method_not_found, -32602 invalid_params, -32603 internal_error.
 * Codeg: -32001 capability_denied, -32002 not_found, -32003 conflict,
 * -32004 unavailable, -32005 timeout, -32006 rate_limited, -32007
 * invalid_state. Treat any other code as a plain failure.
 */
export type ExtErrorCode = number

export type ExecutionSurface =
  | "runtime"
  | "frameUi"
  | "mcp"
  | "agents"
  | "tools"

export type RuntimeMode = "resident" | "onDemand"

/** What the runtime is doing. */
export type RuntimeState =
  | { kind: "notRunning" }
  | { kind: "starting" }
  | { kind: "running"; pid?: number | null }
  | { kind: "restarting"; attempt: number }
  | { kind: "stopping" }
  | { kind: "errored"; message: string }
  | { kind: "needsNode"; required: string; found?: string | null }

export type CallSurface = "process" | "frame"

export type JsonRpcVersion = "2.0"

export interface GrantSet {
  format: number
  capabilities?: Capability[]
  hooks?: HookEvent[]
  events?: EventName[]
  execution?: ExecutionSurface[]
  mcp?: McpGrant[]
  agents?: AgentGrant[]
  tools?: ToolGrant[]
}

export interface McpGrant {
  id: string
  command: string
  args?: string[]
  envKeys?: string[]
  agents: McpAgents
}

export interface AgentGrant {
  id: string
  distribution: AgentDistributionGrant
}

export type AgentDistributionGrant =
  | {
      kind: "npx"
      package: string
      args?: string[]
      envKeys?: string[]
      cmd?: string | null
    }
  | {
      kind: "uvx"
      package: string
      args?: string[]
      envKeys?: string[]
      cmd?: string | null
    }
  | { kind: "binary"; platforms: { [k: string]: BinaryGrant } }
  | {
      kind: "bundled"
      node?: string | null
      binary?: { [k: string]: string }
      args?: string[]
      envKeys?: string[]
    }

export interface BinaryGrant {
  archive: string
  sha256: string
  cmd: string
  args?: string[]
  envKeys?: string[]
}

export interface ToolGrant {
  id: string
  description: LocalizedText
  input: unknown
  output?: unknown
}

/** The abilities the install dialog calls out. */
export type HighImpact =
  | "runsCode"
  | "answersPermissions"
  | "rewritesPrompts"
  | "addsAgentTools"

export type GrantItem =
  | { kind: "capability"; capability: Capability }
  | { kind: "hook"; event: HookEvent }
  | { kind: "event"; event: EventName }
  | { kind: "execution"; surface: ExecutionSurface }
  | { kind: "mcp"; id: string }
  | { kind: "agent"; id: string }
  | { kind: "tool"; id: string }

export interface GrantDiff {
  added: GrantItem[]
  removed: GrantItem[]
  changed: GrantItem[]
  newHighImpact: HighImpact[]
}

/** The generation a settings write must still match. */
export type SettingsTarget =
  | { kind: "installed"; record: RecordGeneration }
  | { kind: "dev"; link: LinkGeneration }

export type SettingsProblem =
  | { kind: "notAnObject" }
  | { kind: "unknownKey" }
  | { kind: "secretInValues" }
  | { kind: "wrongType"; expected: SettingType }
  | { kind: "notAllowed" }
  | { kind: "belowMin"; min: number }
  | { kind: "aboveMax"; max: number }
  | { kind: "required" }
  | { kind: "secretRequired" }

export interface SettingsIssue {
  key?: string | null
  problem: SettingsProblem
}

/** What the settings form shows. */
export interface SettingsView {
  instance: InstanceId
  target: SettingsTarget
  schema?: SettingsSchema | null
  /** Non-secret values. */
  values?: { [k: string]: unknown }
  /** Secret keys that have a value (the values never leave the backend). */
  setSecretKeys?: string[]
  /** Non-empty = "settings need repair". */
  issues?: SettingsIssue[]
  /** Changes on every settings write, secret writes included (phase two,
   *  CCR B2-2); compare for equality only. */
  revision?: string | null
}

export type SourceKind = "srn" | "npm" | "github" | "dir" | "archive" | "index"

export type NpmSelector =
  | { kind: "exact"; version: PackageVersion }
  | { kind: "tag"; tag: string }

export interface IndexExpectation {
  id: ExtensionId
  version: PackageVersion
}

/** Where to install from. */
export type SourceSpec =
  | { kind: "srn"; itemRef: string; revision?: number | null }
  | { kind: "npm"; package: string; selector?: NpmSelector }
  | {
      kind: "github"
      host: string
      owner: string
      repo: string
      subdir?: string | null
      ref?: string | null
    }
  | { kind: "dir"; path: string }
  | { kind: "archive"; url: string; sha256?: string | null }
  | {
      kind: "index"
      indexUrl: string
      inner: SourceSpec
      expect: IndexExpectation
    }

export type GitRefResolution =
  | { kind: "defaultBranch"; name: string }
  | { kind: "branch"; name: string }
  | { kind: "tag"; name: string }
  | { kind: "commit" }
  | { kind: "latestRelease"; tag: string }

export interface ReleaseAsset {
  name: string
  url: string
  size?: number | null
  sha256?: string | null
}

export type ResolvedSource =
  | {
      kind: "srn"
      itemId: string
      itemRef: string
      revision: number
      version?: string | null
      archiveSha256: string
      stateSha256?: string | null
    }
  | {
      kind: "npm"
      registry: string
      package: string
      version: PackageVersion
      tarball: string
      integrity: string
    }
  | {
      kind: "github"
      host: string
      owner: string
      repo: string
      subdir?: string | null
      gitRef: GitRefResolution
      commit: string
      asset?: ReleaseAsset | null
    }
  | { kind: "dir"; path: string }
  | { kind: "archive"; url: string; sha256?: string | null }
  | {
      kind: "index"
      indexUrl: string
      id: ExtensionId
      version: PackageVersion
      inner: ResolvedSource
    }

export type UpdateCheck =
  | { kind: "upToDate" }
  | {
      kind: "available"
      version?: PackageVersion | null
      resolved: ResolvedSource
    }
  | { kind: "pinned" }
  | { kind: "notChecked" }

export type InstallChannel = "official" | "selfInstalled"

export type SuspensionReason =
  | { kind: "itemUnavailable" }
  | { kind: "revisionWithdrawn" }
  | { kind: "approvalWithdrawn" }
  | { kind: "advisory"; id: string }

/** The one status an extension row shows. */
export type ExtensionStatus =
  | { kind: "pendingCleanup" }
  | { kind: "switching" }
  | { kind: "stopping" }
  | { kind: "suspended"; reason: SuspensionReason }
  | { kind: "tampered" }
  | { kind: "needsNewerCodeg"; required: string }
  | { kind: "unsupportedPlatform" }
  | { kind: "pausedForDevLink" }
  | { kind: "disabled" }
  | { kind: "settingsNeedRepair" }
  | { kind: "needsNode"; required: string; found?: string | null }
  | { kind: "errored"; message: string }
  | { kind: "active" }

export interface IndexSubscription {
  url: string
  name?: string | null
  addedAtMs: number
}

export interface IndexEntry {
  id: ExtensionId
  title: LocalizedText
  description?: LocalizedText | null
  icon?: string | null
  versions?: IndexVersion[]
}

export interface IndexVersion {
  version: PackageVersion
  source: IndexSource
}

export interface IndexSource {
  npm?: string | null
  github?: string | null
  archive?: string | null
  sha256?: string | null
}

/** A request the extension handled: its answer, or its error. */
export type CallOutcome =
  | { kind: "ok"; value: unknown }
  | { kind: "error"; error: ExtError }

/** Where an extension comes from, for its label. */
export interface SourceView {
  kind: string
  spec: string
  resolved?: string | null
  index?: string | null
  official: boolean
}

export interface ExtensionPreview {
  id: ExtensionId
  version: string
  title: LocalizedText
  description?: LocalizedText | null
  source: SourceView
  runsCode: boolean
  grants: GrantSet
  highImpact: HighImpact[]
  contentSha256?: ContentSha256 | null
  consentSha256: ConsentSha256
  existing?: ExistingInstall | null
  grantChanges?: GrantDiff | null
  notes: string[]
}

export interface ExistingInstall {
  version: string
  source: SourceView
  change: ExistingChange
}

export type ExistingChange = "update" | "replaceSource" | "reinstall"

export type DevLinkResponse =
  | {
      kind: "linked"
      instance: InstanceId
      generation: LinkGeneration
      activation?: ActivationId | null
      runtime: RuntimeState
      pausedInstalled: boolean
    }
  | { kind: "consentRequired"; preview: ExtensionPreview }

export interface DevUnlinkResponse {
  unlinked: boolean
}

export interface LogsResponse {
  lines: ExtensionLogLine[]
  /** Pass as `after` next time. */
  next: number
  /** Lines between `after` and the first returned one were dropped. */
  gap: boolean
  runtime: RuntimeState
}

export interface ExtensionLogLine {
  seq: number
  at: number
  level: LogLevel
  source: LogSource
  message: string
}

export type LogSource = "log" | "stderr" | "host"

export interface InstallPreviewResponse {
  previewId: string
  expiresInMs: number
  preview: ExtensionPreview
}

export type UpdatePreviewResponse =
  | { kind: "upToDate"; version: string }
  | { kind: "available"; staged: InstallPreviewResponse }

export interface InstallConfirmResponse {
  id: ExtensionId
  version: string
  enabled: boolean
  settingsNeedRepair: boolean
}

export interface UninstallResponse {
  removed: boolean
}

/** One row of the extensions list, also the head of the detail page. */
export interface ExtensionListItem {
  instance: InstanceId
  version: string
  title: LocalizedText
  description?: LocalizedText | null
  /** A data URL. */
  icon?: string | null
  channel: InstallChannel
  source: SourceView
  approved?: boolean | null
  status: ExtensionStatus
  /** While `status` is `switching`: the version it switches to, when known. */
  switchingTo?: string | null
  runtime: RuntimeState
  runtimeMode?: RuntimeMode | null
  enabled: boolean
  runsCode: boolean
  highImpact: HighImpact[]
  update?: UpdateCheck | null
  updateCheckedAtMs?: number | null
  /** `Some` only when granted `hooks:permission` or `permissions:respond`. */
  autoAnswerPermissions?: boolean | null
  dev?: DevLinkView | null
}

export interface DevLinkView {
  path: string
  generation: LinkGeneration
  consentRequired: boolean
  watching: boolean
  reloadedAtMs?: number | null
  pausedInstalled: boolean
}

export interface ExtensionDetail {
  item: ExtensionListItem
  manifest: Manifest
  grants: GrantSet
  contentSha256?: ContentSha256 | null
  consentSha256?: ConsentSha256 | null
  sourceSpec?: SourceSpec | null
  integrity: IntegrityView
  srn?: SrnItemView | null
  dataBytes?: number | null
  installedAtMs?: number | null
}

export type IntegrityView =
  | { kind: "intact" }
  | { kind: "tampered"; message: string }
  | { kind: "notChecked" }

export interface SrnItemView {
  itemRef: string
  revision: number
  approved: boolean
}

export interface ExtensionUpdateStatus {
  id: ExtensionId
  check?: UpdateCheck | null
  error?: string | null
  checkedAtMs: number
}

export interface ExtensionSourcesView {
  indexes: IndexStatus[]
  npm: NpmRegistryView
  github: GithubHostView[]
}

export interface IndexStatus {
  subscription: IndexSubscription
  /** The index's own `name` from its last successful fetch. */
  indexName?: string | null
  insecure: boolean
  entries?: number | null
  fetchedAtMs?: number | null
  error?: string | null
}

export interface NpmRegistryView {
  url?: string | null
  effectiveUrl: string
  tokenSet: boolean
}

export interface GithubHostView {
  host: string
  username?: string | null
  problem?: string | null
}

export interface IndexListing {
  url: string
  name?: string | null
  entries: IndexListingEntry[]
}

export interface IndexListingEntry {
  entry: IndexEntry
  latest?: SourceSpec | null
  installedVersion?: string | null
}

// ---------------------------------------------------------------------------
// Phase two (K2, `ext-contract-v2`): plan §7.6, §8.5. Written by hand from
// `codeg-extension` (`manifest/mounts.rs`, `mounts.rs`, `api/timeline.rs`,
// `hooks/workspace.rs`, `events.rs`); CP2.0 regenerates `types.gen.ts`, after
// which these entries are shadowed and can go. `ExtensionContributions`
// gains `mounts?: MountDeclarations | null` and `Capability`, `HookEvent`,
// `EventName`, `ContributionKind` gain the phase-two names only through the
// regenerated file. CCR FR2-1 (`extensions_frame_open`'s `resourceBase`,
// `extensions_frame_resource_base`) adds no type: both are strings.
// ---------------------------------------------------------------------------

/** What choosing a mount point's button or item does: one target. */
export interface MountAction {
  command?: string | null
  args?: unknown
  panel?: string | null
  insertText?: string | null
}

export interface TimelineItemContribution {
  id: string
  title: LocalizedText
  spec?: string | null
  panel?: string | null
}

export type ToolRenderPhase = "running" | "completed"

export interface ToolRendererContribution {
  id: string
  tools?: string[]
  kinds?: string[]
  phases?: ToolRenderPhase[]
}

export type SlashCommandScope = "any" | "workspace" | "conversation"

export interface SlashCommandContribution {
  id: string
  name: string
  title: LocalizedText
  description?: LocalizedText | null
  scope?: SlashCommandScope
}

export interface AttachmentSourceContribution {
  id: string
  title: LocalizedText
  icon?: string | null
  placeholder?: LocalizedText | null
}

export interface ComposerMenuItem {
  id: string
  title: LocalizedText
  action: MountAction
}

export interface ComposerActionContribution {
  id: string
  title: LocalizedText
  icon?: string | null
  action?: MountAction | null
  menu?: ComposerMenuItem[]
}

export type SessionActionPlacement = "header" | "menu"

export interface SessionActionContribution {
  id: string
  title: LocalizedText
  icon?: string | null
  placements?: SessionActionPlacement[]
  action: MountAction
}

export interface WorkspaceActionContribution {
  id: string
  title: LocalizedText
  icon?: string | null
  action: MountAction
}

export interface WorkspaceBadgeContribution {
  id: string
  title: LocalizedText
}

export interface FileViewerContribution {
  id: string
  title: LocalizedText
  patterns: string[]
  panel: string
  writable?: boolean
}

export interface SidebarViewContribution {
  id: string
  title: LocalizedText
  icon?: string | null
  panel: string
}

export type NewWorkspaceControl = "select" | "toggle" | "search"
export type NewWorkspaceTarget = "workspace" | "worktree"

export interface NewWorkspaceItemContribution {
  id: string
  title: LocalizedText
  description?: LocalizedText | null
  control: NewWorkspaceControl
  targets?: NewWorkspaceTarget[]
}

export interface UsageSourceContribution {
  id: string
  title: LocalizedText
  icon?: string | null
}

/** One extension's phase-two mount point declarations (snapshot). */
export interface MountDeclarations {
  timelineItems?: TimelineItemContribution[]
  toolRenderers?: ToolRendererContribution[]
  slashCommands?: SlashCommandContribution[]
  attachmentSources?: AttachmentSourceContribution[]
  composerActions?: ComposerActionContribution[]
  sessionActions?: SessionActionContribution[]
  workspaceActions?: WorkspaceActionContribution[]
  workspaceBadges?: WorkspaceBadgeContribution[]
  fileViewers?: FileViewerContribution[]
  sidebarViews?: SidebarViewContribution[]
  newWorkspaceItems?: NewWorkspaceItemContribution[]
  usageSources?: UsageSourceContribution[]
  /** Kind id → the spec read from the package (kinds declared with `spec`). */
  timelineSpecs?: { [kind: string]: PanelSpec }
}

/** A `contrib/request` kind (`extensions_contrib_request`). */
export type ContribKind =
  | "toolRender"
  | "slashCommand"
  | "attachmentSearch"
  | "attachmentResolve"
  | "workspaceBadges"
  | "newWorkspaceOptions"
  | "newWorkspaceApply"
  | "usageReport"

export interface ToolRenderCall {
  name?: string | null
  kind: string
  title: string
  status: string
  rawInput?: unknown
  rawInputTruncated?: boolean
  output?: string | null
  outputTruncated?: boolean
}

export interface ToolRenderInput {
  conversationId: string
  toolCallId: string
  phase: ToolRenderPhase
  tool: ToolRenderCall
}

export type ToolRenderResult =
  | { kind: "keep" }
  | { kind: "omit" }
  | { kind: "replace"; spec: PanelSpec }

export interface SlashCommandInput {
  args: string
  draft: string
  conversationId?: string | null
  folderId?: string | null
}

export type SlashCommandResult =
  | { kind: "clear" }
  | { kind: "insertText"; text: string }
  | { kind: "replaceDraft"; text: string }
  | { kind: "runCommand"; command: string; args?: unknown }
  | { kind: "openPanel"; panel: string }

export interface AttachmentSearchInput {
  query: string
  conversationId?: string | null
  folderId?: string | null
}

export interface AttachmentItem {
  id: string
  title: string
  description?: string | null
}

export interface AttachmentSearchResult {
  items: AttachmentItem[]
}

export interface AttachmentResolveInput {
  itemId: string
  conversationId?: string | null
  folderId?: string | null
}

export interface AttachmentResolveResult {
  name: string
  text: string
  mimeType?: string | null
}

export interface WorkspaceBadgesInput {
  folderIds: string[]
}

export interface WorkspaceBadge {
  text: string
  tone?: StatusBarTone
  tooltip?: string | null
}

export interface WorkspaceBadgesResult {
  badges: { [folderId: string]: WorkspaceBadge }
}

export interface NewWorkspaceDraft {
  target: NewWorkspaceTarget
  path?: string | null
  branch?: string | null
  baseRef?: string | null
  repositoryPath?: string | null
  values?: { [itemId: string]: unknown }
}

export interface NewWorkspaceOptionsInput {
  draft: NewWorkspaceDraft
  query?: string | null
}

export interface NewWorkspaceOption {
  value: unknown
  title: string
  description?: string | null
}

export interface NewWorkspaceOptionsResult {
  options: NewWorkspaceOption[]
}

export interface NewWorkspaceApplyInput {
  draft: NewWorkspaceDraft
  value: unknown
}

export interface NewWorkspacePatch {
  path?: string | null
  branch?: string | null
  baseRef?: string | null
}

export interface NewWorkspaceApplyResult {
  patch?: NewWorkspacePatch
}

export interface ExtensionUsageWindow {
  id: string
  label: string
  usedPercent: number
  resetsAt?: number | null
  durationMins?: number | null
}

export interface ExtensionUsageBalance {
  id: string
  label: string
  unit: string
  used?: number | null
  remaining?: number | null
  limit?: number | null
}

export interface ExtensionUsageAccount {
  id: string
  label: string
  plan?: string | null
  windows?: ExtensionUsageWindow[]
  balances?: ExtensionUsageBalance[]
}

export type UsageReportInput = Record<string, never>

export interface UsageReportResult {
  accounts: ExtensionUsageAccount[]
}

/** One extension item of a conversation's timeline. */
export interface TimelineItem {
  conversationId: string
  instance: InstanceId
  kind: string
  id: string
  data: unknown
  createdAt: number
  updatedAt: number
}

/** Payload of `extensions://timeline-changed`. */
export interface TimelineChanged {
  conversationId: string
}

/** `fileViewer/read`'s result (a file viewer frame panel's call). */
export interface FileViewerDocument {
  path: string
  content: string
  revision: number
  writable: boolean
}

export type FileViewerReadParams = Record<string, never>

/** `timelineItem/read`: a timeline item's frame panel reads its item
 *  (answered with a `TimelineItem`). */
export type TimelineItemReadParams = Record<string, never>

export interface FileViewerWriteParams {
  content: string
  baseRevision: number
  save?: boolean
}

export interface FileViewerWriteResult {
  revision: number
}
