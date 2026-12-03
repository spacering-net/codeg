"use client"

import { useCallback, useMemo } from "react"
import { invalidateHostPluginsCache, setHostPluginsCacheData } from "./store"
import {
  getCurrentHostSnapshot,
  isBoundHostCurrent,
  useReadyHostTarget,
} from "./transport-scope"
import type {
  BoundHostTarget,
  InstalledPlugin,
  PluginIndex,
  PluginInstallPreview,
  PluginMutation,
  PluginSettingsSnapshot,
  PluginUpdateResult,
  PluginUsageQueryResult,
} from "./types"

export class StaleHostError extends Error {
  readonly code = "stale_host"

  constructor(
    message = "The connected host changed before this action could complete."
  ) {
    super(message)
    this.name = "StaleHostError"
  }
}

export function isStaleHostError(error: unknown): error is StaleHostError {
  return error instanceof StaleHostError
}

function resolveBoundHost(host?: BoundHostTarget): BoundHostTarget {
  if (host) {
    if (!isBoundHostCurrent(host)) {
      throw new StaleHostError()
    }
    return host
  }
  const current = getCurrentHostSnapshot()
  if (!current.scope.transportReady || !current.boundTarget) {
    throw new StaleHostError("Connected host is not ready.")
  }
  return current.boundTarget
}

export async function applyHostPlugin(
  mutation: PluginMutation,
  host?: BoundHostTarget
): Promise<InstalledPlugin[]> {
  const target = resolveBoundHost(host)
  const catalog = await target.transport.call<InstalledPlugin[]>(
    "host_plugins_apply",
    { mutation }
  )
  if (Array.isArray(catalog)) {
    setHostPluginsCacheData(target.transport, catalog, target.generation)
  } else {
    invalidateHostPluginsCache(target.transport, target.generation)
  }
  return catalog
}

export async function previewHostPluginInstall(
  input: string,
  registry: "npm" | "mirror",
  expected?: { id: string; version: string },
  host?: BoundHostTarget
): Promise<PluginInstallPreview> {
  const target = resolveBoundHost(host)
  return target.transport.call<PluginInstallPreview>(
    "host_plugins_preview_install",
    { input, registry, expected }
  )
}

export async function previewHostPluginManifest(
  manifest: string,
  host?: BoundHostTarget
): Promise<PluginInstallPreview> {
  const target = resolveBoundHost(host)
  return target.transport.call<PluginInstallPreview>(
    "host_plugins_preview_manifest",
    { manifest }
  )
}

export async function confirmHostPluginInstall(
  ticket: string,
  host?: BoundHostTarget
): Promise<InstalledPlugin[]> {
  const target = resolveBoundHost(host)
  const catalog = await target.transport.call<InstalledPlugin[]>(
    "host_plugins_confirm_install",
    { ticket }
  )
  if (Array.isArray(catalog)) {
    setHostPluginsCacheData(target.transport, catalog, target.generation)
  } else {
    invalidateHostPluginsCache(target.transport, target.generation)
  }
  return catalog
}

export async function updateHostPlugin(
  pluginId: string,
  host?: BoundHostTarget
): Promise<PluginUpdateResult> {
  const target = resolveBoundHost(host)
  const result = await target.transport.call<PluginUpdateResult>(
    "host_plugins_update",
    { pluginId }
  )
  if (result?.updated || result?.disabledForUpdate) {
    invalidateHostPluginsCache(target.transport, target.generation)
  }
  return result
}

export async function fetchHostPluginIndex(
  url: string,
  host?: BoundHostTarget
): Promise<PluginIndex> {
  const target = resolveBoundHost(host)
  return target.transport.call<PluginIndex>("host_plugins_fetch_index", { url })
}

export interface CallHostPluginOptions {
  host?: BoundHostTarget
  conversationId?: number | null
  folderId?: number | null
}

export async function callHostPlugin<T = unknown>(
  pluginId: string,
  method: string,
  input: unknown,
  options?: CallHostPluginOptions
): Promise<T> {
  const target = resolveBoundHost(options?.host)
  const args: Record<string, unknown> = { pluginId, method, input }
  if (options?.conversationId != null) {
    args.conversationId = options.conversationId
  }
  if (options?.folderId != null) {
    args.folderId = options.folderId
  }
  return target.transport.call<T>("host_plugins_call", args)
}

export async function readHostPluginSettings(
  pluginId: string,
  host?: BoundHostTarget
): Promise<PluginSettingsSnapshot> {
  const target = resolveBoundHost(host)
  return target.transport.call<PluginSettingsSnapshot>(
    "host_plugins_settings",
    {
      pluginId,
      request: { type: "read" },
    }
  )
}

export async function saveHostPluginSettings(
  pluginId: string,
  revision: number,
  value: unknown,
  host?: BoundHostTarget
): Promise<PluginSettingsSnapshot> {
  const target = resolveBoundHost(host)
  return target.transport.call<PluginSettingsSnapshot>(
    "host_plugins_settings",
    {
      pluginId,
      request: { type: "save", revision, value },
    }
  )
}

export interface QueryHostPluginUsageOptions {
  locale?: string
  host?: BoundHostTarget
}

export async function queryHostPluginUsage(
  pluginId: string,
  sourceId: string,
  options?: QueryHostPluginUsageOptions
): Promise<PluginUsageQueryResult> {
  const target = resolveBoundHost(options?.host)
  const args: Record<string, unknown> = { pluginId, sourceId }
  if (options?.locale !== undefined) {
    args.locale = options.locale
  }
  const result = await target.transport.call<PluginUsageQueryResult>(
    "host_plugins_usage_query",
    args
  )
  if (!isBoundHostCurrent(target)) {
    throw new StaleHostError()
  }
  return result
}

export function useHostPluginActions() {
  const host = useReadyHostTarget()

  const requireHost = useCallback((): BoundHostTarget => {
    if (!host) {
      throw new StaleHostError()
    }
    return host
  }, [host])

  const apply = useCallback(
    (mutation: PluginMutation, target?: BoundHostTarget) =>
      applyHostPlugin(mutation, target ?? requireHost()),
    [requireHost]
  )

  const previewInstall = useCallback(
    (
      input: string,
      registry: "npm" | "mirror",
      expected?: { id: string; version: string },
      target?: BoundHostTarget
    ) =>
      previewHostPluginInstall(
        input,
        registry,
        expected,
        target ?? requireHost()
      ),
    [requireHost]
  )

  const previewManifest = useCallback(
    (manifest: string, target?: BoundHostTarget) =>
      previewHostPluginManifest(manifest, target ?? requireHost()),
    [requireHost]
  )

  const confirmInstall = useCallback(
    (ticket: string, target?: BoundHostTarget) =>
      confirmHostPluginInstall(ticket, target ?? requireHost()),
    [requireHost]
  )

  const update = useCallback(
    (pluginId: string, target?: BoundHostTarget) =>
      updateHostPlugin(pluginId, target ?? requireHost()),
    [requireHost]
  )

  const fetchIndex = useCallback(
    (url: string, target?: BoundHostTarget) =>
      fetchHostPluginIndex(url, target ?? requireHost()),
    [requireHost]
  )

  const call = useCallback(
    <T = unknown>(
      pluginId: string,
      method: string,
      input: unknown,
      options?: CallHostPluginOptions
    ) =>
      callHostPlugin<T>(pluginId, method, input, {
        ...options,
        host: options?.host ?? requireHost(),
      }),
    [requireHost]
  )

  const readSettings = useCallback(
    (pluginId: string, target?: BoundHostTarget) =>
      readHostPluginSettings(pluginId, target ?? requireHost()),
    [requireHost]
  )

  const saveSettings = useCallback(
    (
      pluginId: string,
      revision: number,
      value: unknown,
      target?: BoundHostTarget
    ) =>
      saveHostPluginSettings(
        pluginId,
        revision,
        value,
        target ?? requireHost()
      ),
    [requireHost]
  )

  const queryUsage = useCallback(
    (
      pluginId: string,
      sourceId: string,
      options?: QueryHostPluginUsageOptions
    ) =>
      queryHostPluginUsage(pluginId, sourceId, {
        ...options,
        host: options?.host ?? requireHost(),
      }),
    [requireHost]
  )

  return useMemo(
    () => ({
      host,
      apply,
      previewInstall,
      previewManifest,
      confirmInstall,
      update,
      fetchIndex,
      call,
      readSettings,
      saveSettings,
      queryUsage,
    }),
    [
      host,
      apply,
      previewInstall,
      previewManifest,
      confirmInstall,
      update,
      fetchIndex,
      call,
      readSettings,
      saveSettings,
      queryUsage,
    ]
  )
}
