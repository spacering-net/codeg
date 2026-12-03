import type { PluginThemePalette } from "@/lib/custom-style"
import type { Transport } from "@/lib/transport"

export const CATALOG_CHANGED = "host-plugins://changed"
export const ACTIVITY_CHANGED = "host-plugins://activity"
export const PLUGIN_EVENT = "host-plugins://event"
export const PLUGIN_LIFECYCLE_EVENT_CHANNEL = PLUGIN_EVENT
export const PLUGIN_PUBLISHED_EVENT_CHANNEL = "host-plugins://plugin-event"
export const SETTINGS_CHANGED = "host-plugins://settings-changed"
export const TIMELINE_CHANGED = "host-plugins://timeline"

export const MAX_PLUGIN_SCREENS = 16
export const MAX_PLUGIN_SIDEBAR_ITEMS = 16
export const MAX_PLUGIN_SIDEBAR_VIEWS = 16
export const MAX_PLUGIN_FILE_PANELS = 16
export const MAX_PLUGIN_FILE_PANEL_EXTENSIONS = 16
export const MAX_PLUGIN_FILE_READ_TEXT_BYTES = 64 * 1024
export const MAX_PLUGIN_FILE_WRITE_TEXT_BYTES = 64 * 1024
export const MAX_PLUGIN_WORKSPACE_ROW_BADGES = 16
export const MAX_WORKSPACE_ROW_BADGE_LABEL_CHARS = 32
export const WORKSPACE_ROW_BADGE_BATCH_SIZE = 64
export const MAX_WORKSPACE_ROW_BADGE_INPUT_BYTES = 64 * 1024
export const WORKSPACE_ROW_BADGE_MAX_CONCURRENCY = 2
export const WORKSPACE_ROW_BADGE_DEBOUNCE_MS = 150
export const MAX_PLUGIN_USAGE_SOURCES = 16
export const MAX_PLUGIN_NEW_WORKSPACE_ITEMS = 16
export const MAX_NEW_WORKSPACE_COMBOBOX_OPTIONS = 20
export const MAX_NEW_WORKSPACE_SELECT_OPTIONS = 32
export const MAX_NEW_WORKSPACE_REF_BYTES = 256
export const MAX_NEW_WORKSPACE_ROOT_PATH_BYTES = 1024
export const MAX_NEW_WORKSPACE_METADATA_KEYS = 16
export const MAX_NEW_WORKSPACE_METADATA_VALUE_BYTES = 512
export const MAX_NEW_WORKSPACE_METADATA_BYTES = 4 * 1024
export const MAX_PLUGIN_COMPOSER_INSERT_BYTES = 16 * 1024
export const MAX_PLUGIN_SLASH_COMMANDS = 16
export const MAX_PLUGIN_SLASH_COMMAND_NAME_LENGTH = 48
export const MAX_PLUGIN_SLASH_COMMAND_ARGS_BYTES = 8 * 1024
export const MAX_PLUGIN_SLASH_COMMAND_MESSAGE_CHARS = 512
export const MAX_PLUGIN_HEADER_ACTIONS = 16
export const MAX_PLUGIN_COMMANDS = 16
export const MAX_PLUGIN_COMMAND_KEYWORDS = 8
export const MAX_PLUGIN_COMMAND_KEYWORD_CHARS = 32
export const MAX_PLUGIN_ATTACHMENT_SOURCES = 16
export const MAX_PLUGIN_ATTACHMENT_ITEMS = 20
export const MAX_PLUGIN_ATTACHMENT_TEXT_BYTES = 16 * 1024
export const MAX_PLUGIN_COMPOSER_PILLS = 16
export const MAX_PLUGIN_SESSION_ACTIONS = 16
export const MAX_PLUGIN_INPUT_ACTIVITIES = 8
export const MAX_COMPOSER_PILL_MENU_ITEMS = 16
export const MAX_INPUT_ACTIVITY_TITLE_BYTES = 256
export const MAX_INPUT_ACTIVITY_DETAIL_BYTES = 1024
export const MAX_COMPOSER_ACTION_NOTICE_CHARS = 512
export const MAX_PLUGIN_TIMELINE_RENDERERS = 16
export const MAX_PLUGIN_TIMELINE_TRANSFORMERS = 16
export const MAX_TIMELINE_TRANSFORM_REPLACEMENTS = 4
export const MAX_TIMELINE_TRANSFORM_TOOL_NAMES = 16
export const MAX_TIMELINE_TRANSFORM_TOOL_NAME_BYTES = 128
export const MAX_TIMELINE_TRANSFORM_ITEM_BYTES = 64 * 1024
export const MAX_PLUGIN_MODEL_TOOLS = 16
export const MAX_PLUGIN_ACP_PROVIDERS = 4

export const WORKSPACE_ROW_BADGE_TONES = [
  "muted",
  "success",
  "warning",
  "danger",
  "info",
] as const

export type PluginWorkspaceRowBadgeTone =
  (typeof WORKSPACE_ROW_BADGE_TONES)[number]

export type PluginTextTranslations = Record<string, string>
export type PluginKeywordTranslations = Record<string, string[]>
export type LocalizedText = PluginTextTranslations

export type PluginSidebarItemPlacement = "header" | "footer"

export interface PluginWorkspaceRowBadgeContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  method: string
}

export interface ResolvedPluginWorkspaceRowBadgeDeclaration {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
  method: string
}

export interface WorkspaceRowBadgeFolderLike {
  id: number
  parent_id?: number | null
  git_branch?: string | null
  kind?: string | null
}

export interface WorkspaceRowBadgeInputItem {
  folderId: number
  parentFolderId: number | null
  branch: string | null
}

export interface WorkspaceRowBadgeInput {
  locale: string
  workspaces: WorkspaceRowBadgeInputItem[]
}

export interface ParsedWorkspaceRowBadgeEntry {
  label: string
  tone: PluginWorkspaceRowBadgeTone
}

export interface ResolvedWorkspaceRowBadge {
  key: string
  pluginId: string
  pluginName: string
  badgeId: string
  title: string
  folderId: number
  label: string
  tone: PluginWorkspaceRowBadgeTone
}

export interface PluginUsageSourceContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  provider?: string
  method: string
}

export interface ResolvedPluginUsageSource {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
  provider?: string
  method: string
}

export interface PluginUsageWindow {
  id: string
  label: string
  usedPercent: number
  resetsAt?: string
  durationSeconds?: number
}

export interface PluginUsageBalance {
  id: string
  label: string
  amount: string
  unit?: string
}

export interface PluginUsageDetail {
  label: string
  value: string
}

export interface PluginUsageProblem {
  kind: "expired" | "rejected" | "no_quota"
  detail?: string
  expiresAt?: string
  status?: number
}

export type PluginUsageReport =
  | {
      status: "available"
      planLabel?: string
      windows: PluginUsageWindow[]
      balances?: PluginUsageBalance[]
      details?: PluginUsageDetail[]
    }
  | { status: "unavailable"; problem: PluginUsageProblem }
  | { status: "error"; error: string }

export interface PluginUsageAccount {
  key: string
  label?: string
  harness?: string
  report: PluginUsageReport
}

export interface PluginUsageQueryResult {
  accounts: PluginUsageAccount[]
}

export interface PluginUsageSourceState {
  loading: boolean
  data?: PluginUsageQueryResult
  error?: string
}

export type NewWorkspaceTarget = "workspace" | "worktree" | "all"
export type NewWorkspaceFormTarget = Exclude<NewWorkspaceTarget, "all">
export type NewWorkspaceMetadataValue = string | number | boolean | null

export interface NewWorkspacePatch {
  branch?: string | null
  baseRef?: string | null
  rootPath?: string | null
  metadata?: Record<string, NewWorkspaceMetadataValue>
}

export interface NewWorkspaceOption {
  id: string
  label: string
  labelTranslations?: PluginTextTranslations
  description?: string
  descriptionTranslations?: PluginTextTranslations
  patch?: NewWorkspacePatch
}

export interface ResolvedNewWorkspaceOption {
  id: string
  label: string
  description?: string
  patch?: NewWorkspacePatch
}

type NewWorkspacePlaceholderFields = {
  placeholder?: string
  placeholderTranslations?: PluginTextTranslations
}

type NewWorkspaceToggleControl = {
  type: "toggle"
  defaultValue?: boolean
  onChangeMethod?: string
  enabledPatch?: NewWorkspacePatch
  disabledPatch?: NewWorkspacePatch
} & (
  | { onChangeMethod: string }
  | { enabledPatch: NewWorkspacePatch }
  | { disabledPatch: NewWorkspacePatch }
)

export type NewWorkspaceItemControl =
  | ({ type: "combobox"; searchMethod: string } & NewWorkspacePlaceholderFields)
  | ({
      type: "select"
    } & NewWorkspacePlaceholderFields &
      (
        | { options: NewWorkspaceOption[]; optionsMethod?: never }
        | { options?: never; optionsMethod: string }
      ))
  | NewWorkspaceToggleControl
  | { type: "action"; method: string }

export type NewWorkspaceControl = NewWorkspaceItemControl

export interface NewWorkspaceItemContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  description?: string
  descriptionTranslations?: PluginTextTranslations
  target?: NewWorkspaceTarget
  control: NewWorkspaceItemControl
}

export type ResolvedNewWorkspaceItemControl =
  | { type: "combobox"; searchMethod: string; placeholder?: string }
  | {
      type: "select"
      placeholder?: string
      options?: ResolvedNewWorkspaceOption[]
      optionsMethod?: string
    }
  | {
      type: "toggle"
      defaultValue: boolean
      onChangeMethod?: string
      enabledPatch?: NewWorkspacePatch
      disabledPatch?: NewWorkspacePatch
    }
  | { type: "action"; method: string }

export interface ResolvedPluginNewWorkspaceItem {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
  description?: string
  target: NewWorkspaceTarget
  control: ResolvedNewWorkspaceItemControl
}

export interface NewWorkspaceMethodInput {
  itemId: string
  target: NewWorkspaceFormTarget
  query?: string
  value?: boolean
  folderPath?: string
  baseRef?: string
  branch?: string
  metadata?: Record<string, NewWorkspaceMetadataValue>
  locale: string
}

export interface NewWorkspaceDraftState {
  branch?: string
  baseRef?: string
  rootPath?: string
  metadata: Record<string, Exclude<NewWorkspaceMetadataValue, null>>
}

export interface PluginThemeContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  light?: PluginThemePalette
  dark?: PluginThemePalette
}

export type PluginTheme = PluginThemeContribution

export interface ResolvedPluginTheme {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
  light?: PluginThemePalette
  dark?: PluginThemePalette
}

export interface PluginScreenContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
}

export type PluginScreen = PluginScreenContribution

export interface PluginSidebarItemContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  placement: PluginSidebarItemPlacement
  screenId: string
}

export type PluginSidebarItem = PluginSidebarItemContribution

export interface ResolvedPluginScreen {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
}

export interface ResolvedPluginSidebarItem {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
  placement: PluginSidebarItemPlacement
  screenId: string
  screenKey: string
  screenTitle: string
}

export interface PluginSidebarViewContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
}

export interface ResolvedPluginSidebarView {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
}

export interface PluginFilePanelContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  extensions: string[]
  writable?: boolean
}

export interface ResolvedPluginFilePanel {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
  extensions: string[]
  writable: boolean
}

export interface PluginFileReadTextResult {
  text: string
  truncated: boolean
  bufferRevision: number
}

export interface PluginFileWriteTextOptions {
  expectedRevision?: number
}

export interface PluginFileWriteTextResult {
  updated: true
  length: number
  bufferRevision: number
}

export type WorkspacePanel = {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
} & (
  | { view: "turnActivity" }
  | {
      view: "text"
      text: string
      textTranslations?: PluginTextTranslations
    }
  | { view: "serverText"; method: string }
  | { view: "client" }
)

export type PluginClientSurfaceSlot = "sessionHeader" | "composer"

export interface PluginClientSurfaceContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  slot: PluginClientSurfaceSlot
}

export interface PluginHostSurfaceContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
}

export interface ResolvedPluginHostSurface {
  id: string
  title: string
}

export type PluginSettingsSurfaceType =
  | "settingsPanel"
  | "pluginDetail"
  | "activationPanel"

export interface ResolvedPluginClientSurface {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
  slot: PluginClientSurfaceSlot
}

export interface HostPluginSessionContext {
  /** Workspace folder ID; `null` for folderless chat sessions/drafts. */
  folderId: number | null
  /** Persisted DB conversation ID when saved; `null` for unsent drafts. */
  conversationId: number | null
  /** Stable UI session identifier (e.g. tab ID or canvas context key) used to
   *  isolate drafts and sibling sessions. */
  sessionKey: string
}

export interface PluginComposerInsertResult {
  inserted: true
  length: number
}

export type PluginUiAction =
  | { type: "openWorkspacePanel"; panelId: string }
  | { type: "openScreen"; screenId: string }
  | { type: "callMethod"; method: string; input?: unknown }
  | {
      type: "insertText"
      text: string
      textTranslations?: PluginTextTranslations
    }
  | { type: "openClientSurface"; surfaceId: string }

export type PluginSlashCommandScope = "workspace" | "session"

export interface PluginSlashCommandContribution {
  name: string
  description: string
  descriptionTranslations?: PluginTextTranslations
  argumentHint?: string
  scope: PluginSlashCommandScope
  method: string
}

export interface ResolvedPluginSlashCommand {
  key: string
  pluginId: string
  pluginName: string
  name: string
  description: string
  argumentHint?: string
  scope: PluginSlashCommandScope
  method: string
}

export type PluginSlashCommandInput =
  | {
      name: string
      args: string
      folderId: number
      conversationId: null
    }
  | {
      name: string
      args: string
      folderId: number | null
      conversationId: number
    }

export type PluginSlashCommandOutput = null | { message: string }

export interface MatchedPluginSlashCommand {
  command: ResolvedPluginSlashCommand
  args: string
}

export type BuildPluginSlashCommandInputResult =
  | { ok: true; input: PluginSlashCommandInput }
  | { ok: false; reason: "outOfScope" | "argsTooLong" }

export type ParsePluginSlashCommandOutputResult =
  | { ok: true; message: string | null }
  | { ok: false }

export type PluginHeaderActionTarget =
  | { type: "openWorkspacePanel"; panelId: string }
  | { type: "openScreen"; screenId: string }
  | { type: "callMethod"; method: string }

export interface PluginHeaderActionContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  label?: string
  labelTranslations?: PluginTextTranslations
  action: PluginHeaderActionTarget
}

export interface ResolvedPluginHeaderAction {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
  label?: string
  action: PluginHeaderActionTarget
}

export type PluginCommandScope = "global" | "workspace" | "session"

export type PluginCommandAction =
  | { type: "openWorkspacePanel"; panelId: string }
  | { type: "openScreen"; screenId: string }
  | { type: "callMethod"; method: string }

export interface PluginCommandContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  description?: string
  descriptionTranslations?: PluginTextTranslations
  keywords?: string[]
  keywordsTranslations?: PluginKeywordTranslations
  scope?: PluginCommandScope
  action: PluginCommandAction
}

export interface ResolvedPluginCommand {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
  description?: string
  keywords: string[]
  scope: PluginCommandScope
  action: PluginCommandAction
}

export interface PluginCommandContext {
  folderId: number | null
  conversationId: number | null
}

export interface PluginAttachmentSourceContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  pickerTitle?: string
  pickerTitleTranslations?: PluginTextTranslations
  searchPlaceholder?: string
  searchPlaceholderTranslations?: PluginTextTranslations
  method: string
}

export interface ResolvedPluginAttachmentSource {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
  pickerTitle?: string
  searchPlaceholder?: string
  method: string
}

export interface PluginAttachmentSourceItem {
  id: string
  identifier?: string
  title: string
  subtitle?: string
  url?: string
  text: string
  resourceType?: string
}

export type ComposerContributionScope = "draft" | "session" | "all"
export type ComposerRuntimeScope = Exclude<ComposerContributionScope, "all">

export type ComposerPillLeafAction =
  | { type: "openWorkspacePanel"; panelId: string }
  | { type: "openClientSurface"; surfaceId: string }
  | { type: "openScreen"; screenId: string }
  | { type: "callMethod"; method: string }
  | {
      type: "insertText"
      text: string
      textTranslations?: PluginTextTranslations
    }

export type ResolvedComposerPillLeafAction =
  | { type: "openWorkspacePanel"; panelId: string }
  | {
      type: "openClientSurface"
      surfaceId: string
      slot: PluginClientSurfaceSlot
      surfaceTitle: string
    }
  | { type: "openScreen"; screenId: string }
  | { type: "callMethod"; method: string }
  | { type: "insertText"; text: string }

export interface ComposerPillMenuItem {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  action: ComposerPillLeafAction
}

export interface ResolvedComposerPillMenuItem {
  id: string
  title: string
  action: ResolvedComposerPillLeafAction
}

export type ComposerPillAction =
  | ComposerPillLeafAction
  | { type: "menu"; items: ComposerPillMenuItem[] }

export type ResolvedComposerPillAction =
  | ResolvedComposerPillLeafAction
  | { type: "menu"; items: ResolvedComposerPillMenuItem[] }

export interface ComposerPillContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  label?: string
  labelTranslations?: PluginTextTranslations
  description?: string
  descriptionTranslations?: PluginTextTranslations
  scope?: ComposerContributionScope
  action: ComposerPillAction
}

export interface ResolvedPluginComposerPill {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
  label?: string
  description?: string
  scope: ComposerContributionScope
  action: ResolvedComposerPillAction
}

export interface SessionActionContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  description?: string
  descriptionTranslations?: PluginTextTranslations
  scope?: ComposerContributionScope
  action: ComposerPillLeafAction
}

export interface ResolvedPluginSessionAction {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
  description?: string
  scope: ComposerContributionScope
  action: ResolvedComposerPillLeafAction
}

export interface InputActivityContribution {
  id: string
  title: string
  titleTranslations?: PluginTextTranslations
  method: string
  scope?: ComposerContributionScope
}

export interface ResolvedPluginInputActivity {
  key: string
  pluginId: string
  pluginName: string
  id: string
  title: string
  method: string
  scope: ComposerContributionScope
}

export type ComposerActionInput = {
  scope: ComposerRuntimeScope
  folderId: number | null
  conversationId: number | null
  locale: string
  itemId: string
} & (
  | { source: "composerPill"; menuItemId?: string }
  | { source: "sessionAction"; menuItemId?: never }
)

export interface ComposerActionResult {
  insertText?: string
  notice?: string
}

export interface InputActivityInput {
  activityId: string
  scope: ComposerRuntimeScope
  folderId: number | null
  conversationId: number | null
  locale: string
}

export type InputActivityResult = {
  visible: boolean
  tone?: "muted" | "warning"
  title: string
  detail?: string
} | null

export interface ValidatedInputActivity {
  visible: boolean
  tone: "muted" | "warning"
  title: string
  detail?: string
}

export interface ActivePluginInputActivity {
  key: string
  pluginId: string
  pluginName: string
  id: string
  tone: "muted" | "warning"
  title: string
  detail?: string
}

export type TimelineSourceType = "tool_call" | "assistant_message"

export type TimelineTransformPhase = "streaming" | "complete"

export type TimelineTransformer = {
  id: string
  rendererKind: string
  rendererVersion: number
  method: string
} & (
  | {
      itemType: "tool_call"
      toolNames?: string[]
      toolNamePrefixes?: string[]
    }
  | {
      itemType: "assistant_message"
      toolNames?: never
      toolNamePrefixes?: never
    }
)

export interface ResolvedPluginTimelineTransformer {
  key: string
  pluginId: string
  pluginName: string
  id: string
  itemType: TimelineSourceType
  toolNames?: string[]
  toolNamePrefixes?: string[]
  rendererKind: string
  rendererVersion: number
  rendererTitle: string
  method: string
}

export interface TimelineSourceItem {
  id: string
  toolName?: string
  status?: string
  rawInput?: unknown
  rawOutput?: unknown
  text?: string
}

export interface TimelineTransformRequest {
  pluginId: string
  transformerId: string
  itemType: TimelineSourceType
  phase: TimelineTransformPhase
  conversationId?: number | null
  locale?: string
  item: TimelineSourceItem
}

export interface TimelineReplacement {
  id?: string
  kind: string
  version: number
  data: unknown
}

export type TimelineTransformResult =
  | { action: "keep" }
  | { action: "omit" }
  | { action: "replace"; items: TimelineReplacement[] }

export type PluginTimelineTransformOutcome =
  | { action: "keep" }
  | {
      action: "omit"
      pluginId: string
      transformerId: string
    }
  | {
      action: "replace"
      pluginId: string
      pluginName: string
      transformerId: string
      rendererKind: string
      rendererVersion: number
      rendererTitle: string
      items: TimelineReplacement[]
    }

export interface PluginTimelineRendererContribution {
  kind: string
  version: number
  title: string
  titleTranslations?: PluginTextTranslations
  dataSchema?: boolean | Record<string, unknown>
}

export interface ResolvedPluginTimelineRenderer {
  key: string
  pluginId: string
  pluginName: string
  kind: string
  version: number
  title: string
}

export interface PluginTimelineItem {
  id: string
  pluginId: string
  conversationId: number
  kind: string
  version: number
  data: unknown
  updatedAt: string
  /** Monotonic host sequence number used to drop stale out-of-order upserts (P1-7). */
  seq?: number
}

export interface TimelineSnapshot {
  items: PluginTimelineItem[]
  /** Authoritative monotonic host sequence number at which this list snapshot was taken (P1-7). */
  seq: number
}

export interface PluginTimelineChangedEvent {
  conversationId: number
  upserted?: PluginTimelineItem[]
  removedIds?: string[]
  fullReload?: boolean
  /** Monotonic host sequence number for this incremental batch (P1-7). */
  seq?: number
}

export type PluginTimelineEvent =
  | PluginTimelineChangedEvent
  | { conversationId: number; pluginId: string; item: PluginTimelineItem }
  | { conversationId: null; pluginId: string; item: null }
  | number

export type PluginRiskLevel = "standard" | "elevated" | "native"

export interface LifecycleHookSummary {
  event: string
  blocking: boolean
}

export interface AcpProviderCapabilitySummary {
  id: string
  name: string
  distribution: string
  specSummary: string
  args: string[]
  envKeys: string[]
  sha256?: string
}

export interface PluginCapabilitySummary {
  riskLevel: PluginRiskLevel
  hasServerRuntime: boolean
  hasClientUi: boolean
  serverMethods: string[]
  lifecycleHooks: LifecycleHookSummary[]
  writableFilePanels: string[]
  modelTools: string[]
  acpProviders: AcpProviderCapabilitySummary[]
  servicesProvided: string[]
  servicesRequired: string[]
}

export type PluginSource =
  | { type: "directory"; path: string }
  | { type: "gitHub"; repository: string; commit: string; directory?: string }
  | {
      type: "npm"
      package: string
      version: string
      registry?: "npm" | "mirror"
    }

export interface PluginRpcSchema {
  input?: Record<string, unknown>
  output?: Record<string, unknown>
}

export interface PluginServerMethodSpec {
  name?: string
  method?: string
  id?: string
  inputSchema?: Record<string, unknown>
  outputSchema?: Record<string, unknown>
}

export interface PluginServerDeclaration {
  entry: string
  methods: (string | PluginServerMethodSpec)[]
  rpc?: Record<string, PluginRpcSchema>
}

export interface PluginClientDeclaration {
  entry: string
  surfaces?: PluginClientSurfaceContribution[]
}

export interface PluginSettingsMigration {
  fromVersion: number
  toVersion: number
  method?: string
}

export interface PluginSettingsDeclaration {
  version?: number
  schema: Record<string, unknown>
  defaults: Record<string, unknown>
  migrate?: boolean
  migrations?: PluginSettingsMigration[]
}

export interface PluginLifecycleHookContribution {
  event: string
  method: string
}

export interface PluginModelToolContribution {
  id: string
  description: string
  method: string
}

export type PluginAcpProviderDistributionKind = "npx" | "uvx" | "binary"

export interface PluginAcpProviderLaunchOptions {
  args?: string[]
  env?: Record<string, string>
}

export interface PluginAcpProviderNpxSpec extends PluginAcpProviderLaunchOptions {
  package: string
  cmd?: string
  node_required?: string
}

export interface PluginAcpProviderUvxSpec extends PluginAcpProviderLaunchOptions {
  package: string
  cmd?: string
  uv_required?: string
  python?: string
}

export type PluginAcpProviderPlatform =
  | "darwin-aarch64"
  | "darwin-x86_64"
  | "linux-aarch64"
  | "linux-x86_64"
  | "windows-aarch64"
  | "windows-x86_64"

export type PluginAcpProviderBinaryPlatformSpec =
  PluginAcpProviderLaunchOptions & {
    cmd: string
    /** Required 64-character hexadecimal SHA-256 checksum (P0-2). */
    sha256: string
  } & ({ archive: string; url?: never } | { url: string; archive?: never })

export interface PluginAcpProviderSpec {
  npx?: PluginAcpProviderNpxSpec
  uvx?: PluginAcpProviderUvxSpec
  binary?: Partial<
    Record<PluginAcpProviderPlatform, PluginAcpProviderBinaryPlatformSpec>
  >
}

export type PluginAcpProviderContribution = {
  id: string
  name: string
  nameTranslations?: PluginTextTranslations
  description?: string
  descriptionTranslations?: PluginTextTranslations
} & (
  | {
      distributionKind: "npx"
      spec: PluginAcpProviderSpec & { npx: PluginAcpProviderNpxSpec }
    }
  | {
      distributionKind: "uvx"
      spec: PluginAcpProviderSpec & { uvx: PluginAcpProviderUvxSpec }
    }
  | {
      distributionKind: "binary"
      spec: PluginAcpProviderSpec & {
        binary: NonNullable<PluginAcpProviderSpec["binary"]>
      }
    }
)

export interface PluginServiceContract {
  name: string
  version: number
  methods: string[]
  description?: string
  descriptionTranslations?: PluginTextTranslations
}

export interface PluginServiceDependency {
  service: string
  /** Defaults to 1. */
  minVersion?: number
  /** A strong dependency requires an enabled provider at activation time. */
  optional?: boolean
  /**
   * Optional pinned provider plugin ID (P1-5). When set, the host only allows
   * this exact plugin ID to satisfy the service dependency.
   */
  providerPluginId?: string
}

export interface PluginServicesManifest {
  provides?: PluginServiceContract[]
  requires?: PluginServiceDependency[]
}

export type PluginEventScope = "host" | "workspace" | "session"

export interface PluginEventContract {
  name: string
  /** Defaults to host. */
  scope?: PluginEventScope
  payloadSchema?: boolean | Record<string, unknown>
  description?: string
  descriptionTranslations?: PluginTextTranslations
}

export interface PluginEventsManifest {
  publishes?: PluginEventContract[]
}

export type PluginPublishedEvent<Payload = unknown> = Readonly<
  {
    pluginId: string
    event: string
    payload: Payload
    /** UTC RFC 3339 timestamp assigned by the host. */
    emittedAt: string
  } & (
    | { scope: "host"; folderId: null; conversationId: null }
    | { scope: "workspace"; folderId: number; conversationId: null }
    | { scope: "session"; folderId: number | null; conversationId: number }
  )
>

export interface PluginClientLifecycleEvent {
  readonly pluginId: string
  readonly event: string
  readonly folderId: number | null
  readonly conversationId: number | null
  readonly data: unknown
}

export type PluginEvent = PluginClientLifecycleEvent | PluginPublishedEvent

export interface PluginSurfaceEventTarget {
  pluginId: string
  folderId?: number | null
  conversationId?: number | null
}

export type PluginSettingsPanelContribution = PluginHostSurfaceContribution

export interface PluginManifest {
  apiVersion?: number
  id: string
  name: string
  nameTranslations?: PluginTextTranslations
  version: string
  services?: PluginServicesManifest
  events?: PluginEventsManifest
  server?: PluginServerDeclaration
  client?: PluginClientDeclaration
  settings?: PluginSettingsDeclaration
  contributes: {
    workspacePanels: WorkspacePanel[]
    commands: PluginCommandContribution[]
    hooks: { event: "session.turnCompleted"; action: "recordTurnActivity" }[]
    lifecycleHooks?: PluginLifecycleHookContribution[]
    settingsPanel?: PluginHostSurfaceContribution
    pluginDetail?: PluginHostSurfaceContribution
    activationPanel?: PluginHostSurfaceContribution
    clientSurfaces?: PluginClientSurfaceContribution[]
    themes?: PluginThemeContribution[]
    screens?: PluginScreenContribution[]
    sidebarItems?: PluginSidebarItemContribution[]
    sidebarViews?: PluginSidebarViewContribution[]
    filePanels?: PluginFilePanelContribution[]
    workspaceBadges?: PluginWorkspaceRowBadgeContribution[]
    workspaceRowBadges?: PluginWorkspaceRowBadgeContribution[]
    usageSources?: PluginUsageSourceContribution[]
    newWorkspaceItems?: NewWorkspaceItemContribution[]
    slashCommands?: PluginSlashCommandContribution[]
    headerActions?: PluginHeaderActionContribution[]
    attachmentSources?: PluginAttachmentSourceContribution[]
    composerPills?: ComposerPillContribution[]
    sessionActions?: SessionActionContribution[]
    inputActivities?: InputActivityContribution[]
    timelineRenderers?: PluginTimelineRendererContribution[]
    timelineTransformers?: TimelineTransformer[]
    modelTools?: PluginModelToolContribution[]
    acpProviders?: PluginAcpProviderContribution[]
  }
}

export type HostPluginManifest = PluginManifest

export interface InstalledPlugin {
  enabled: boolean
  source?: PluginSource
  manifest: PluginManifest
  capabilities?: PluginCapabilitySummary
  /** True when the host requires explicit human capability review before enabling (P1-3). */
  requiresReview?: boolean
  /** Host-computed capability/manifest review fingerprint bound to `setEnabled` acknowledgment (P1-3). */
  reviewFingerprint?: string
  /** Optional host install timestamp used to detect plugin reinstalls across generations (P1-2). */
  installedAt?: string
  /** Persisted monotonic host generation incremented on every install/enable/disable/update (P1-2). */
  activationGeneration?: number
}

export type PluginMutation =
  | { type: "install"; manifest: string }
  | {
      type: "setEnabled"
      id: string
      enabled: boolean
      /** Set true after the user confirms the capability review dialog (P1-3). */
      reviewAcknowledged?: boolean
      /** Review fingerprint observed in the dialog to bind approval to the reviewed manifest (P1-3). */
      reviewFingerprint?: string
    }
  | { type: "remove"; id: string }

export interface PluginInstallPreview {
  ticket: string
  manifest: InstalledPlugin["manifest"]
  /** Present for source installs; omitted or null for local JSON manifest previews (`host_plugins_preview_manifest`). */
  source?: NonNullable<InstalledPlugin["source"]> | null
  capabilities?: PluginCapabilitySummary
}

export interface PluginUpdateResult {
  updated: boolean
  version: string
  disabledForUpdate?: boolean
}

export type PluginSettingsRequest =
  | { type: "read" }
  | { type: "save"; revision: number; value: unknown }

export interface PluginSettingsSnapshot {
  version?: number
  revision: number
  value: unknown
}

export interface PluginLifecycleEvent {
  pluginId: string
  event: string
  folderId?: number | null
  conversationId?: number | null
  data: unknown
}

export interface PluginSettingsChangedEvent {
  pluginId: string
  revision: number
}

export interface PluginTurn {
  timestamp: string
  agentType: string
  stopReason: string
}

export interface PluginIndex {
  apiVersion: number
  plugins: PluginIndexEntry[]
}

export interface PluginIndexEntry {
  id: string
  name: string
  description: string
  versions: PluginIndexVersion[]
}

export interface PluginIndexVersion {
  version: string
  source: string
  registry: "npm" | "mirror"
}

export interface PluginHostScope {
  /** Storage/host scope identifying the connected host (e.g. "local" or "remote:5"). */
  scopeKey: string
  /** True only when the active transport matches the window's target host. */
  transportReady: boolean
}

export interface BoundHostTarget {
  transport: Transport
  generation: number
}
