import type {
  InstalledPlugin,
  PluginCapabilitySummary,
  PluginRiskLevel,
} from "./types"

export function pluginPanelKey(pluginId: string, panelId: string): string {
  return `${pluginId}:${panelId}`
}

export function getEnabledHostPlugins(
  plugins: InstalledPlugin[] | undefined
): InstalledPlugin[] {
  return plugins?.filter((plugin) => plugin.enabled) ?? []
}

export function getWorkspacePluginPanels(
  plugins: InstalledPlugin[] | undefined
) {
  return getEnabledHostPlugins(plugins).flatMap(({ manifest }) =>
    manifest.contributes.workspacePanels.map((panel) => ({
      key: pluginPanelKey(manifest.id, panel.id),
      pluginId: manifest.id,
      pluginName: manifest.name,
      panel,
    }))
  )
}

export function getPluginCommands(plugins: InstalledPlugin[] | undefined) {
  return getEnabledHostPlugins(plugins).flatMap(({ manifest }) =>
    manifest.contributes.commands.map((command) => ({
      key: `${manifest.id}:${command.id}`,
      pluginId: manifest.id,
      command,
    }))
  )
}

export function resolvePluginCapabilities(
  capabilities?: PluginCapabilitySummary
): PluginCapabilitySummary {
  const acpProviders = capabilities?.acpProviders ?? []
  const rawRisk: PluginRiskLevel = capabilities?.riskLevel ?? "standard"
  const riskLevel: PluginRiskLevel =
    rawRisk === "native" || acpProviders.length > 0 ? "native" : rawRisk
  return {
    riskLevel,
    hasServerRuntime: capabilities?.hasServerRuntime ?? false,
    hasClientUi: capabilities?.hasClientUi ?? false,
    serverMethods: capabilities?.serverMethods ?? [],
    lifecycleHooks: capabilities?.lifecycleHooks ?? [],
    writableFilePanels: capabilities?.writableFilePanels ?? [],
    modelTools: capabilities?.modelTools ?? [],
    acpProviders,
    servicesProvided: capabilities?.servicesProvided ?? [],
    servicesRequired: capabilities?.servicesRequired ?? [],
  }
}

export function hasExtendedCapabilities(
  capabilities: PluginCapabilitySummary
): boolean {
  return (
    capabilities.hasServerRuntime ||
    capabilities.hasClientUi ||
    capabilities.serverMethods.length > 0 ||
    capabilities.lifecycleHooks.length > 0 ||
    capabilities.writableFilePanels.length > 0 ||
    capabilities.modelTools.length > 0 ||
    capabilities.acpProviders.length > 0 ||
    capabilities.servicesProvided.length > 0 ||
    capabilities.servicesRequired.length > 0
  )
}
