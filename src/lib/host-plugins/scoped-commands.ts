import { canonicalizeLocaleTag, resolvePluginText } from "./localization"
import { resolvePluginScreensForPlugin } from "./selectors"
import {
  MAX_PLUGIN_COMMANDS,
  MAX_PLUGIN_COMMAND_KEYWORDS,
  MAX_PLUGIN_COMMAND_KEYWORD_CHARS,
  type InstalledPlugin,
  type PluginCommandAction,
  type PluginCommandContext,
  type PluginCommandScope,
  type PluginKeywordTranslations,
  type ResolvedPluginCommand,
} from "./types"

const MAX_COMMAND_FEEDBACK_CHARS = 240
const COMMAND_KEYWORD_CONTROL_CHAR_RE = /\p{Cc}/u

function sanitizeCommandKeywords(rawKeywords: unknown): string[] {
  if (!Array.isArray(rawKeywords)) return []
  const keywords: string[] = []
  const seenKeywords = new Set<string>()
  for (const rawKeyword of rawKeywords) {
    if (keywords.length >= MAX_PLUGIN_COMMAND_KEYWORDS) break
    if (typeof rawKeyword !== "string") continue
    if (COMMAND_KEYWORD_CONTROL_CHAR_RE.test(rawKeyword)) continue
    const kw = rawKeyword.trim()
    if (
      !kw ||
      Array.from(kw).length > MAX_PLUGIN_COMMAND_KEYWORD_CHARS ||
      seenKeywords.has(kw)
    ) {
      continue
    }
    seenKeywords.add(kw)
    keywords.push(kw)
  }
  return keywords
}

function resolveCommandKeywords(
  fallback: string[] | undefined,
  translations: PluginKeywordTranslations | undefined,
  locale?: string
): string[] {
  if (locale && translations && typeof translations === "object") {
    const raw = locale.trim()
    if (raw && Array.isArray(translations[raw])) {
      const localized = sanitizeCommandKeywords(translations[raw])
      if (localized.length > 0) return localized
    }
    const canonical = canonicalizeLocaleTag(raw)
    if (canonical && Array.isArray(translations[canonical])) {
      const localized = sanitizeCommandKeywords(translations[canonical])
      if (localized.length > 0) return localized
    }
    const baseLanguage = canonical.split("-")[0]
    if (
      baseLanguage &&
      baseLanguage !== canonical &&
      Array.isArray(translations[baseLanguage])
    ) {
      const localized = sanitizeCommandKeywords(translations[baseLanguage])
      if (localized.length > 0) return localized
    }
  }
  return sanitizeCommandKeywords(fallback)
}

export function pluginCommandKey(pluginId: string, commandId: string): string {
  return `${pluginId}:${commandId}`
}

export function selectPluginCommands(
  plugins: readonly InstalledPlugin[] | undefined,
  context: PluginCommandContext,
  locale?: string
): ResolvedPluginCommand[] {
  if (!plugins?.length) return []
  const items: ResolvedPluginCommand[] = []
  const seenPlugins = new Set<string>()
  for (const plugin of plugins) {
    if (seenPlugins.has(plugin.manifest.id)) continue
    seenPlugins.add(plugin.manifest.id)
    if (!plugin.enabled) continue
    const commands = plugin.manifest.contributes?.commands
    if (!Array.isArray(commands) || commands.length === 0) continue

    const pluginName =
      resolvePluginText(
        plugin.manifest.name,
        plugin.manifest.nameTranslations,
        locale
      ).trim() || plugin.manifest.id
    const hasClientEntry = Boolean(plugin.manifest.client?.entry?.trim())
    const hasServerEntry = Boolean(plugin.manifest.server?.entry?.trim())

    const validPanelIds = new Set<string>()
    const workspacePanels = plugin.manifest.contributes?.workspacePanels
    if (Array.isArray(workspacePanels)) {
      for (const panel of workspacePanels) {
        if (!panel || typeof panel.id !== "string") continue
        const panelId = panel.id.trim()
        if (!panelId) continue
        if (panel.view === "client" && !hasClientEntry) continue
        if (panel.view === "serverText" && !hasServerEntry) continue
        validPanelIds.add(panelId)
      }
    }

    const validScreenIds = new Set(
      resolvePluginScreensForPlugin(plugin, locale).map((screen) => screen.id)
    )

    const validMethods = new Set<string>()
    if (hasServerEntry && Array.isArray(plugin.manifest.server?.methods)) {
      for (const rawMethod of plugin.manifest.server.methods) {
        if (typeof rawMethod !== "string") continue
        const method = rawMethod.trim()
        if (method) validMethods.add(method)
      }
    }

    const seenIds = new Set<string>()
    let pluginValidCount = 0
    for (const command of commands) {
      if (pluginValidCount >= MAX_PLUGIN_COMMANDS) break
      if (
        !command ||
        typeof command !== "object" ||
        typeof command.id !== "string" ||
        typeof command.title !== "string" ||
        !command.action ||
        typeof command.action !== "object"
      ) {
        continue
      }

      const rawScope = command.scope
      if (
        rawScope !== undefined &&
        rawScope !== "global" &&
        rawScope !== "workspace" &&
        rawScope !== "session"
      ) {
        continue
      }
      const scope: PluginCommandScope = rawScope ?? "workspace"

      const id = command.id.trim()
      const title = resolvePluginText(
        command.title,
        command.titleTranslations,
        locale
      ).trim()
      if (!id || !title || seenIds.has(id)) continue

      let resolvedAction: PluginCommandAction | null = null
      if (command.action.type === "openWorkspacePanel") {
        if (scope === "global") continue
        const panelId =
          typeof command.action.panelId === "string"
            ? command.action.panelId.trim()
            : ""
        if (panelId && validPanelIds.has(panelId)) {
          resolvedAction = { type: "openWorkspacePanel", panelId }
        }
      } else if (command.action.type === "openScreen") {
        const screenId =
          typeof command.action.screenId === "string"
            ? command.action.screenId.trim()
            : ""
        if (screenId && validScreenIds.has(screenId)) {
          resolvedAction = { type: "openScreen", screenId }
        }
      } else if (command.action.type === "callMethod") {
        const method =
          typeof command.action.method === "string"
            ? command.action.method.trim()
            : ""
        if (method && validMethods.has(method)) {
          resolvedAction = { type: "callMethod", method }
        }
      }
      if (!resolvedAction) continue

      let description: string | undefined
      if (
        typeof command.description === "string" &&
        command.description.trim().length > 0
      ) {
        const resolvedDesc = resolvePluginText(
          command.description,
          command.descriptionTranslations,
          locale
        ).trim()
        if (resolvedDesc.length > 0) {
          description = resolvedDesc
        }
      }

      const keywords = resolveCommandKeywords(
        command.keywords,
        command.keywordsTranslations,
        locale
      )

      // Per-plugin 16-command cap counts valid commands BEFORE scope visibility filtering.
      seenIds.add(id)
      pluginValidCount += 1

      // Visibility checks against active context.
      if (scope === "workspace" && context.folderId === null) continue
      if (scope === "session" && context.conversationId === null) continue
      if (
        resolvedAction.type === "openWorkspacePanel" &&
        context.folderId === null
      ) {
        continue
      }

      items.push({
        key: pluginCommandKey(plugin.manifest.id, id),
        pluginId: plugin.manifest.id,
        pluginName,
        id,
        title,
        ...(description ? { description } : {}),
        keywords,
        scope,
        action: resolvedAction,
      })
    }
  }
  return items
}

export function matchesPluginCommandQuery(
  command: ResolvedPluginCommand,
  query: string
): boolean {
  const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean)
  if (tokens.length === 0) return true
  const haystack = [
    command.title,
    command.description ?? "",
    command.pluginName,
    ...command.keywords,
  ]
    .join(" ")
    .toLowerCase()
  return tokens.every((token) => haystack.includes(token))
}

export function formatPluginCommandResult(value: unknown): string | null {
  let raw: string | null = null
  if (typeof value === "string") {
    raw = value
  } else if (value && typeof value === "object" && !Array.isArray(value)) {
    const record = value as Record<string, unknown>
    if (typeof record.message === "string") {
      raw = record.message
    } else if (typeof record.text === "string") {
      raw = record.text
    } else if (typeof record.summary === "string") {
      raw = record.summary
    }
  } else if (typeof value === "number" || typeof value === "boolean") {
    raw = String(value)
  }
  if (raw === null) return null
  const normalized = raw.trim()
  if (!normalized) return null
  if (normalized.length <= MAX_COMMAND_FEEDBACK_CHARS) {
    return normalized
  }
  return `${normalized.slice(0, MAX_COMMAND_FEEDBACK_CHARS - 1)}…`
}
