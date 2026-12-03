import {
  parsePluginThemePalette,
  parseStoredPluginThemeMap,
} from "@/lib/custom-style"
import { resolvePluginText } from "./localization"
import type { InstalledPlugin, ResolvedPluginTheme } from "./types"

export function pluginThemeKey(pluginId: string, themeId: string): string {
  return `${pluginId}:${themeId}`
}

export function selectPluginThemes(
  plugins: readonly InstalledPlugin[] | undefined,
  locale?: string
): ResolvedPluginTheme[] {
  if (!plugins?.length) return []
  const items: ResolvedPluginTheme[] = []
  const seen = new Set<string>()
  for (const plugin of plugins) {
    if (!plugin.enabled) continue
    const themes = plugin.manifest.contributes?.themes
    if (!themes?.length) continue
    const pluginName = resolvePluginText(
      plugin.manifest.name,
      plugin.manifest.nameTranslations,
      locale
    ).trim()
    for (const theme of themes) {
      const id = theme.id.trim()
      const title = resolvePluginText(
        theme.title,
        theme.titleTranslations,
        locale
      ).trim()
      if (!id || !title) continue
      const light = parsePluginThemePalette(theme.light)
      const dark = parsePluginThemePalette(theme.dark)
      if (!light || !dark) continue
      const hasLight = Object.keys(light).length > 0
      const hasDark = Object.keys(dark).length > 0
      if (!hasLight && !hasDark) continue
      const key = pluginThemeKey(plugin.manifest.id, id)
      if (seen.has(key)) continue
      seen.add(key)
      items.push({
        key,
        pluginId: plugin.manifest.id,
        pluginName: pluginName || plugin.manifest.id,
        id,
        title,
        ...(hasLight ? { light } : {}),
        ...(hasDark ? { dark } : {}),
      })
    }
  }
  return items
}

export function readScopedPluginThemeSelection(
  raw: string | null | undefined,
  scopeKey: string
): string | null {
  const map = parseStoredPluginThemeMap(raw)
  return map[scopeKey] ?? null
}

export function updateScopedPluginThemeMap(
  prev: Record<string, string>,
  scopeKey: string,
  nextKey: string | null
): Record<string, string> {
  const normalized = nextKey?.trim() || null
  const current = prev[scopeKey] ?? null
  if (current === normalized) return prev
  const next = { ...prev }
  if (normalized) {
    next[scopeKey] = normalized
  } else {
    delete next[scopeKey]
  }
  return next
}
