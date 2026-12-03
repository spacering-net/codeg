export type {
  AcpProviderCapabilitySummary,
  BoundHostTarget,
  InstalledPlugin,
  LifecycleHookSummary,
  PluginCapabilitySummary,
  PluginHostScope,
  PluginIndex,
  PluginIndexEntry,
  PluginIndexVersion,
  PluginInstallPreview,
  PluginManifest,
  PluginMutation,
  PluginRiskLevel,
  PluginSource,
  PluginTurn,
  PluginUpdateResult,
  WorkspacePanel,
} from "./types"

export {
  __resetHostScopeForTests,
  getCurrentHostSnapshot,
  getHostGeneration,
  getReadyHostTarget,
  isBoundHostCurrent,
  resolvePluginHostScope,
  subscribeHostTransportChange,
  useHostGeneration,
  useHostSnapshot,
  usePluginHostScope,
  useReadyHostTarget,
  useReadyHostTransport,
} from "./transport-scope"

export {
  invalidateHostPluginsCache,
  setHostPluginsCacheData,
  useHostPlugins,
  usePluginActivity,
  type ResourceSnapshot,
} from "./store"

export {
  StaleHostError,
  applyHostPlugin,
  confirmHostPluginInstall,
  fetchHostPluginIndex,
  isStaleHostError,
  previewHostPluginInstall,
  updateHostPlugin,
  useHostPluginActions,
} from "./api"

export {
  getEnabledHostPlugins,
  getPluginCommands,
  getWorkspacePluginPanels,
  hasExtendedCapabilities,
  pluginPanelKey,
  resolvePluginCapabilities,
} from "./selectors"
