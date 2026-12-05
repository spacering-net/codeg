import { resolvePluginText } from "./localization"
import {
  MAX_PLUGIN_FILE_PANELS,
  MAX_PLUGIN_FILE_PANEL_EXTENSIONS,
  MAX_PLUGIN_FILE_READ_TEXT_BYTES,
  MAX_PLUGIN_FILE_WRITE_TEXT_BYTES,
  type InstalledPlugin,
  type PluginFileReadTextResult,
  type ResolvedPluginFilePanel,
} from "./types"

const utf8Encoder = new TextEncoder()
const FILE_PANEL_EXTENSION_PATTERN = /^[a-z0-9][a-z0-9+-]{0,15}$/

export function pluginFilePanelKey(pluginId: string, panelId: string) {
  return `${pluginId}:${panelId}`
}

export function extractFileBaseName(
  fileNameOrPath: string | null | undefined
): string {
  if (!fileNameOrPath) return ""
  const normalized = fileNameOrPath.replace(/[\\/]+$/, "")
  if (!normalized) return ""
  const base = normalized.split(/[\\/]/).pop() ?? ""
  if (!base || base === "." || base === "..") return ""
  return base
}

export function extractFilePanelExtension(
  fileNameOrPath: string | null | undefined
): string | null {
  const base = extractFileBaseName(fileNameOrPath)
  if (!base) return null
  const lastDot = base.lastIndexOf(".")
  if (lastDot <= 0 || lastDot === base.length - 1) return null
  const ext = base.slice(lastDot + 1).toLowerCase()
  return FILE_PANEL_EXTENSION_PATTERN.test(ext) ? ext : null
}

export function selectPluginFilePanels(
  plugins: readonly InstalledPlugin[] | undefined,
  fileNameOrPath: string | null | undefined,
  locale?: string
): ResolvedPluginFilePanel[] {
  if (!plugins?.length) return []
  const targetExtension = extractFilePanelExtension(fileNameOrPath)
  if (!targetExtension) return []
  const items: ResolvedPluginFilePanel[] = []
  const seenPlugins = new Set<string>()
  for (const plugin of plugins) {
    if (seenPlugins.has(plugin.manifest.id)) continue
    seenPlugins.add(plugin.manifest.id)
    if (!plugin.enabled || !plugin.manifest.client?.entry?.trim()) continue
    const filePanels = plugin.manifest.contributes?.filePanels
    if (!Array.isArray(filePanels) || filePanels.length === 0) continue
    const pluginName =
      resolvePluginText(
        plugin.manifest.name,
        plugin.manifest.nameTranslations,
        locale
      ).trim() || plugin.manifest.id
    const seenIds = new Set<string>()
    let pluginValidCount = 0
    for (const panel of filePanels) {
      if (pluginValidCount >= MAX_PLUGIN_FILE_PANELS) break
      if (
        typeof panel.id !== "string" ||
        typeof panel.title !== "string" ||
        !Array.isArray(panel.extensions)
      ) {
        continue
      }
      const id = panel.id.trim()
      const title = resolvePluginText(
        panel.title,
        panel.titleTranslations,
        locale
      ).trim()
      if (!id || !title || seenIds.has(id)) continue
      const extensions: string[] = []
      const seenExtensions = new Set<string>()
      for (const rawExt of panel.extensions) {
        if (extensions.length >= MAX_PLUGIN_FILE_PANEL_EXTENSIONS) break
        if (typeof rawExt !== "string") continue
        if (!FILE_PANEL_EXTENSION_PATTERN.test(rawExt)) continue
        if (seenExtensions.has(rawExt)) continue
        seenExtensions.add(rawExt)
        extensions.push(rawExt)
      }
      if (extensions.length === 0) continue
      seenIds.add(id)
      pluginValidCount += 1
      if (!extensions.includes(targetExtension)) continue
      items.push({
        key: pluginFilePanelKey(plugin.manifest.id, id),
        pluginId: plugin.manifest.id,
        pluginName,
        id,
        title,
        extensions,
        writable: panel.writable === true,
      })
    }
  }
  return items
}

export function resolvePluginFilePanel(
  plugins: readonly InstalledPlugin[] | undefined,
  fileNameOrPath: string | null | undefined,
  panelKey: string | null | undefined,
  locale?: string
): ResolvedPluginFilePanel | null {
  const normalized = panelKey?.trim()
  if (!normalized) return null
  return (
    selectPluginFilePanels(plugins, fileNameOrPath, locale).find(
      (item) => item.key === normalized
    ) ?? null
  )
}

export function truncateUtf8ToBytes(
  text: string,
  maxBytes: number
): { text: string; truncated: boolean } {
  if (utf8Encoder.encode(text).byteLength <= maxBytes) {
    return { text, truncated: false }
  }
  let bytes = 0
  let end = 0
  for (const ch of text) {
    const chBytes = utf8Encoder.encode(ch).byteLength
    if (bytes + chBytes > maxBytes) break
    bytes += chBytes
    end += ch.length
  }
  return { text: text.slice(0, end), truncated: true }
}

export function isPluginFileTextTruncated(text: string): boolean {
  return utf8Encoder.encode(text).byteLength > MAX_PLUGIN_FILE_READ_TEXT_BYTES
}

export function validatePluginFileReadRequest(payload: unknown): void {
  if (
    !payload ||
    typeof payload !== "object" ||
    Array.isArray(payload) ||
    !("type" in payload) ||
    payload.type !== "readText" ||
    Object.keys(payload).length !== 1
  ) {
    throw new Error("file.readText does not accept arguments")
  }
}

export function validatePluginFileReadTextResult(
  text: unknown,
  bufferRevision = 0
): PluginFileReadTextResult {
  if (typeof text !== "string") {
    throw new Error("Active tab is not a readable text file")
  }
  if (
    typeof bufferRevision !== "number" ||
    !Number.isSafeInteger(bufferRevision) ||
    bufferRevision < 0
  ) {
    throw new Error("Invalid file buffer revision")
  }
  const { text: bounded, truncated } = truncateUtf8ToBytes(
    text,
    MAX_PLUGIN_FILE_READ_TEXT_BYTES
  )
  return { text: bounded, truncated, bufferRevision }
}

export interface ParsedPluginFileWriteRequest {
  text: string
  expectedRevision?: number
}

export function validatePluginFileWriteRequest(
  payload: unknown
): ParsedPluginFileWriteRequest {
  if (!payload || typeof payload !== "object" || Array.isArray(payload)) {
    throw new Error(
      "file.writeText requires a text string and optional options"
    )
  }
  const record = payload as Record<string, unknown>
  for (const key of Object.keys(record)) {
    if (key !== "type" && key !== "text" && key !== "expectedRevision") {
      throw new Error(
        "file.writeText requires a text string and optional options"
      )
    }
  }
  if (record.type !== "writeText" || typeof record.text !== "string") {
    throw new Error(
      "file.writeText requires a text string and optional options"
    )
  }
  let expectedRevision: number | undefined
  if ("expectedRevision" in record && record.expectedRevision !== undefined) {
    if (
      typeof record.expectedRevision !== "number" ||
      !Number.isSafeInteger(record.expectedRevision) ||
      record.expectedRevision < 0
    ) {
      throw new Error(
        "file.writeText expectedRevision must be a non-negative integer"
      )
    }
    expectedRevision = record.expectedRevision
  }
  const text = record.text
  if (text.includes("\0")) {
    throw new Error("File text contains unsupported NUL characters")
  }
  if (utf8Encoder.encode(text).byteLength > MAX_PLUGIN_FILE_WRITE_TEXT_BYTES) {
    throw new Error("File text exceeds 64 KiB UTF-8 limit")
  }
  return expectedRevision !== undefined ? { text, expectedRevision } : { text }
}
