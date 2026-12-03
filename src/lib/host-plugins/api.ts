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
  PluginUpdateResult,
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
  if (result?.updated) {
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

  return useMemo(
    () => ({
      host,
      apply,
      previewInstall,
      confirmInstall,
      update,
      fetchIndex,
    }),
    [host, apply, previewInstall, confirmInstall, update, fetchIndex]
  )
}
