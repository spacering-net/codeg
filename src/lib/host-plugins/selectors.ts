import { resolvePluginText } from "./localization"
import { formatServiceDependencyLabel } from "./services"
import {
  MAX_PLUGIN_COMPOSER_INSERT_BYTES,
  MAX_PLUGIN_SCREENS,
  MAX_PLUGIN_SIDEBAR_ITEMS,
  type AcpProviderCapabilitySummary,
  type HostPluginSessionContext,
  type InstalledPlugin,
  type PluginAcpProviderContribution,
  type PluginCapabilitySummary,
  type PluginClientSurfaceSlot,
  type PluginManifest,
  type PluginRiskLevel,
  type PluginSettingsSurfaceType,
  type PluginSidebarItemPlacement,
  type ResolvedPluginClientSurface,
  type ResolvedPluginHostSurface,
  type ResolvedPluginScreen,
  type ResolvedPluginSidebarItem,
} from "./types"

export function pluginPanelKey(pluginId: string, panelId: string): string {
  return `${pluginId}:${panelId}`
}

export function pluginClientSurfaceKey(
  pluginId: string,
  surfaceId: string
): string {
  return `${pluginId}:${surfaceId}`
}

export function pluginScreenKey(pluginId: string, screenId: string): string {
  return `${pluginId}:${screenId}`
}

export function pluginSidebarItemKey(pluginId: string, itemId: string): string {
  return `${pluginId}:${itemId}`
}

export function extractPluginServerMethodName(entry: unknown): string | null {
  if (typeof entry === "string") {
    const trimmed = entry.trim()
    return trimmed.length > 0 ? trimmed : null
  }
  if (entry && typeof entry === "object" && !Array.isArray(entry)) {
    const record = entry as Record<string, unknown>
    for (const key of ["name", "method", "id"] as const) {
      const value = record[key]
      if (typeof value === "string") {
        const trimmed = value.trim()
        if (trimmed.length > 0) return trimmed
      }
    }
  }
  return null
}

/**
 * Return the normalized declared server method names from a plugin manifest,
 * supporting both plain string names and structured `{ name/method, inputSchema?, outputSchema? }`
 * method declarations (P1-1).
 */
export function getPluginServerMethodNames(
  manifest?: Partial<PluginManifest> | null
): string[] {
  const methods = manifest?.server?.methods
  if (!Array.isArray(methods) || methods.length === 0) return []
  const seen = new Set<string>()
  const names: string[] = []
  for (const entry of methods) {
    const name = extractPluginServerMethodName(entry)
    if (name && !seen.has(name)) {
      seen.add(name)
      names.push(name)
    }
  }
  return names
}

export function resolvePluginHostSurface(
  plugin: InstalledPlugin,
  type: PluginSettingsSurfaceType,
  locale?: string
): ResolvedPluginHostSurface | null {
  if (!plugin.enabled || !plugin.manifest.client?.entry?.trim()) return null
  const surface = plugin.manifest.contributes[type]
  if (!surface) return null
  const id = surface.id.trim()
  const title = resolvePluginText(
    surface.title,
    surface.titleTranslations,
    locale
  ).trim()
  if (!id || !title) return null
  return { id, title }
}

export function selectPluginClientSurfaces(
  plugins: readonly InstalledPlugin[] | undefined,
  slot: PluginClientSurfaceSlot,
  locale?: string
): ResolvedPluginClientSurface[] {
  if (!plugins?.length) return []
  const items: ResolvedPluginClientSurface[] = []
  const seen = new Set<string>()
  for (const plugin of plugins) {
    if (!plugin.enabled || !plugin.manifest.client?.entry?.trim()) continue
    const surfaces = plugin.manifest.contributes.clientSurfaces
    if (!surfaces?.length) continue
    const pluginName = resolvePluginText(
      plugin.manifest.name,
      plugin.manifest.nameTranslations,
      locale
    ).trim()
    for (const surface of surfaces) {
      if (surface.slot !== slot) continue
      const id = surface.id.trim()
      const title = resolvePluginText(
        surface.title,
        surface.titleTranslations,
        locale
      ).trim()
      if (!id || !title) continue
      const key = pluginClientSurfaceKey(plugin.manifest.id, id)
      if (seen.has(key)) continue
      seen.add(key)
      items.push({
        key,
        pluginId: plugin.manifest.id,
        pluginName: pluginName || plugin.manifest.id,
        id,
        title,
        slot: surface.slot,
      })
    }
  }
  return items
}

export function resolvePluginScreensForPlugin(
  plugin: InstalledPlugin,
  locale?: string
): ResolvedPluginScreen[] {
  if (!plugin.enabled || !plugin.manifest.client?.entry?.trim()) return []
  const screens = plugin.manifest.contributes?.screens
  if (!screens?.length) return []
  const pluginName =
    resolvePluginText(
      plugin.manifest.name,
      plugin.manifest.nameTranslations,
      locale
    ).trim() || plugin.manifest.id
  const items: ResolvedPluginScreen[] = []
  const seenIds = new Set<string>()
  for (const screen of screens) {
    if (items.length >= MAX_PLUGIN_SCREENS) break
    const id = screen.id.trim()
    const title = resolvePluginText(
      screen.title,
      screen.titleTranslations,
      locale
    ).trim()
    if (!id || !title || seenIds.has(id)) continue
    seenIds.add(id)
    items.push({
      key: pluginScreenKey(plugin.manifest.id, id),
      pluginId: plugin.manifest.id,
      pluginName,
      id,
      title,
    })
  }
  return items
}

export function selectPluginScreens(
  plugins: readonly InstalledPlugin[] | undefined,
  locale?: string
): ResolvedPluginScreen[] {
  if (!plugins?.length) return []
  const items: ResolvedPluginScreen[] = []
  const seenPlugins = new Set<string>()
  for (const plugin of plugins) {
    if (seenPlugins.has(plugin.manifest.id)) continue
    seenPlugins.add(plugin.manifest.id)
    items.push(...resolvePluginScreensForPlugin(plugin, locale))
  }
  return items
}

export function resolvePluginScreen(
  plugins: readonly InstalledPlugin[] | undefined,
  pluginId: string,
  screenId: string,
  locale?: string
): ResolvedPluginScreen | null {
  if (!plugins?.length) return null
  const normalizedPluginId = pluginId.trim()
  const normalizedScreenId = screenId.trim()
  if (!normalizedPluginId || !normalizedScreenId) return null
  const plugin = plugins.find((item) => item.manifest.id === normalizedPluginId)
  if (!plugin) return null
  const screens = resolvePluginScreensForPlugin(plugin, locale)
  return screens.find((item) => item.id === normalizedScreenId) ?? null
}

export function selectPluginSidebarItems(
  plugins: readonly InstalledPlugin[] | undefined,
  placement?: PluginSidebarItemPlacement,
  locale?: string
): ResolvedPluginSidebarItem[] {
  if (!plugins?.length) return []
  const items: ResolvedPluginSidebarItem[] = []
  const seenPlugins = new Set<string>()
  for (const plugin of plugins) {
    if (seenPlugins.has(plugin.manifest.id)) continue
    seenPlugins.add(plugin.manifest.id)
    if (!plugin.enabled || !plugin.manifest.client?.entry?.trim()) continue
    const sidebarItems = plugin.manifest.contributes?.sidebarItems
    if (!sidebarItems?.length) continue
    const pluginScreens = resolvePluginScreensForPlugin(plugin, locale)
    if (pluginScreens.length === 0) continue
    const screensById = new Map(pluginScreens.map((s) => [s.id, s]))
    const seenItemIds = new Set<string>()
    let pluginValidCount = 0
    for (const item of sidebarItems) {
      if (pluginValidCount >= MAX_PLUGIN_SIDEBAR_ITEMS) break
      const id = item.id.trim()
      const title = resolvePluginText(
        item.title,
        item.titleTranslations,
        locale
      ).trim()
      const screenId = item.screenId.trim()
      if (!id || !title || !screenId) continue
      if (item.placement !== "header" && item.placement !== "footer") continue
      if (seenItemIds.has(id)) continue
      // Only allow routing to a screen declared by the SAME plugin.
      const targetScreen = screensById.get(screenId)
      if (!targetScreen) continue
      seenItemIds.add(id)
      pluginValidCount += 1
      if (placement && item.placement !== placement) continue
      items.push({
        key: pluginSidebarItemKey(plugin.manifest.id, id),
        pluginId: plugin.manifest.id,
        pluginName: targetScreen.pluginName,
        id,
        title,
        placement: item.placement,
        screenId: targetScreen.id,
        screenKey: targetScreen.key,
        screenTitle: targetScreen.title,
      })
    }
  }
  return items
}

export function hostPluginSessionScopeKey(
  context: HostPluginSessionContext
): string {
  return `${context.folderId ?? "none"}:${context.conversationId ?? "draft"}:${context.sessionKey}`
}

const utf8Encoder = new TextEncoder()

export function validatePluginComposerInsertPayload(payload: unknown): string {
  if (
    !payload ||
    typeof payload !== "object" ||
    !("type" in payload) ||
    payload.type !== "insertText" ||
    !("text" in payload) ||
    typeof payload.text !== "string"
  ) {
    throw new Error("Invalid composer insertion payload")
  }
  const normalized = payload.text.replace(/\r\n?/g, "\n")
  if (normalized.length === 0) {
    throw new Error("Composer text must be non-empty")
  }
  if (normalized.includes("\0")) {
    throw new Error("Composer text contains unsupported control characters")
  }
  if (
    utf8Encoder.encode(normalized).byteLength > MAX_PLUGIN_COMPOSER_INSERT_BYTES
  ) {
    throw new Error("Composer text exceeds 16 KiB limit")
  }
  return normalized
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

function summarizeAcpProvider(
  provider: PluginAcpProviderContribution
): AcpProviderCapabilitySummary {
  const distribution = provider.distributionKind
  let specSummary = ""
  let args: string[] = []
  const envKeySet = new Set<string>()
  const sha256Set = new Set<string>()

  if (distribution === "npx" && provider.spec?.npx) {
    const npx = provider.spec.npx
    specSummary = npx.cmd ? `${npx.package} (${npx.cmd})` : npx.package
    args = Array.isArray(npx.args)
      ? npx.args.filter((a) => typeof a === "string")
      : []
    if (npx.env && typeof npx.env === "object") {
      for (const key of Object.keys(npx.env)) envKeySet.add(key)
    }
  } else if (distribution === "uvx" && provider.spec?.uvx) {
    const uvx = provider.spec.uvx
    specSummary = uvx.cmd ? `${uvx.package} (${uvx.cmd})` : uvx.package
    args = Array.isArray(uvx.args)
      ? uvx.args.filter((a) => typeof a === "string")
      : []
    if (uvx.env && typeof uvx.env === "object") {
      for (const key of Object.keys(uvx.env)) envKeySet.add(key)
    }
  } else if (distribution === "binary" && provider.spec?.binary) {
    const entries = Object.entries(provider.spec.binary).filter(
      ([, spec]) => spec != null && typeof spec === "object"
    )
    specSummary = entries
      .map(([platform, spec]) => {
        const archive = spec!.archive ?? spec!.url ?? spec!.cmd
        return `${platform}: ${archive}`
      })
      .join(", ")
    const argList: string[] = []
    for (const [, spec] of entries) {
      if (Array.isArray(spec!.args)) {
        for (const a of spec!.args) {
          if (typeof a === "string" && !argList.includes(a)) argList.push(a)
        }
      }
      if (spec!.env && typeof spec!.env === "object") {
        for (const key of Object.keys(spec!.env)) envKeySet.add(key)
      }
      if (typeof spec!.sha256 === "string" && spec!.sha256.trim()) {
        sha256Set.add(spec!.sha256.trim())
      }
    }
    args = argList
  }

  return {
    id: provider.id,
    name: provider.name,
    distribution,
    specSummary: specSummary || provider.id,
    args,
    envKeys: [...envKeySet].sort(),
    ...(sha256Set.size > 0 ? { sha256: [...sha256Set].join(", ") } : {}),
  }
}

export function extractAcpProviderCapabilities(
  manifest?: Partial<PluginManifest> | null
): AcpProviderCapabilitySummary[] {
  const providers = manifest?.contributes?.acpProviders
  if (!Array.isArray(providers) || providers.length === 0) return []
  return providers
    .filter(
      (provider): provider is PluginAcpProviderContribution =>
        provider != null &&
        typeof provider === "object" &&
        typeof provider.id === "string" &&
        typeof provider.name === "string" &&
        (provider.distributionKind === "npx" ||
          provider.distributionKind === "uvx" ||
          provider.distributionKind === "binary")
    )
    .map(summarizeAcpProvider)
}

export function resolvePluginCapabilities(
  capabilities?: PluginCapabilitySummary,
  manifest?: Partial<PluginManifest> | null
): PluginCapabilitySummary {
  const acpProviders =
    capabilities?.acpProviders && capabilities.acpProviders.length > 0
      ? capabilities.acpProviders
      : extractAcpProviderCapabilities(manifest)
  const rawRisk: PluginRiskLevel = capabilities?.riskLevel ?? "standard"
  const riskLevel: PluginRiskLevel =
    rawRisk === "native" || acpProviders.length > 0 ? "native" : rawRisk
  return {
    riskLevel,
    hasServerRuntime:
      capabilities?.hasServerRuntime ?? Boolean(manifest?.server?.entry),
    hasClientUi: capabilities?.hasClientUi ?? Boolean(manifest?.client?.entry),
    serverMethods:
      capabilities?.serverMethods ?? getPluginServerMethodNames(manifest),
    lifecycleHooks: capabilities?.lifecycleHooks ?? [],
    writableFilePanels: capabilities?.writableFilePanels ?? [],
    modelTools:
      capabilities?.modelTools ??
      manifest?.contributes?.modelTools?.map((tool) => tool.id) ??
      [],
    acpProviders,
    servicesProvided:
      capabilities?.servicesProvided && capabilities.servicesProvided.length > 0
        ? capabilities.servicesProvided
        : (manifest?.services?.provides?.map(
            (service) => `${service.name} v${service.version}`
          ) ?? []),
    servicesRequired:
      capabilities?.servicesRequired && capabilities.servicesRequired.length > 0
        ? capabilities.servicesRequired
        : (manifest?.services?.requires?.map(formatServiceDependencyLabel) ??
          []),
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
