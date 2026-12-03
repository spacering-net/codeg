import type { PluginThemePalette } from "@/lib/custom-style"
import type { Transport } from "@/lib/transport"

export const CATALOG_CHANGED = "host-plugins://changed"
export const ACTIVITY_CHANGED = "host-plugins://activity"
export const PLUGIN_EVENT = "host-plugins://event"
export const SETTINGS_CHANGED = "host-plugins://settings-changed"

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
  | { type: "insertText"; text: string }
  | { type: "openClientSurface"; surfaceId: string }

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

export interface PluginServerDeclaration {
  entry: string
  methods: string[]
  rpc?: Record<string, PluginRpcSchema>
}

export interface PluginClientDeclaration {
  entry: string
}

export interface PluginSettingsDeclaration {
  version: number
  schema: Record<string, unknown>
  defaults: Record<string, unknown>
  migrate?: boolean
}

export interface PluginLifecycleHookContribution {
  event: string
  method: string
}

export type PluginSettingsPanelContribution = PluginHostSurfaceContribution

export interface PluginManifest {
  apiVersion?: number
  id: string
  name: string
  nameTranslations?: PluginTextTranslations
  version: string
  server?: PluginServerDeclaration
  client?: PluginClientDeclaration
  settings?: PluginSettingsDeclaration
  contributes: {
    workspacePanels: WorkspacePanel[]
    commands: {
      id: string
      title: string
      titleTranslations?: PluginTextTranslations
      action: PluginUiAction
    }[]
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
  }
}

export interface InstalledPlugin {
  enabled: boolean
  source?: PluginSource
  manifest: PluginManifest
  capabilities?: PluginCapabilitySummary
}

export type PluginMutation =
  | { type: "install"; manifest: string }
  | { type: "setEnabled"; id: string; enabled: boolean }
  | { type: "remove"; id: string }

export interface PluginInstallPreview {
  ticket: string
  manifest: InstalledPlugin["manifest"]
  source: NonNullable<InstalledPlugin["source"]>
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
