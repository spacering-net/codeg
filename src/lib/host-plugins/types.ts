import type { Transport } from "@/lib/transport"

export const CATALOG_CHANGED = "host-plugins://changed"
export const ACTIVITY_CHANGED = "host-plugins://activity"
export const PLUGIN_EVENT = "host-plugins://event"
export const SETTINGS_CHANGED = "host-plugins://settings-changed"

export type WorkspacePanel = { id: string; title: string } & (
  | { view: "turnActivity" }
  | { view: "text"; text: string }
  | { view: "serverText"; method: string }
  | { view: "client" }
)

export type PluginClientSurfaceSlot = "sessionHeader" | "composer"

export interface PluginClientSurfaceContribution {
  id: string
  title: string
  slot: PluginClientSurfaceSlot
}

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

export interface PluginSettingsPanelContribution {
  id: string
  title: string
}

export interface PluginManifest {
  apiVersion?: number
  id: string
  name: string
  version: string
  server?: PluginServerDeclaration
  client?: PluginClientDeclaration
  settings?: PluginSettingsDeclaration
  contributes: {
    workspacePanels: WorkspacePanel[]
    commands: {
      id: string
      title: string
      action: PluginUiAction
    }[]
    hooks: { event: "session.turnCompleted"; action: "recordTurnActivity" }[]
    lifecycleHooks?: PluginLifecycleHookContribution[]
    settingsPanel?: PluginSettingsPanelContribution
    clientSurfaces?: PluginClientSurfaceContribution[]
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
