import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import type {
  InstalledPlugin,
  PluginPublishedEvent,
  PluginServiceDependency,
  PluginSurfaceEventTarget,
} from "./types"

function hasControlChars(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i)
    if (code <= 0x1f || code === 0x7f) return true
  }
  return false
}

function isNonBlankSafeText(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.trim().length > 0 &&
    !hasControlChars(value)
  )
}

function isNonNegativeSafeInteger(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0
}

/**
 * Validate and normalize a typed `PluginPublishedEvent` received on
 * `host-plugins://plugin-event`. Returns `null` for malformed payloads.
 */
export function parsePluginPublishedEvent(
  raw: unknown
): PluginPublishedEvent | null {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    return null
  }
  const record = raw as Record<string, unknown>
  if (
    !isNonBlankSafeText(record.pluginId) ||
    !isNonBlankSafeText(record.event) ||
    !isNonBlankSafeText(record.emittedAt) ||
    !("payload" in record) ||
    record.payload === undefined
  ) {
    return null
  }

  const scope = record.scope
  if (scope === "host") {
    if (record.folderId !== null || record.conversationId !== null) {
      return null
    }
    return {
      pluginId: record.pluginId,
      event: record.event,
      scope: "host",
      folderId: null,
      conversationId: null,
      payload: record.payload,
      emittedAt: record.emittedAt,
    }
  }

  if (scope === "workspace") {
    if (
      !isNonNegativeSafeInteger(record.folderId) ||
      record.conversationId !== null
    ) {
      return null
    }
    return {
      pluginId: record.pluginId,
      event: record.event,
      scope: "workspace",
      folderId: record.folderId,
      conversationId: null,
      payload: record.payload,
      emittedAt: record.emittedAt,
    }
  }

  if (scope === "session") {
    if (!isNonNegativeSafeInteger(record.conversationId)) {
      return null
    }
    const folderId = record.folderId
    if (folderId !== null && !isNonNegativeSafeInteger(folderId)) {
      return null
    }
    return {
      pluginId: record.pluginId,
      event: record.event,
      scope: "session",
      folderId,
      conversationId: record.conversationId,
      payload: record.payload,
      emittedAt: record.emittedAt,
    }
  }

  return null
}

/**
 * Determine whether a validated `PluginPublishedEvent` may be delivered to a
 * given plugin client surface without leaking across plugins, workspaces, or
 * conversations.
 */
export function matchesPluginPublishedEventScope(
  event: PluginPublishedEvent,
  target: PluginSurfaceEventTarget
): boolean {
  if (event.pluginId !== target.pluginId) {
    return false
  }
  if (event.scope === "host") {
    return event.folderId === null && event.conversationId === null
  }
  if (event.scope === "workspace") {
    return (
      isNonNegativeSafeInteger(event.folderId) &&
      event.conversationId === null &&
      typeof target.folderId === "number" &&
      target.folderId === event.folderId
    )
  }
  if (event.scope === "session") {
    if (
      !isNonNegativeSafeInteger(event.conversationId) ||
      typeof target.conversationId !== "number" ||
      target.conversationId !== event.conversationId
    ) {
      return false
    }
    if (event.folderId !== null) {
      return (
        typeof target.folderId === "number" &&
        target.folderId === event.folderId
      )
    }
    return true
  }
  return false
}

/**
 * Format a `services.requires` entry for display in contracts/capabilities
 * summaries, including `minVersion` (> 1) and P1-5 pinned `providerPluginId`.
 */
export function formatServiceDependencyLabel(
  dependency: PluginServiceDependency
): string {
  const versioned =
    dependency.minVersion != null && dependency.minVersion > 1
      ? `${dependency.service} >= v${dependency.minVersion}`
      : dependency.service
  const pinned = dependency.providerPluginId?.trim()
  return pinned ? `${versioned} (${pinned})` : versioned
}

/**
 * Return enabled plugins that have a transitive strong service dependency on
 * `providerPluginId`, matching backend cascade deactivation semantics.
 */
export function findEnabledServiceDependents(
  plugins: readonly InstalledPlugin[] | undefined,
  providerPluginId: string
): InstalledPlugin[] {
  if (!plugins?.length) return []
  const enabledById = new Map<string, InstalledPlugin>()
  for (const plugin of plugins) {
    if (plugin.enabled) {
      enabledById.set(plugin.manifest.id, plugin)
    }
  }
  if (!enabledById.has(providerPluginId)) return []

  const affected = new Set<string>([providerPluginId])
  const result: InstalledPlugin[] = []
  let grew = true

  while (grew) {
    grew = false
    const withdrawnServices = new Map<string, string>()
    for (const id of affected) {
      const provider = enabledById.get(id)
      for (const service of provider?.manifest.services?.provides ?? []) {
        withdrawnServices.set(service.name, id)
      }
    }
    if (withdrawnServices.size === 0) break

    for (const plugin of enabledById.values()) {
      if (affected.has(plugin.manifest.id)) continue
      const depends = (plugin.manifest.services?.requires ?? []).some((req) => {
        if (req.optional) return false
        const ownerId = withdrawnServices.get(req.service)
        if (!ownerId) return false
        const pinned = req.providerPluginId?.trim()
        return !pinned || pinned === ownerId
      })
      if (depends) {
        affected.add(plugin.manifest.id)
        result.push(plugin)
        grew = true
      }
    }
  }

  return result
}

function readRawI18nParams(error: unknown): Record<string, string> | null {
  const appError = extractAppCommandError(error)
  if (appError?.i18n_params) return appError.i18n_params
  if (typeof error !== "object" || error === null) return null
  const raw = (error as Record<string, unknown>).i18nParams
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    return null
  }
  const out: Record<string, string> = {}
  for (const [key, value] of Object.entries(raw as Record<string, unknown>)) {
    if (typeof value === "string") out[key] = value
    else if (typeof value === "number" || typeof value === "boolean") {
      out[key] = String(value)
    }
  }
  return Object.keys(out).length > 0 ? out : null
}

export type HostPluginErrorMessageKey =
  | "serviceConflict"
  | "servicesMissing"
  | "servicesIncompatible"
  | "servicesMissingAndIncompatible"

export type HostPluginErrorTranslator = (
  key: HostPluginErrorMessageKey,
  params?: Record<string, string | number>
) => string

/**
 * Format host plugin command errors, producing localized messages for
 * structured `already_exists` service conflicts and `dependency_missing`
 * service dependency failures.
 */
export function formatHostPluginError(
  error: unknown,
  translate: HostPluginErrorTranslator
): string {
  const appError = extractAppCommandError(error)
  const params = readRawI18nParams(error)

  if (
    appError?.code === "already_exists" ||
    appError?.i18n_key === "errors.hostPluginServiceConflict"
  ) {
    const service = params?.service?.trim()
    const providerId = params?.providerId?.trim()
    if (service && providerId) {
      return translate("serviceConflict", { service, providerId })
    }
  }

  if (
    appError?.code === "dependency_missing" ||
    appError?.i18n_key === "errors.hostPluginServicesUnavailable"
  ) {
    const missingServices = params?.missingServices?.trim() ?? ""
    const incompatibleServices = params?.incompatibleServices?.trim() ?? ""
    if (missingServices && incompatibleServices) {
      return translate("servicesMissingAndIncompatible", {
        missingServices,
        incompatibleServices,
      })
    }
    if (missingServices) {
      return translate("servicesMissing", { missingServices })
    }
    if (incompatibleServices) {
      return translate("servicesIncompatible", { incompatibleServices })
    }
  }

  return toErrorMessage(error)
}
