"use client"

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import type { Transport } from "@/lib/transport"
import { resolvePluginText } from "./localization"
import { useTransportResource, type ResourceEventResolution } from "./store"
import { isCurrentReadyHostTransport, useHostSnapshot } from "./transport-scope"
import {
  CATALOG_CHANGED,
  MAX_PLUGIN_TIMELINE_RENDERERS,
  MAX_PLUGIN_TIMELINE_TRANSFORMERS,
  MAX_TIMELINE_TRANSFORM_ITEM_BYTES,
  MAX_TIMELINE_TRANSFORM_REPLACEMENTS,
  MAX_TIMELINE_TRANSFORM_TOOL_NAMES,
  MAX_TIMELINE_TRANSFORM_TOOL_NAME_BYTES,
  TIMELINE_CHANGED,
  type InstalledPlugin,
  type PluginTimelineEvent,
  type PluginTimelineItem,
  type PluginTimelineTransformOutcome,
  type ResolvedPluginTimelineRenderer,
  type ResolvedPluginTimelineTransformer,
  type TimelineReplacement,
  type TimelineSourceItem,
  type TimelineSourceType,
  type TimelineTransformPhase,
  type TimelineTransformRequest,
  type TimelineTransformResult,
} from "./types"

const utf8Encoder = new TextEncoder()
const PLUGIN_TIMELINE_KIND_RE = /^[a-z][a-z0-9-]{0,31}$/
const PLUGIN_TIMELINE_SLUG_RE = /^[a-z][a-z0-9.-]{0,63}$/
const TIMELINE_CONTROL_CHAR_RE = /[\u0000-\u001f\u007f-\u009f]/
const TIMELINE_SECONDARY_EVENTS = [CATALOG_CHANGED] as const

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function validTimelineSlug(value: unknown): value is string {
  return typeof value === "string" && PLUGIN_TIMELINE_SLUG_RE.test(value)
}

function validTimelinePlainText(
  value: unknown,
  maxBytes: number
): value is string {
  return (
    typeof value === "string" &&
    value.trim().length > 0 &&
    !TIMELINE_CONTROL_CHAR_RE.test(value) &&
    utf8Encoder.encode(value).byteLength <= maxBytes
  )
}

function isPluginTimelineItem(value: unknown): value is PluginTimelineItem {
  if (!isPlainRecord(value)) return false
  return (
    typeof value.id === "string" &&
    typeof value.pluginId === "string" &&
    typeof value.conversationId === "number" &&
    Number.isSafeInteger(value.conversationId) &&
    typeof value.kind === "string" &&
    typeof value.version === "number" &&
    Number.isSafeInteger(value.version) &&
    value.version >= 1 &&
    "data" in value &&
    typeof value.updatedAt === "string"
  )
}

function compareTimelineItems(
  a: PluginTimelineItem,
  b: PluginTimelineItem
): number {
  if (a.updatedAt !== b.updatedAt) {
    return a.updatedAt < b.updatedAt ? -1 : 1
  }
  if (a.pluginId !== b.pluginId) {
    return a.pluginId < b.pluginId ? -1 : 1
  }
  if (a.id !== b.id) {
    return a.id < b.id ? -1 : 1
  }
  return 0
}

function mergeTimelineItems(
  current: readonly PluginTimelineItem[],
  upserted: readonly PluginTimelineItem[],
  removedIds: readonly string[],
  conversationId: number
): PluginTimelineItem[] {
  const removed = new Set(removedIds)
  const byKey = new Map<string, PluginTimelineItem>()

  for (const item of current) {
    if (item.conversationId !== conversationId) continue
    const compositeKey = `${item.pluginId}:${item.id}`
    if (removed.has(item.id) || removed.has(compositeKey)) continue
    byKey.set(compositeKey, item)
  }

  for (const item of upserted) {
    if (!isPluginTimelineItem(item) || item.conversationId !== conversationId) {
      continue
    }
    const compositeKey = `${item.pluginId}:${item.id}`
    byKey.set(compositeKey, item)
  }

  return [...byKey.values()].sort(compareTimelineItems)
}

/**
 * Pure P1-6 incremental event resolver for `host-plugins://timeline`.
 *
 * - Numeric `conversationId` or `{ fullReload: true }` or `{ conversationId: null }`
 *   falls back to a full `host_plugins_timeline_list` reload.
 * - `{ conversationId, upserted?, removedIds? }` (with `fullReload !== true`)
 *   and legacy single-item `{ conversationId, pluginId, item }` payloads update
 *   the cached timeline list incrementally without triggering a full re-list.
 */
export function applyPluginTimelineChangeEvent(
  current: PluginTimelineItem[] | undefined,
  payload: PluginTimelineEvent,
  conversationId: number
): ResourceEventResolution<PluginTimelineItem[]> {
  if (typeof payload === "number") {
    return payload === conversationId
      ? { action: "reload" }
      : { action: "ignore" }
  }
  if (!isPlainRecord(payload)) {
    return { action: "ignore" }
  }
  const record = payload as Record<string, unknown>
  if (record.conversationId === null) {
    return { action: "reload" }
  }
  if (record.conversationId !== conversationId) {
    return { action: "ignore" }
  }
  if (record.fullReload === true) {
    return { action: "reload" }
  }

  const hasUpserted = Array.isArray(record.upserted)
  const hasRemovedIds = Array.isArray(record.removedIds)
  if (hasUpserted || hasRemovedIds) {
    if (current === undefined) {
      return { action: "reload" }
    }
    const upserted = hasUpserted
      ? (record.upserted as unknown[]).filter(isPluginTimelineItem)
      : []
    const removedIds = hasRemovedIds
      ? (record.removedIds as unknown[]).filter(
          (id): id is string => typeof id === "string"
        )
      : []
    return {
      action: "update",
      data: mergeTimelineItems(current, upserted, removedIds, conversationId),
    }
  }

  if ("item" in record) {
    if (record.item === null) {
      return { action: "reload" }
    }
    if (isPluginTimelineItem(record.item)) {
      if (current === undefined) {
        return { action: "reload" }
      }
      return {
        action: "update",
        data: mergeTimelineItems(current, [record.item], [], conversationId),
      }
    }
  }

  return { action: "reload" }
}

export function usePluginTimelineItems(
  conversationId: number | null,
  enabled = true
) {
  const activeEnabled = enabled && conversationId != null
  const hostSnapshot = useHostSnapshot(activeEnabled)
  const transport = activeEnabled ? hostSnapshot.transport : null

  const load = useCallback(
    (host: Transport) =>
      host.call<PluginTimelineItem[]>("host_plugins_timeline_list", {
        conversationId: conversationId as number,
      }),
    [conversationId]
  )

  const applyEvent = useCallback(
    (
      current: PluginTimelineItem[] | undefined,
      payload: PluginTimelineEvent
    ): ResourceEventResolution<PluginTimelineItem[]> => {
      if (conversationId == null) return { action: "ignore" }
      return applyPluginTimelineChangeEvent(current, payload, conversationId)
    },
    [conversationId]
  )

  return useTransportResource<PluginTimelineItem[], PluginTimelineEvent>(
    transport,
    hostSnapshot.generation,
    activeEnabled,
    conversationId != null ? `timeline:${conversationId}` : "timeline:none",
    TIMELINE_CHANGED,
    load,
    undefined,
    applyEvent,
    TIMELINE_SECONDARY_EVENTS
  )
}

export function pluginTimelineRendererKey(
  pluginId: string,
  kind: string,
  version: number
) {
  return `${pluginId}:${kind}@${version}`
}

export function pluginTimelineTransformerKey(
  pluginId: string,
  transformerId: string
) {
  return `${pluginId}:${transformerId}`
}

function resolvePluginTimelineRenderersForPlugin(
  plugin: InstalledPlugin,
  locale?: string
): ResolvedPluginTimelineRenderer[] {
  if (!plugin.enabled || !plugin.manifest.client?.entry?.trim()) return []
  const renderers = plugin.manifest.contributes?.timelineRenderers
  if (!renderers?.length) return []
  const pluginName =
    resolvePluginText(
      plugin.manifest.name,
      plugin.manifest.nameTranslations,
      locale
    ).trim() || plugin.manifest.id
  const items: ResolvedPluginTimelineRenderer[] = []
  const seenPairs = new Set<string>()
  for (const renderer of renderers) {
    if (items.length >= MAX_PLUGIN_TIMELINE_RENDERERS) break
    if (
      typeof renderer.kind !== "string" ||
      !PLUGIN_TIMELINE_KIND_RE.test(renderer.kind)
    ) {
      continue
    }
    if (
      typeof renderer.version !== "number" ||
      !Number.isSafeInteger(renderer.version) ||
      renderer.version < 1
    ) {
      continue
    }
    const fallbackTitle =
      typeof renderer.title === "string" ? renderer.title.trim() : ""
    if (!fallbackTitle) continue
    const title = resolvePluginText(
      fallbackTitle,
      renderer.titleTranslations,
      locale
    ).trim()
    if (!title) continue
    const pairKey = `${renderer.kind}@${renderer.version}`
    if (seenPairs.has(pairKey)) continue
    seenPairs.add(pairKey)
    items.push({
      key: pluginTimelineRendererKey(
        plugin.manifest.id,
        renderer.kind,
        renderer.version
      ),
      pluginId: plugin.manifest.id,
      pluginName,
      kind: renderer.kind,
      version: renderer.version,
      title,
    })
  }
  return items
}

export function selectPluginTimelineRenderers(
  plugins: readonly InstalledPlugin[] | undefined,
  locale?: string
): ResolvedPluginTimelineRenderer[] {
  if (!plugins?.length) return []
  const items: ResolvedPluginTimelineRenderer[] = []
  const seenPlugins = new Set<string>()
  for (const plugin of plugins) {
    if (seenPlugins.has(plugin.manifest.id)) continue
    seenPlugins.add(plugin.manifest.id)
    items.push(...resolvePluginTimelineRenderersForPlugin(plugin, locale))
  }
  return items
}

export function resolvePluginTimelineRenderer(
  plugins: readonly InstalledPlugin[] | undefined,
  pluginId: string,
  kind: string,
  version: number,
  locale?: string
): ResolvedPluginTimelineRenderer | null {
  if (!plugins?.length) return null
  const normalizedPluginId = pluginId.trim()
  if (
    !normalizedPluginId ||
    typeof kind !== "string" ||
    !PLUGIN_TIMELINE_KIND_RE.test(kind) ||
    typeof version !== "number" ||
    !Number.isSafeInteger(version) ||
    version < 1
  ) {
    return null
  }
  const plugin = plugins.find((item) => item.manifest.id === normalizedPluginId)
  if (!plugin) return null
  return (
    resolvePluginTimelineRenderersForPlugin(plugin, locale).find(
      (renderer) => renderer.kind === kind && renderer.version === version
    ) ?? null
  )
}

function parseToolFilterList(raw: unknown): string[] | null {
  if (
    !Array.isArray(raw) ||
    raw.length === 0 ||
    raw.length > MAX_TIMELINE_TRANSFORM_TOOL_NAMES
  ) {
    return null
  }
  const unique = new Set<string>()
  for (const entry of raw) {
    if (
      !validTimelinePlainText(entry, MAX_TIMELINE_TRANSFORM_TOOL_NAME_BYTES) ||
      unique.has(entry)
    ) {
      return null
    }
    unique.add(entry)
  }
  return [...unique]
}

export function selectPluginTimelineTransformers(
  plugins: readonly InstalledPlugin[] | undefined,
  itemType?: TimelineSourceType,
  toolName?: string,
  locale?: string
): ResolvedPluginTimelineTransformer[] {
  if (!plugins?.length) return []
  const items: ResolvedPluginTimelineTransformer[] = []
  const seenPlugins = new Set<string>()
  for (const plugin of plugins) {
    if (seenPlugins.has(plugin.manifest.id)) continue
    seenPlugins.add(plugin.manifest.id)
    if (!plugin.enabled) continue
    const server = plugin.manifest.server
    if (
      !server?.entry?.trim() ||
      !Array.isArray(server.methods) ||
      !plugin.manifest.client?.entry?.trim()
    ) {
      continue
    }
    const transformers = plugin.manifest.contributes?.timelineTransformers
    if (!transformers?.length) continue

    const declaredMethods = new Set(
      server.methods
        .map((method) => (typeof method === "string" ? method.trim() : ""))
        .filter(Boolean)
    )
    if (declaredMethods.size === 0) continue

    const renderersByPair = new Map<string, ResolvedPluginTimelineRenderer>()
    for (const renderer of resolvePluginTimelineRenderersForPlugin(
      plugin,
      locale
    )) {
      renderersByPair.set(`${renderer.kind}@${renderer.version}`, renderer)
    }
    if (renderersByPair.size === 0) continue

    const seenIds = new Set<string>()
    let pluginValidCount = 0

    for (const transformer of transformers) {
      if (pluginValidCount >= MAX_PLUGIN_TIMELINE_TRANSFORMERS) break
      if (!isPlainRecord(transformer)) continue
      if (!validTimelineSlug(transformer.id) || seenIds.has(transformer.id)) {
        continue
      }
      if (
        transformer.itemType !== "tool_call" &&
        transformer.itemType !== "assistant_message"
      ) {
        continue
      }
      if (
        typeof transformer.method !== "string" ||
        !declaredMethods.has(transformer.method)
      ) {
        continue
      }
      if (
        typeof transformer.rendererKind !== "string" ||
        typeof transformer.rendererVersion !== "number" ||
        !Number.isSafeInteger(transformer.rendererVersion) ||
        transformer.rendererVersion < 1
      ) {
        continue
      }
      const renderer = renderersByPair.get(
        `${transformer.rendererKind}@${transformer.rendererVersion}`
      )
      if (!renderer) continue

      let validToolNames: string[] | undefined
      let validToolNamePrefixes: string[] | undefined
      const rawToolNames = (transformer as { toolNames?: unknown }).toolNames
      const rawToolNamePrefixes = (
        transformer as { toolNamePrefixes?: unknown }
      ).toolNamePrefixes

      if (rawToolNames !== undefined) {
        if (transformer.itemType !== "tool_call") continue
        const parsed = parseToolFilterList(rawToolNames)
        if (!parsed) continue
        validToolNames = parsed
      }

      if (rawToolNamePrefixes !== undefined) {
        if (transformer.itemType !== "tool_call") continue
        const parsed = parseToolFilterList(rawToolNamePrefixes)
        if (!parsed) continue
        validToolNamePrefixes = parsed
      }

      seenIds.add(transformer.id)
      pluginValidCount += 1

      if (itemType !== undefined && transformer.itemType !== itemType) {
        continue
      }
      if (
        itemType === "tool_call" &&
        (validToolNames !== undefined || validToolNamePrefixes !== undefined)
      ) {
        if (typeof toolName !== "string") continue
        const exactMatch =
          validToolNames !== undefined && validToolNames.includes(toolName)
        const prefixMatch =
          validToolNamePrefixes !== undefined &&
          validToolNamePrefixes.some((prefix) => toolName.startsWith(prefix))
        if (!exactMatch && !prefixMatch) continue
      }

      items.push({
        key: pluginTimelineTransformerKey(plugin.manifest.id, transformer.id),
        pluginId: plugin.manifest.id,
        pluginName: renderer.pluginName,
        id: transformer.id,
        itemType: transformer.itemType,
        ...(validToolNames ? { toolNames: validToolNames } : {}),
        ...(validToolNamePrefixes
          ? { toolNamePrefixes: validToolNamePrefixes }
          : {}),
        rendererKind: renderer.kind,
        rendererVersion: renderer.version,
        rendererTitle: renderer.title,
        method: transformer.method,
      })
    }
  }
  return items
}

export function validateTimelineTransformResult(
  raw: unknown,
  expectedKind: string,
  expectedVersion: number
): TimelineTransformResult {
  if (raw === null || raw === undefined) {
    return { action: "keep" }
  }
  if (!isPlainRecord(raw)) {
    throw new Error("Invalid timeline transform result")
  }
  const keys = Object.keys(raw)
  const action = raw.action
  if (action === "keep" || action === "omit") {
    if (keys.length !== 1) {
      throw new Error("Unexpected fields in timeline transform result")
    }
    return { action }
  }
  if (action !== "replace") {
    throw new Error("Unsupported timeline transform action")
  }
  if (keys.some((key) => key !== "action" && key !== "items")) {
    throw new Error("Unexpected fields in timeline transform replacement")
  }
  const rawItems = raw.items
  if (
    !Array.isArray(rawItems) ||
    rawItems.length === 0 ||
    rawItems.length > MAX_TIMELINE_TRANSFORM_REPLACEMENTS
  ) {
    throw new Error("Timeline transform replace requires 1 to 4 items")
  }
  const seenIds = new Set<string>()
  const validated: TimelineReplacement[] = []
  for (const entry of rawItems) {
    if (!isPlainRecord(entry)) {
      throw new Error("Timeline transform replacement item must be an object")
    }
    for (const key of Object.keys(entry)) {
      if (
        key !== "id" &&
        key !== "kind" &&
        key !== "version" &&
        key !== "data"
      ) {
        throw new Error("Unexpected field in timeline replacement item")
      }
    }
    if (entry.kind !== expectedKind || entry.version !== expectedVersion) {
      throw new Error("Timeline replacement renderer kind or version mismatch")
    }
    let id: string | undefined
    if (entry.id !== undefined) {
      if (!validTimelineSlug(entry.id) || seenIds.has(entry.id)) {
        throw new Error("Invalid or duplicate timeline replacement item ID")
      }
      seenIds.add(entry.id)
      id = entry.id
    }
    if (!("data" in entry) || entry.data === undefined) {
      throw new Error("Timeline replacement item requires data")
    }
    let serialized: string
    try {
      serialized = JSON.stringify(entry.data)
    } catch {
      throw new Error("Timeline replacement item data is not JSON-serializable")
    }
    if (
      typeof serialized !== "string" ||
      utf8Encoder.encode(serialized).byteLength >
        MAX_TIMELINE_TRANSFORM_ITEM_BYTES
    ) {
      throw new Error("Timeline replacement item data exceeds 64 KiB")
    }
    validated.push({
      ...(id !== undefined ? { id } : {}),
      kind: expectedKind,
      version: expectedVersion,
      data: entry.data,
    })
  }
  return { action: "replace", items: validated }
}

function truncateUtf8(
  value: string,
  maxBytes: number,
  keep: "head" | "tail"
): string {
  if (maxBytes <= 0) return ""
  if (utf8Encoder.encode(value).byteLength <= maxBytes) return value
  let low = 0
  let high = value.length
  while (low < high) {
    const mid = Math.ceil((low + high) / 2)
    const slice =
      keep === "tail" ? value.slice(value.length - mid) : value.slice(0, mid)
    if (utf8Encoder.encode(slice).byteLength <= maxBytes) {
      low = mid
    } else {
      high = mid - 1
    }
  }
  return keep === "tail" ? value.slice(value.length - low) : value.slice(0, low)
}

function serializedUtf8Bytes(value: unknown): number | null {
  try {
    const json = JSON.stringify(value)
    if (typeof json !== "string") return null
    return utf8Encoder.encode(json).byteLength
  } catch {
    return null
  }
}

export function prepareTimelineTransformItem(
  item: TimelineSourceItem
): TimelineSourceItem | null {
  if (!validTimelinePlainText(item.id, MAX_TIMELINE_TRANSFORM_ITEM_BYTES)) {
    return null
  }
  const cleaned: TimelineSourceItem = { id: item.id }
  if (item.toolName !== undefined) cleaned.toolName = item.toolName
  if (item.status !== undefined) cleaned.status = item.status
  if (item.rawInput !== undefined) cleaned.rawInput = item.rawInput
  if (item.rawOutput !== undefined) cleaned.rawOutput = item.rawOutput
  if (item.text !== undefined) cleaned.text = item.text

  let size = serializedUtf8Bytes(cleaned)
  if (size !== null && size <= MAX_TIMELINE_TRANSFORM_ITEM_BYTES) {
    return cleaned
  }

  // Fit oversized payloads within the 64 KiB wire cap, keeping the tail of
  // command output (where test summaries appear) and the head of prose text.
  const budget = MAX_TIMELINE_TRANSFORM_ITEM_BYTES - 1024
  const trimmed: TimelineSourceItem = { id: cleaned.id }
  if (cleaned.toolName !== undefined) trimmed.toolName = cleaned.toolName
  if (cleaned.status !== undefined) trimmed.status = cleaned.status
  if (typeof cleaned.rawOutput === "string") {
    trimmed.rawOutput = truncateUtf8(
      cleaned.rawOutput,
      Math.floor(budget * 0.75),
      "tail"
    )
  } else if (cleaned.rawOutput !== undefined) {
    const outputSize = serializedUtf8Bytes(cleaned.rawOutput)
    if (outputSize !== null && outputSize <= Math.floor(budget * 0.75)) {
      trimmed.rawOutput = cleaned.rawOutput
    }
  }
  if (typeof cleaned.text === "string") {
    trimmed.text = truncateUtf8(cleaned.text, Math.floor(budget * 0.75), "head")
  }
  if (cleaned.rawInput !== undefined) {
    const withInput = { ...trimmed, rawInput: cleaned.rawInput }
    const withInputSize = serializedUtf8Bytes(withInput)
    if (
      withInputSize !== null &&
      withInputSize <= MAX_TIMELINE_TRANSFORM_ITEM_BYTES
    ) {
      trimmed.rawInput = cleaned.rawInput
    }
  }
  size = serializedUtf8Bytes(trimmed)
  if (size === null || size > MAX_TIMELINE_TRANSFORM_ITEM_BYTES) {
    return null
  }
  return trimmed
}

export interface RunPluginTimelineTransformsOptions {
  transport: Transport
  transformers: readonly ResolvedPluginTimelineTransformer[]
  itemType: TimelineSourceType
  phase: TimelineTransformPhase
  conversationId: number | null
  locale?: string
  item: TimelineSourceItem
  isActive: () => boolean
}

export async function runPluginTimelineTransforms({
  transport,
  transformers,
  itemType,
  phase,
  conversationId,
  locale,
  item,
  isActive,
}: RunPluginTimelineTransformsOptions): Promise<{
  outcome: PluginTimelineTransformOutcome
  error?: unknown
} | null> {
  if (transformers.length === 0 || typeof transport.call !== "function") {
    return { outcome: { action: "keep" } }
  }
  const wireItem = prepareTimelineTransformItem(item)
  if (!wireItem) {
    return { outcome: { action: "keep" } }
  }
  const normalizedLocale =
    locale && validTimelinePlainText(locale, 128) ? locale : undefined
  let lastError: unknown

  for (const transformer of transformers) {
    if (!isActive() || !isCurrentReadyHostTransport(transport)) {
      return null
    }
    try {
      const request: TimelineTransformRequest = {
        pluginId: transformer.pluginId,
        transformerId: transformer.id,
        itemType,
        phase,
        ...(conversationId != null ? { conversationId } : {}),
        ...(normalizedLocale ? { locale: normalizedLocale } : {}),
        item: wireItem,
      }
      const raw = await transport.call<unknown>(
        "host_plugins_timeline_transform",
        { ...request }
      )
      if (!isActive() || !isCurrentReadyHostTransport(transport)) {
        return null
      }
      const validated = validateTimelineTransformResult(
        raw,
        transformer.rendererKind,
        transformer.rendererVersion
      )
      if (validated.action === "omit") {
        return {
          outcome: {
            action: "omit",
            pluginId: transformer.pluginId,
            transformerId: transformer.id,
          },
        }
      }
      if (validated.action === "replace") {
        return {
          outcome: {
            action: "replace",
            pluginId: transformer.pluginId,
            pluginName: transformer.pluginName,
            transformerId: transformer.id,
            rendererKind: transformer.rendererKind,
            rendererVersion: transformer.rendererVersion,
            rendererTitle: transformer.rendererTitle,
            items: validated.items,
          },
        }
      }
    } catch (error: unknown) {
      if (!isActive() || !isCurrentReadyHostTransport(transport)) {
        return null
      }
      lastError = error
    }
  }

  return {
    outcome: { action: "keep" },
    ...(lastError !== undefined ? { error: lastError } : {}),
  }
}

export interface UsePluginTimelineTransformOptions {
  enabled?: boolean
  plugins: readonly InstalledPlugin[] | undefined
  transport: Transport | null
  scopeKey: string
  itemType: TimelineSourceType
  phase: TimelineTransformPhase
  conversationId: number | null
  locale?: string
  item: TimelineSourceItem | null
  streamingDebounceMs?: number
}

const KEEP_OUTCOME: PluginTimelineTransformOutcome = { action: "keep" }

export function usePluginTimelineTransform({
  enabled = true,
  plugins,
  transport,
  scopeKey,
  itemType,
  phase,
  conversationId,
  locale,
  item,
  streamingDebounceMs = 120,
}: UsePluginTimelineTransformOptions): {
  outcome: PluginTimelineTransformOutcome
  error?: unknown
} {
  const matchingTransformers = useMemo(
    () =>
      enabled && item
        ? selectPluginTimelineTransformers(
            plugins,
            itemType,
            item.toolName,
            locale
          )
        : [],
    [enabled, item, itemType, locale, plugins]
  )
  const transformerSignature = useMemo(
    () =>
      matchingTransformers
        .map(
          (t) =>
            `${t.key}:${t.rendererKind}@${t.rendererVersion}:${t.method}:${t.rendererTitle}`
        )
        .join("|"),
    [matchingTransformers]
  )
  const wireItem = useMemo(
    () => (item ? prepareTimelineTransformItem(item) : null),
    [item]
  )
  const itemJson = useMemo(
    () => (wireItem ? JSON.stringify(wireItem) : ""),
    [wireItem]
  )
  const snapshotKey =
    enabled && transport && wireItem && matchingTransformers.length > 0
      ? `${scopeKey}|${conversationId ?? "draft"}|${itemType}|${phase}|${locale ?? ""}|${transformerSignature}|${itemJson}`
      : ""

  const [snapshot, setSnapshot] = useState<{
    transport: Transport
    scopeKey: string
    conversationId: number | null
    sourceItemId: string
    outcome: PluginTimelineTransformOutcome
    error?: unknown
  }>()
  const requestSeqRef = useRef(0)

  useEffect(() => {
    if (
      !enabled ||
      !transport ||
      !wireItem ||
      matchingTransformers.length === 0 ||
      !snapshotKey
    ) {
      return
    }
    let active = true
    const seq = ++requestSeqRef.current
    const isCurrent = () => active && requestSeqRef.current === seq

    const execute = () => {
      void runPluginTimelineTransforms({
        transport,
        transformers: matchingTransformers,
        itemType,
        phase,
        conversationId,
        locale,
        item: wireItem,
        isActive: isCurrent,
      }).then((result) => {
        if (!result || !isCurrent()) return
        setSnapshot({
          transport,
          scopeKey,
          conversationId,
          sourceItemId: wireItem.id,
          outcome: result.outcome,
          error: result.error,
        })
      })
    }

    if (phase === "streaming" && streamingDebounceMs > 0) {
      const timer = setTimeout(execute, streamingDebounceMs)
      return () => {
        active = false
        clearTimeout(timer)
      }
    }
    execute()
    return () => {
      active = false
    }
  }, [
    conversationId,
    enabled,
    itemType,
    locale,
    matchingTransformers,
    phase,
    scopeKey,
    snapshotKey,
    streamingDebounceMs,
    transport,
    wireItem,
  ])

  if (
    !enabled ||
    !transport ||
    !wireItem ||
    matchingTransformers.length === 0 ||
    !snapshot ||
    snapshot.transport !== transport ||
    snapshot.scopeKey !== scopeKey ||
    snapshot.conversationId !== conversationId ||
    snapshot.sourceItemId !== wireItem.id
  ) {
    return { outcome: KEEP_OUTCOME }
  }

  if (
    snapshot.outcome.action === "replace" ||
    snapshot.outcome.action === "omit"
  ) {
    const owner = snapshot.outcome
    const stillRegistered = matchingTransformers.some(
      (transformer) =>
        transformer.pluginId === owner.pluginId &&
        transformer.id === owner.transformerId
    )
    if (!stillRegistered) {
      return { outcome: KEEP_OUTCOME }
    }
  }

  return {
    outcome: snapshot.outcome,
    ...(snapshot.error !== undefined ? { error: snapshot.error } : {}),
  }
}
