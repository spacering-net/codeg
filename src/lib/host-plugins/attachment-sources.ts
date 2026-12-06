import { resolvePluginText } from "./localization"
import {
  MAX_PLUGIN_ATTACHMENT_ITEMS,
  MAX_PLUGIN_ATTACHMENT_SOURCES,
  MAX_PLUGIN_ATTACHMENT_TEXT_BYTES,
  type InstalledPlugin,
  type PluginAttachmentSourceItem,
  type PluginTextTranslations,
  type ResolvedPluginAttachmentSource,
} from "./types"

const utf8Encoder = new TextEncoder()

const MAX_ATTACHMENT_ID_CHARS = 128
const MAX_ATTACHMENT_TITLE_CHARS = 200
const MAX_ATTACHMENT_IDENTIFIER_CHARS = 64
const MAX_ATTACHMENT_SUBTITLE_CHARS = 160
const MAX_ATTACHMENT_RESOURCE_TYPE_CHARS = 48
const MAX_ATTACHMENT_URL_CHARS = 2048

export function pluginAttachmentSourceKey(
  pluginId: string,
  sourceId: string
): string {
  return `${pluginId}:${sourceId}`
}

function resolveOptionalPluginText(
  fallback: string | undefined,
  translations: PluginTextTranslations | undefined,
  locale?: string
): string | undefined {
  if (typeof fallback !== "string") return undefined
  const trimmedFallback = fallback.trim()
  if (!trimmedFallback) return undefined
  const resolved = resolvePluginText(
    trimmedFallback,
    translations,
    locale
  ).trim()
  return resolved || undefined
}

export function selectPluginAttachmentSources(
  plugins: readonly InstalledPlugin[] | undefined,
  locale?: string
): ResolvedPluginAttachmentSource[] {
  if (!plugins?.length) return []
  const items: ResolvedPluginAttachmentSource[] = []
  const seenPlugins = new Set<string>()
  for (const plugin of plugins) {
    if (seenPlugins.has(plugin.manifest.id)) continue
    seenPlugins.add(plugin.manifest.id)
    if (!plugin.enabled) continue
    const server = plugin.manifest.server
    if (!server?.entry?.trim() || !Array.isArray(server.methods)) continue
    const declaredMethods = new Set(
      server.methods
        .map((method) => (typeof method === "string" ? method.trim() : ""))
        .filter(Boolean)
    )
    if (declaredMethods.size === 0) continue
    const sources = plugin.manifest.contributes?.attachmentSources
    if (!sources?.length) continue
    const pluginName =
      resolvePluginText(
        plugin.manifest.name,
        plugin.manifest.nameTranslations,
        locale
      ).trim() || plugin.manifest.id
    const seenIds = new Set<string>()
    let pluginValidCount = 0
    for (const source of sources) {
      if (pluginValidCount >= MAX_PLUGIN_ATTACHMENT_SOURCES) break
      const id = typeof source.id === "string" ? source.id.trim() : ""
      const fallbackTitle =
        typeof source.title === "string" ? source.title.trim() : ""
      const method =
        typeof source.method === "string" ? source.method.trim() : ""
      if (!id || !fallbackTitle || !method) continue
      if (seenIds.has(id) || !declaredMethods.has(method)) continue
      const title = resolvePluginText(
        fallbackTitle,
        source.titleTranslations,
        locale
      ).trim()
      if (!title) continue
      const pickerTitle = resolveOptionalPluginText(
        source.pickerTitle,
        source.pickerTitleTranslations,
        locale
      )
      const searchPlaceholder = resolveOptionalPluginText(
        source.searchPlaceholder,
        source.searchPlaceholderTranslations,
        locale
      )
      seenIds.add(id)
      pluginValidCount += 1
      items.push({
        key: pluginAttachmentSourceKey(plugin.manifest.id, id),
        pluginId: plugin.manifest.id,
        pluginName,
        id,
        title,
        ...(pickerTitle ? { pickerTitle } : {}),
        ...(searchPlaceholder ? { searchPlaceholder } : {}),
        method,
      })
    }
  }
  return items
}

function normalizeAttachmentMetadata(
  value: unknown,
  maxChars: number
): string | undefined {
  if (typeof value !== "string") return undefined
  if (value.includes("\0")) return undefined
  const normalized = value.replace(/[\r\n\t]+/g, " ").trim()
  if (!normalized) return undefined
  return normalized.slice(0, maxChars).trim() || undefined
}

function parseSafeHttpUrl(raw: unknown): {
  valid: boolean
  url?: string
} {
  if (raw === undefined || raw === null) return { valid: true }
  if (typeof raw !== "string") return { valid: false }
  if (raw.includes("\0")) return { valid: false }
  const trimmed = raw.trim()
  if (!trimmed) return { valid: true }
  if (trimmed.length > MAX_ATTACHMENT_URL_CHARS) return { valid: false }
  try {
    const parsed = new URL(trimmed)
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      return { valid: false }
    }
    return { valid: true, url: parsed.toString() }
  } catch {
    return { valid: false }
  }
}

export function parsePluginAttachmentSearchOutput(
  raw: unknown
): PluginAttachmentSourceItem[] {
  if (
    !raw ||
    typeof raw !== "object" ||
    Array.isArray(raw) ||
    !("items" in raw) ||
    !Array.isArray((raw as { items?: unknown }).items)
  ) {
    throw new Error("Invalid attachment search response")
  }
  const rawItems = (raw as { items: unknown[] }).items
  const items: PluginAttachmentSourceItem[] = []
  const seenIds = new Set<string>()
  for (const entry of rawItems) {
    if (items.length >= MAX_PLUGIN_ATTACHMENT_ITEMS) break
    if (!entry || typeof entry !== "object" || Array.isArray(entry)) continue
    const candidate = entry as Record<string, unknown>
    if (
      typeof candidate.id !== "string" ||
      candidate.id.includes("\0") ||
      typeof candidate.title !== "string" ||
      candidate.title.includes("\0") ||
      typeof candidate.text !== "string"
    ) {
      continue
    }
    const id = candidate.id.trim()
    const title = candidate.title
      .replace(/[\r\n\t]+/g, " ")
      .trim()
      .slice(0, MAX_ATTACHMENT_TITLE_CHARS)
      .trim()
    const text = candidate.text.replace(/\r\n?/g, "\n")
    if (
      !id ||
      id.length > MAX_ATTACHMENT_ID_CHARS ||
      seenIds.has(id) ||
      !title ||
      !text.trim() ||
      text.includes("\0")
    ) {
      continue
    }
    if (
      utf8Encoder.encode(text).byteLength > MAX_PLUGIN_ATTACHMENT_TEXT_BYTES
    ) {
      continue
    }
    const parsedUrl = parseSafeHttpUrl(candidate.url)
    if (!parsedUrl.valid) continue
    const identifier = normalizeAttachmentMetadata(
      candidate.identifier,
      MAX_ATTACHMENT_IDENTIFIER_CHARS
    )
    const subtitle = normalizeAttachmentMetadata(
      candidate.subtitle,
      MAX_ATTACHMENT_SUBTITLE_CHARS
    )
    const resourceType = normalizeAttachmentMetadata(
      candidate.resourceType,
      MAX_ATTACHMENT_RESOURCE_TYPE_CHARS
    )
    seenIds.add(id)
    items.push({
      id,
      title,
      text,
      ...(identifier ? { identifier } : {}),
      ...(subtitle ? { subtitle } : {}),
      ...(parsedUrl.url ? { url: parsedUrl.url } : {}),
      ...(resourceType ? { resourceType } : {}),
    })
  }
  return items
}
