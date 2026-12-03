import type { Transport } from "@/lib/transport"

export type WorkspacePanel = { id: string; title: string } & (
  | { view: "turnActivity" }
  | { view: "text"; text: string }
)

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

export interface PluginManifest {
  id: string
  name: string
  version: string
  contributes: {
    workspacePanels: WorkspacePanel[]
    commands: {
      id: string
      title: string
      action: { type: "openWorkspacePanel"; panelId: string }
    }[]
    hooks: { event: "session.turnCompleted"; action: "recordTurnActivity" }[]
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
