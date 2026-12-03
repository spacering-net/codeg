"use client"

import { useEffect, useMemo, useRef, useState, type FormEvent } from "react"
import {
  AlertTriangle,
  FilePlus,
  Globe2,
  Info,
  Plus,
  RefreshCw,
  Settings2,
  ShieldAlert,
  ShieldCheck,
  Sparkles,
  Trash2,
} from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { HostPluginSurface } from "@/components/host-plugin-surface"
import { PluginUsageSourcesSection } from "@/components/settings/plugin-usage-sources"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { Switch } from "@/components/ui/switch"
import { toErrorMessage } from "@/lib/app-error"
import { isUnsupportedCommandError } from "@/lib/harness/errors"
import {
  StaleHostError,
  findEnabledServiceDependents,
  formatHostPluginError,
  formatServiceDependencyLabel,
  getPluginServerMethodNames,
  hasExtendedCapabilities,
  isBoundHostCurrent,
  isStaleHostError,
  resolvePluginCapabilities,
  resolvePluginHostSurface,
  resolvePluginText,
  selectPluginUsageSources,
  useHostPluginActions,
  useHostPlugins,
  type BoundHostTarget,
  type HostPluginManifest,
  type InstalledPlugin,
  type PluginCapabilitySummary,
  type PluginEventScope,
  type PluginIndex,
  type PluginInstallPreview,
  type PluginMutation,
  type PluginRiskLevel,
  type PluginSettingsSurfaceType,
} from "@/lib/host-plugins"
import type { Transport } from "@/lib/transport"

export function HostPluginSettings() {
  const t = useTranslations("HostPlugins")
  const locale = useLocale()
  const { data, error, refresh, transport, hostGeneration } = useHostPlugins()
  const actions = useHostPluginActions()
  const fileInput = useRef<HTMLInputElement>(null)
  const activeOpRef = useRef(0)
  const prevHostRef = useRef<{
    transport: Transport | null
    generation: number
  }>({ transport, generation: hostGeneration })
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<string>()
  const [notice, setNotice] = useState<string>()
  const [pendingJsonImport, setPendingJsonImport] = useState<{
    preview: PluginInstallPreview
    target: BoundHostTarget
  } | null>(null)
  const [pendingEnableReview, setPendingEnableReview] = useState<{
    plugin: InstalledPlugin
    target: BoundHostTarget
    reviewFingerprint?: string
  } | null>(null)
  const [activeSchemaSettings, setActiveSchemaSettings] = useState<{
    pluginId: string
    transport: Transport | null
    hostGeneration: number
  } | null>(null)
  const [activeSurface, setActiveSurface] = useState<{
    pluginId: string
    type: PluginSettingsSurfaceType
    panelId: string
    transport: Transport | null
    hostGeneration: number
  } | null>(null)
  const unavailable = isUnsupportedCommandError(error)
  const hasUsageSources = useMemo(
    () => selectPluginUsageSources(data, locale).length > 0,
    [data, locale]
  )

  useEffect(() => {
    const prev = prevHostRef.current
    if (prev.transport !== transport || prev.generation !== hostGeneration) {
      prevHostRef.current = { transport, generation: hostGeneration }
      activeOpRef.current += 1
      setBusy(false)
      setFailure(undefined)
      setNotice(undefined)
      setPendingJsonImport(null)
      setPendingEnableReview(null)
      setActiveSchemaSettings(null)
      setActiveSurface(null)
    }
  }, [transport, hostGeneration])

  const resolvedActiveSurface = useMemo(() => {
    if (
      !activeSurface ||
      activeSurface.transport !== transport ||
      activeSurface.hostGeneration !== hostGeneration ||
      !data
    ) {
      return null
    }
    const plugin = data.find(
      (item) => item.manifest.id === activeSurface.pluginId
    )
    if (!plugin) return null
    const panel = resolvePluginHostSurface(plugin, activeSurface.type, locale)
    if (!panel || panel.id !== activeSurface.panelId) return null
    return { plugin, type: activeSurface.type, panel }
  }, [activeSurface, data, hostGeneration, locale, transport])

  // Permanently clear open state on withdrawal (disable, remove, manifest update,
  // or host switch) so re-enabling a plugin never auto-reopens an old modal.
  if (activeSurface !== null && !resolvedActiveSurface) {
    setActiveSurface(null)
  }

  const resolvedSchemaSettingsPlugin = useMemo(() => {
    if (
      !activeSchemaSettings ||
      activeSchemaSettings.transport !== transport ||
      activeSchemaSettings.hostGeneration !== hostGeneration ||
      !data
    ) {
      return null
    }
    const plugin = data.find(
      (item) => item.manifest.id === activeSchemaSettings.pluginId
    )
    if (!plugin || !plugin.enabled || !plugin.manifest.settings?.schema) {
      return null
    }
    return plugin
  }, [activeSchemaSettings, data, hostGeneration, transport])

  if (activeSchemaSettings !== null && !resolvedSchemaSettingsPlugin) {
    setActiveSchemaSettings(null)
  }

  const runBound = async (
    boundTarget: BoundHostTarget | null,
    action: (target: BoundHostTarget, opId: number) => Promise<void>
  ) => {
    if (!boundTarget) {
      setFailure(t("hostChangedAborted"))
      return
    }
    const opId = ++activeOpRef.current
    setBusy(true)
    setFailure(undefined)
    setNotice(undefined)
    try {
      await action(boundTarget, opId)
    } catch (cause) {
      if (isStaleHostError(cause)) {
        setFailure(t("hostChangedAborted"))
      } else if (
        activeOpRef.current === opId &&
        isBoundHostCurrent(boundTarget)
      ) {
        setFailure(formatHostPluginError(cause, t))
      }
    } finally {
      if (activeOpRef.current === opId) {
        setBusy(false)
      }
    }
  }

  const apply = (
    boundTarget: BoundHostTarget | null,
    getMutation: () => PluginMutation | Promise<PluginMutation>
  ) =>
    runBound(boundTarget, async (target) => {
      const mutation = await getMutation()
      await actions.apply(mutation, target)
    })

  const controlsDisabled = busy || !data || !actions.host

  return (
    <div
      data-slot="host-plugin-settings-scroll"
      className="h-full min-h-0 w-full overflow-y-auto"
    >
      <div className="mx-auto w-full max-w-3xl space-y-4 p-4 sm:p-6">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <h1 className="text-base font-semibold">{t("title")}</h1>
          <div className="flex flex-wrap gap-2">
            <PluginIndexDialog
              disabled={controlsDisabled}
              transport={transport}
              hostGeneration={hostGeneration}
              onInstalled={() => {
                setFailure(undefined)
                setNotice(undefined)
              }}
            />
            <InstallSourceDialog
              disabled={controlsDisabled}
              transport={transport}
              hostGeneration={hostGeneration}
              onInstalled={() => {
                setFailure(undefined)
                setNotice(undefined)
              }}
            />
            <Button
              size="sm"
              variant="outline"
              disabled={controlsDisabled}
              onClick={() => fileInput.current?.click()}
            >
              <FilePlus />
              {t("import")}
            </Button>
          </div>
          <input
            ref={fileInput}
            type="file"
            accept=".json,application/json"
            className="hidden"
            onChange={(event) => {
              const file = event.currentTarget.files?.[0]
              event.currentTarget.value = ""
              if (!file) return
              // Capture the initiating host BEFORE reading the file asynchronously.
              const boundTarget = actions.host
              void runBound(boundTarget, async (target, opId) => {
                if (file.size > 64 * 1024) throw new Error(t("fileTooLarge"))
                const manifestText = await file.text()
                if (!isBoundHostCurrent(target)) {
                  throw new StaleHostError()
                }
                // P1-3: route local JSON manifest import through backend
                // `host_plugins_preview_manifest` for authoritative capability
                // extraction and a one-time confirmation ticket.
                const preview = await actions.previewManifest(
                  manifestText,
                  target
                )
                if (
                  activeOpRef.current !== opId ||
                  !isBoundHostCurrent(target)
                ) {
                  return
                }
                setPendingJsonImport({ preview, target })
              })
            }}
          />
        </div>
        {failure && (
          <p role="alert" className="text-sm text-destructive">
            {failure}
          </p>
        )}
        {notice && (
          <p role="status" className="text-sm text-muted-foreground">
            {notice}
          </p>
        )}
        {unavailable ? (
          <p className="text-sm text-muted-foreground">{t("unsupported")}</p>
        ) : error ? (
          <div className="flex flex-wrap items-center gap-2">
            <p role="alert" className="text-sm text-destructive">
              {toErrorMessage(error)}
            </p>
            <Button size="sm" variant="outline" onClick={refresh}>
              {t("retry")}
            </Button>
          </div>
        ) : !data || data.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t(data ? "empty" : "loading")}
          </p>
        ) : (
          <ul className="divide-y border-y">
            {data.map((plugin) => {
              const { manifest, enabled, source, capabilities } = plugin
              const pluginName = resolvePluginText(
                manifest.name,
                manifest.nameTranslations,
                locale
              )
              const detailSurface = resolvePluginHostSurface(
                plugin,
                "pluginDetail",
                locale
              )
              const activationSurface = resolvePluginHostSurface(
                plugin,
                "activationPanel",
                locale
              )
              const settingsSurface = resolvePluginHostSurface(
                plugin,
                "settingsPanel",
                locale
              )
              const resolvedCapabilities = resolvePluginCapabilities(
                capabilities,
                manifest
              )
              const showRiskSummary =
                capabilities !== undefined ||
                hasExtendedCapabilities(resolvedCapabilities)
              return (
                <li key={manifest.id} className="flex items-start gap-3 py-3">
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="break-words text-sm font-medium">
                        {pluginName}
                      </span>
                      {showRiskSummary && (
                        <RiskBadge riskLevel={resolvedCapabilities.riskLevel} />
                      )}
                    </div>
                    <div className="break-all text-xs text-muted-foreground">
                      {manifest.id} · {manifest.version}
                    </div>
                    {source && (
                      <div
                        className="break-all text-xs text-muted-foreground"
                        title={sourceText(source)}
                      >
                        {sourceText(source)}
                      </div>
                    )}
                    {showRiskSummary && (
                      <InstalledCapabilityChips
                        capabilities={resolvedCapabilities}
                      />
                    )}
                    <PluginContractsSummary
                      manifest={manifest}
                      locale={locale}
                    />
                  </div>
                  <div className="flex shrink-0 items-center gap-1.5">
                    {detailSurface && (
                      <Button
                        size="icon-sm"
                        variant="ghost"
                        title={detailSurface.title}
                        aria-label={detailSurface.title}
                        onClick={() =>
                          setActiveSurface({
                            pluginId: manifest.id,
                            type: "pluginDetail",
                            panelId: detailSurface.id,
                            transport,
                            hostGeneration,
                          })
                        }
                      >
                        <Info />
                      </Button>
                    )}
                    {activationSurface && (
                      <Button
                        size="icon-sm"
                        variant="ghost"
                        title={activationSurface.title}
                        aria-label={activationSurface.title}
                        onClick={() =>
                          setActiveSurface({
                            pluginId: manifest.id,
                            type: "activationPanel",
                            panelId: activationSurface.id,
                            transport,
                            hostGeneration,
                          })
                        }
                      >
                        <Sparkles />
                      </Button>
                    )}
                    {settingsSurface ? (
                      <Button
                        size="icon-sm"
                        variant="ghost"
                        title={settingsSurface.title}
                        aria-label={settingsSurface.title}
                        onClick={() =>
                          setActiveSurface({
                            pluginId: manifest.id,
                            type: "settingsPanel",
                            panelId: settingsSurface.id,
                            transport,
                            hostGeneration,
                          })
                        }
                      >
                        <Settings2 />
                      </Button>
                    ) : enabled && manifest.settings?.schema ? (
                      <Button
                        size="icon-sm"
                        variant="ghost"
                        title={t("pluginSettings", { name: pluginName })}
                        aria-label={t("pluginSettings", { name: pluginName })}
                        onClick={() =>
                          setActiveSchemaSettings({
                            pluginId: manifest.id,
                            transport,
                            hostGeneration,
                          })
                        }
                      >
                        <Settings2 />
                      </Button>
                    ) : null}
                    {source && (
                      <Button
                        size="icon-sm"
                        variant="ghost"
                        className="text-muted-foreground"
                        title={t("update", { name: pluginName })}
                        aria-label={t("update", { name: pluginName })}
                        disabled={busy || !actions.host}
                        onClick={() => {
                          const boundTarget = actions.host
                          void runBound(boundTarget, async (target, opId) => {
                            const { updated, version, disabledForUpdate } =
                              await actions.update(manifest.id, target)
                            if (
                              activeOpRef.current === opId &&
                              isBoundHostCurrent(target)
                            ) {
                              setNotice(
                                disabledForUpdate
                                  ? t("updatedServerDisabled", {
                                      name: pluginName,
                                      version,
                                    })
                                  : t(updated ? "updated" : "upToDate", {
                                      name: pluginName,
                                      version,
                                    })
                              )
                            }
                          })
                        }}
                      >
                        <RefreshCw />
                      </Button>
                    )}
                    <Switch
                      aria-label={t("enable", { name: pluginName })}
                      checked={enabled}
                      disabled={busy || !actions.host}
                      onCheckedChange={(next) => {
                        if (
                          next &&
                          (plugin.requiresReview === true ||
                            resolvedCapabilities.riskLevel === "native")
                        ) {
                          const boundTarget = actions.host
                          if (!boundTarget) {
                            setFailure(t("hostChangedAborted"))
                            return
                          }
                          setFailure(undefined)
                          setNotice(undefined)
                          setPendingEnableReview({
                            plugin,
                            target: boundTarget,
                            reviewFingerprint: plugin.reviewFingerprint,
                          })
                          return
                        }
                        const dependents = !next
                          ? findEnabledServiceDependents(data, manifest.id)
                          : []
                        void runBound(actions.host, async (target, opId) => {
                          await actions.apply(
                            {
                              type: "setEnabled",
                              id: manifest.id,
                              enabled: next,
                            },
                            target
                          )
                          if (
                            dependents.length > 0 &&
                            activeOpRef.current === opId &&
                            isBoundHostCurrent(target)
                          ) {
                            setNotice(
                              t("dependentsDisabledNotice", {
                                dependents: dependents
                                  .map((dep) =>
                                    resolvePluginText(
                                      dep.manifest.name,
                                      dep.manifest.nameTranslations,
                                      locale
                                    )
                                  )
                                  .join(", "),
                              })
                            )
                          }
                        })
                      }}
                    />
                    <Button
                      size="icon-sm"
                      variant="ghost"
                      className="text-muted-foreground hover:text-destructive"
                      title={t("remove", { name: pluginName })}
                      aria-label={t("remove", { name: pluginName })}
                      disabled={busy || !actions.host}
                      onClick={() => {
                        const dependents = findEnabledServiceDependents(
                          data,
                          manifest.id
                        )
                        void runBound(actions.host, async (target, opId) => {
                          await actions.apply(
                            {
                              type: "remove",
                              id: manifest.id,
                            },
                            target
                          )
                          if (
                            dependents.length > 0 &&
                            activeOpRef.current === opId &&
                            isBoundHostCurrent(target)
                          ) {
                            setNotice(
                              t("dependentsDisabledNotice", {
                                dependents: dependents
                                  .map((dep) =>
                                    resolvePluginText(
                                      dep.manifest.name,
                                      dep.manifest.nameTranslations,
                                      locale
                                    )
                                  )
                                  .join(", "),
                              })
                            )
                          }
                        })
                      }}
                    >
                      <Trash2 />
                    </Button>
                  </div>
                </li>
              )
            })}
          </ul>
        )}
        {pendingJsonImport && (
          <Dialog
            open
            onOpenChange={(next) => {
              if (!next && !busy) setPendingJsonImport(null)
            }}
          >
            <DialogContent className="max-w-2xl" showCloseButton={!busy}>
              <DialogHeader>
                <DialogTitle>{t("reviewInstall")}</DialogTitle>
                <DialogDescription>{t("sourceDescription")}</DialogDescription>
              </DialogHeader>
              <InstallReview
                preview={pendingJsonImport.preview}
                busy={busy}
                onBack={() => setPendingJsonImport(null)}
                onConfirm={async () => {
                  const current = pendingJsonImport
                  if (!current) return
                  await runBound(current.target, async (target) => {
                    await actions.confirmInstall(current.preview.ticket, target)
                  })
                  setPendingJsonImport(null)
                }}
              />
            </DialogContent>
          </Dialog>
        )}
        {pendingEnableReview && (
          <Dialog
            open
            onOpenChange={(next) => {
              if (!next && !busy) setPendingEnableReview(null)
            }}
          >
            <DialogContent className="max-w-2xl" showCloseButton={!busy}>
              <DialogHeader>
                <DialogTitle>{t("reviewEnableTitle")}</DialogTitle>
                <DialogDescription>
                  {t("reviewEnableDescription")}
                </DialogDescription>
              </DialogHeader>
              <InstallReview
                preview={{
                  ticket: "",
                  manifest: pendingEnableReview.plugin.manifest,
                  source: pendingEnableReview.plugin.source,
                  capabilities: pendingEnableReview.plugin.capabilities,
                }}
                busy={busy}
                confirmLabel={t("enablePluginConfirm")}
                confirmingLabel={t("enablingPlugin")}
                onBack={() => setPendingEnableReview(null)}
                onConfirm={async () => {
                  const current = pendingEnableReview
                  if (!current) return
                  await apply(current.target, () => ({
                    type: "setEnabled",
                    id: current.plugin.manifest.id,
                    enabled: true,
                    reviewAcknowledged: true,
                    ...(current.reviewFingerprint !== undefined
                      ? { reviewFingerprint: current.reviewFingerprint }
                      : {}),
                  }))
                  setPendingEnableReview(null)
                }}
              />
            </DialogContent>
          </Dialog>
        )}
        {!unavailable && hasUsageSources && <PluginUsageSourcesSection />}
        {resolvedActiveSurface && (
          <PluginSettingsSurfaceDialog
            plugin={resolvedActiveSurface.plugin}
            type={resolvedActiveSurface.type}
            panel={resolvedActiveSurface.panel}
            onClose={() => setActiveSurface(null)}
          />
        )}
        {resolvedSchemaSettingsPlugin && actions.host && (
          <PluginSchemaSettingsDialog
            key={`${resolvedSchemaSettingsPlugin.manifest.id}:${hostGeneration}`}
            plugin={resolvedSchemaSettingsPlugin}
            target={actions.host}
            onClose={() => setActiveSchemaSettings(null)}
          />
        )}
      </div>
    </div>
  )
}

function PluginSettingsSurfaceDialog({
  plugin,
  type,
  panel,
  onClose,
}: {
  plugin: InstalledPlugin
  type: PluginSettingsSurfaceType
  panel: { id: string; title: string }
  onClose: () => void
}) {
  const t = useTranslations("HostPlugins")
  const locale = useLocale()
  const { manifest, source } = plugin
  const pluginName = resolvePluginText(
    manifest.name,
    manifest.nameTranslations,
    locale
  )
  return (
    <Dialog
      open
      onOpenChange={(nextOpen) => {
        if (!nextOpen) onClose()
      }}
    >
      <DialogContent
        {...(type === "settingsPanel"
          ? { "aria-describedby": undefined }
          : undefined)}
      >
        <DialogHeader>
          <DialogTitle>{panel.title}</DialogTitle>
          {type !== "settingsPanel" && (
            <DialogDescription>
              {pluginName} ·{" "}
              {t(type === "pluginDetail" ? "pluginDetail" : "activationPanel")}
            </DialogDescription>
          )}
        </DialogHeader>
        {type === "pluginDetail" && (
          <div className="grid gap-1 rounded-lg border p-3 text-xs text-muted-foreground">
            <p className="break-all">
              {manifest.id} · {manifest.version}
            </p>
            {source && <p className="break-all">{sourceText(source)}</p>}
            {manifest.client && (
              <p className="break-all">
                {t("clientEntry", { entry: manifest.client.entry })}
              </p>
            )}
            <PluginContractsSummary manifest={manifest} locale={locale} />
          </div>
        )}
        <HostPluginSurface
          key={`${manifest.id}:${type}:${panel.id}`}
          pluginId={manifest.id}
          title={panel.title}
          context={{ type, id: panel.id }}
        />
      </DialogContent>
    </Dialog>
  )
}

interface PendingInstallPreview {
  preview: PluginInstallPreview
  target: BoundHostTarget
}

function PluginIndexDialog({
  disabled,
  transport,
  hostGeneration,
  onInstalled,
}: {
  disabled: boolean
  transport: Transport | null
  hostGeneration: number
  onInstalled: () => void
}) {
  const t = useTranslations("HostPlugins")
  const actions = useHostPluginActions()
  const opRef = useRef(0)
  const prevHostRef = useRef<{
    transport: Transport | null
    generation: number
  }>({ transport, generation: hostGeneration })
  const [open, setOpen] = useState(false)
  const [url, setUrl] = useState("")
  const [savedUrls, setSavedUrls] = useState(readSavedIndexUrls)
  const [index, setIndex] = useState<PluginIndex>()
  const [selectedVersions, setSelectedVersions] = useState<
    Record<string, string>
  >({})
  const [installed, setInstalled] = useState<string>()
  const [pendingPreview, setPendingPreview] = useState<PendingInstallPreview>()
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<string>()

  useEffect(() => {
    const prev = prevHostRef.current
    if (prev.transport !== transport || prev.generation !== hostGeneration) {
      prevHostRef.current = { transport, generation: hostGeneration }
      opRef.current += 1
      setOpen(false)
      setPendingPreview(undefined)
      setIndex(undefined)
      setInstalled(undefined)
      setFailure(undefined)
      setBusy(false)
    }
  }, [transport, hostGeneration])

  const load = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (busy || !url.trim() || !actions.host) return
    const target = actions.host
    const opId = ++opRef.current
    setBusy(true)
    setFailure(undefined)
    setInstalled(undefined)
    try {
      const next = await actions.fetchIndex(url, target)
      if (opRef.current !== opId || !isBoundHostCurrent(target)) return
      setIndex(next)
      const normalizedUrl = url.trim()
      setSavedUrls((previous) => {
        const updated = [
          normalizedUrl,
          ...previous.filter((item) => item !== normalizedUrl),
        ].slice(0, 8)
        window.localStorage.setItem(
          "codeg.hostPlugins.indexUrls",
          JSON.stringify(updated)
        )
        return updated
      })
      setSelectedVersions(
        Object.fromEntries(
          next.plugins.map((plugin) => [plugin.id, plugin.versions[0].version])
        )
      )
    } catch (error) {
      if (opRef.current !== opId) return
      setFailure(
        isStaleHostError(error)
          ? t("hostChangedAborted")
          : toErrorMessage(error)
      )
    } finally {
      if (opRef.current === opId) {
        setBusy(false)
      }
    }
  }

  const review = async (pluginId: string) => {
    const plugin = index?.plugins.find((item) => item.id === pluginId)
    if (!plugin || busy || !actions.host) return
    const version =
      plugin.versions.find(
        (item) => item.version === selectedVersions[plugin.id]
      ) ?? plugin.versions[0]
    const target = actions.host
    const opId = ++opRef.current
    setBusy(true)
    setFailure(undefined)
    try {
      const preview = await actions.previewInstall(
        version.source,
        version.registry,
        {
          id: plugin.id,
          version: version.version,
        },
        target
      )
      if (opRef.current !== opId || !isBoundHostCurrent(target)) return
      setPendingPreview({ preview, target })
    } catch (error) {
      if (opRef.current !== opId) return
      setFailure(
        isStaleHostError(error)
          ? t("hostChangedAborted")
          : isUnsupportedCommandError(error)
            ? t("sourceUnsupported")
            : toErrorMessage(error)
      )
    } finally {
      if (opRef.current === opId) {
        setBusy(false)
      }
    }
  }

  const install = async (pending: PendingInstallPreview) => {
    const opId = ++opRef.current
    setBusy(true)
    try {
      await actions.confirmInstall(pending.preview.ticket, pending.target)
      if (opRef.current !== opId || !isBoundHostCurrent(pending.target)) return
      setInstalled(pending.preview.manifest.id)
      onInstalled()
    } catch (error) {
      if (opRef.current !== opId) return
      setFailure(
        isStaleHostError(error)
          ? t("hostChangedAborted")
          : formatHostPluginError(error, t)
      )
    } finally {
      if (opRef.current === opId) {
        setPendingPreview(undefined)
        setBusy(false)
      }
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (busy) return
        setOpen(next)
        if (!next) {
          setPendingPreview(undefined)
          setFailure(undefined)
        }
      }}
    >
      <DialogTrigger asChild>
        <Button size="sm" variant="outline" disabled={disabled}>
          <Globe2 />
          {t("discover")}
        </Button>
      </DialogTrigger>
      <DialogContent className="max-w-2xl" showCloseButton={!busy}>
        <DialogHeader>
          <DialogTitle>{t("discover")}</DialogTitle>
          <DialogDescription>{t("indexDescription")}</DialogDescription>
        </DialogHeader>
        {pendingPreview && (
          <InstallReview
            preview={pendingPreview.preview}
            busy={busy}
            onBack={() => setPendingPreview(undefined)}
            onConfirm={() => void install(pendingPreview)}
          />
        )}
        <form
          hidden={!!pendingPreview}
          className={pendingPreview ? "hidden" : "grid gap-4"}
          onSubmit={load}
        >
          <label className="grid gap-2 text-sm">
            {t("indexUrl")}
            {savedUrls.length > 0 && (
              <select
                className="h-9 rounded-md border bg-background px-2"
                aria-label={t("savedIndexes")}
                value=""
                disabled={busy}
                onChange={(event) => {
                  if (event.target.value) setUrl(event.target.value)
                }}
              >
                <option value="">{t("savedIndexes")}</option>
                {savedUrls.map((savedUrl) => (
                  <option key={savedUrl} value={savedUrl}>
                    {savedUrl}
                  </option>
                ))}
              </select>
            )}
            <Input
              value={url}
              maxLength={2048}
              placeholder="https://example.com/codeg-plugins.json"
              onChange={(event) => setUrl(event.target.value)}
              disabled={busy}
            />
          </label>
          <DialogFooter>
            <Button
              variant="outline"
              type="button"
              disabled={busy}
              onClick={() => setOpen(false)}
            >
              {t("cancel")}
            </Button>
            <Button type="submit" disabled={busy || !url.trim()}>
              {t(busy ? "loading" : "loadIndex")}
            </Button>
          </DialogFooter>
        </form>
        {failure && (
          <p role="alert" className="text-sm text-destructive">
            {failure}
          </p>
        )}
        {index && !pendingPreview && (
          <div className="grid gap-3">
            <ul className="max-h-[min(50vh,28rem)] divide-y overflow-auto border-y">
              {index.plugins.map((plugin) => {
                const selected =
                  plugin.versions.find(
                    (item) => item.version === selectedVersions[plugin.id]
                  ) ?? plugin.versions[0]
                const isInstalled = installed === plugin.id
                return (
                  <li key={plugin.id} className="grid gap-2 py-3">
                    <div>
                      <div className="break-words text-sm font-medium">
                        {plugin.name}
                      </div>
                      <div className="break-all text-xs text-muted-foreground">
                        {plugin.id}
                      </div>
                      {plugin.description && (
                        <p className="mt-1 text-sm text-muted-foreground">
                          {plugin.description}
                        </p>
                      )}
                    </div>
                    <div className="flex flex-wrap items-center gap-2">
                      <select
                        className="h-8 min-w-28 rounded-md border bg-background px-2 text-sm"
                        aria-label={t("version", { name: plugin.name })}
                        value={selected.version}
                        disabled={busy || isInstalled}
                        onChange={(event) =>
                          setSelectedVersions((previous) => ({
                            ...previous,
                            [plugin.id]: event.target.value,
                          }))
                        }
                      >
                        {plugin.versions.map((item) => (
                          <option key={item.version} value={item.version}>
                            {item.version}
                          </option>
                        ))}
                      </select>
                      <span className="min-w-0 flex-1 break-all text-xs text-muted-foreground">
                        {selected.source}
                      </span>
                      <Button
                        size="sm"
                        disabled={busy || isInstalled}
                        onClick={() => void review(plugin.id)}
                      >
                        {isInstalled ? t("installed") : t("reviewInstall")}
                      </Button>
                    </div>
                  </li>
                )
              })}
            </ul>
          </div>
        )}
      </DialogContent>
    </Dialog>
  )
}

function readSavedIndexUrls() {
  if (typeof window === "undefined") return []
  try {
    const saved = JSON.parse(
      window.localStorage.getItem("codeg.hostPlugins.indexUrls") ?? "[]"
    )
    return Array.isArray(saved) &&
      saved.every((item): item is string => typeof item === "string")
      ? saved.slice(0, 8)
      : []
  } catch {
    return []
  }
}

function sourceText(source: NonNullable<InstalledPlugin["source"]>) {
  switch (source.type) {
    case "directory":
      return source.path
    case "gitHub":
      return `${source.repository}${source.directory ? `/${source.directory}` : ""}#${source.commit.slice(0, 12)}`
    case "npm":
      return `${source.package}@${source.version}`
  }
}

function InstallSourceDialog({
  disabled,
  transport,
  hostGeneration,
  onInstalled,
}: {
  disabled: boolean
  transport: Transport | null
  hostGeneration: number
  onInstalled: () => void
}) {
  const t = useTranslations("HostPlugins")
  const actions = useHostPluginActions()
  const opRef = useRef(0)
  const prevHostRef = useRef<{
    transport: Transport | null
    generation: number
  }>({ transport, generation: hostGeneration })
  const [open, setOpen] = useState(false)
  const [input, setInput] = useState("")
  const [registry, setRegistry] = useState<"npm" | "mirror">("npm")
  const [busy, setBusy] = useState(false)
  const [pendingPreview, setPendingPreview] = useState<PendingInstallPreview>()
  const [failure, setFailure] = useState<string>()

  useEffect(() => {
    const prev = prevHostRef.current
    if (prev.transport !== transport || prev.generation !== hostGeneration) {
      prevHostRef.current = { transport, generation: hostGeneration }
      opRef.current += 1
      setOpen(false)
      setPendingPreview(undefined)
      setFailure(undefined)
      setBusy(false)
    }
  }, [transport, hostGeneration])

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (busy) return
        setOpen(next)
        if (!next) {
          setPendingPreview(undefined)
          setFailure(undefined)
        }
      }}
    >
      <DialogTrigger asChild>
        <Button size="sm" disabled={disabled}>
          <Plus />
          {t("add")}
        </Button>
      </DialogTrigger>
      <DialogContent
        className={pendingPreview ? "max-w-2xl" : undefined}
        showCloseButton={!busy}
      >
        <DialogHeader>
          <DialogTitle>{t("add")}</DialogTitle>
          <DialogDescription>{t("sourceDescription")}</DialogDescription>
        </DialogHeader>
        {pendingPreview ? (
          <InstallReview
            preview={pendingPreview.preview}
            busy={busy}
            onBack={() => setPendingPreview(undefined)}
            onConfirm={async () => {
              const opId = ++opRef.current
              setBusy(true)
              try {
                await actions.confirmInstall(
                  pendingPreview.preview.ticket,
                  pendingPreview.target
                )
                if (
                  opRef.current !== opId ||
                  !isBoundHostCurrent(pendingPreview.target)
                ) {
                  return
                }
                setInput("")
                setOpen(false)
                onInstalled()
              } catch (error) {
                if (opRef.current !== opId) return
                setFailure(
                  isStaleHostError(error)
                    ? t("hostChangedAborted")
                    : formatHostPluginError(error, t)
                )
              } finally {
                if (opRef.current === opId) {
                  setPendingPreview(undefined)
                  setBusy(false)
                }
              }
            }}
          />
        ) : (
          <form
            className="grid gap-4"
            onSubmit={async (event) => {
              event.preventDefault()
              if (busy || !input.trim() || !actions.host) return
              const target = actions.host
              const opId = ++opRef.current
              setBusy(true)
              setFailure(undefined)
              try {
                const preview = await actions.previewInstall(
                  input,
                  registry,
                  undefined,
                  target
                )
                if (opRef.current !== opId || !isBoundHostCurrent(target)) {
                  return
                }
                setPendingPreview({ preview, target })
              } catch (error) {
                if (opRef.current !== opId) return
                if (isStaleHostError(error)) {
                  setFailure(t("hostChangedAborted"))
                } else if (isUnsupportedCommandError(error)) {
                  setFailure(t("sourceUnsupported"))
                } else {
                  setFailure(toErrorMessage(error))
                }
              } finally {
                if (opRef.current === opId) {
                  setBusy(false)
                }
              }
            }}
          >
            <label className="grid gap-2 text-sm">
              {t("source")}
              <Input
                value={input}
                maxLength={1024}
                placeholder="owner/repo, @scope/package"
                onChange={(event) => setInput(event.target.value)}
                disabled={busy}
              />
            </label>
            <label className="flex flex-wrap items-center justify-between gap-2 text-sm">
              {t("registry")}
              <select
                className="h-8 rounded-md border bg-background px-2"
                value={registry}
                disabled={busy}
                onChange={(event) =>
                  setRegistry(
                    event.target.value === "mirror" ? "mirror" : "npm"
                  )
                }
              >
                <option value="npm">npm</option>
                <option value="mirror">{t("mirror")}</option>
              </select>
            </label>
            <p className="text-sm text-muted-foreground">{t("sourceHint")}</p>
            {failure && (
              <p role="alert" className="text-sm text-destructive">
                {failure}
              </p>
            )}
            <DialogFooter>
              <Button
                variant="outline"
                type="button"
                disabled={busy}
                onClick={() => setOpen(false)}
              >
                {t("cancel")}
              </Button>
              <Button type="submit" disabled={busy || !input.trim()}>
                {t(busy ? "loading" : "reviewInstall")}
              </Button>
            </DialogFooter>
          </form>
        )}
      </DialogContent>
    </Dialog>
  )
}

function RiskBadge({ riskLevel }: { riskLevel: PluginRiskLevel }) {
  const t = useTranslations("HostPlugins")
  if (riskLevel === "native") {
    return (
      <Badge variant="destructive" data-risk-level="native">
        <ShieldAlert />
        {t("riskNative")}
      </Badge>
    )
  }
  if (riskLevel === "elevated") {
    return (
      <Badge
        variant="outline"
        data-risk-level="elevated"
        className="border-amber-400 bg-amber-50 text-amber-950 dark:border-amber-600 dark:bg-amber-950/40 dark:text-amber-100"
      >
        <AlertTriangle />
        {t("riskElevated")}
      </Badge>
    )
  }
  return (
    <Badge variant="secondary" data-risk-level="standard">
      <ShieldCheck />
      {t("riskStandard")}
    </Badge>
  )
}

function InstalledCapabilityChips({
  capabilities,
}: {
  capabilities: PluginCapabilitySummary
}) {
  const t = useTranslations("HostPlugins")
  const resolved = resolvePluginCapabilities(capabilities)
  if (!hasExtendedCapabilities(resolved)) return null

  const chipClass = "h-auto max-w-full whitespace-normal break-words text-left"

  return (
    <div className="mt-1.5 flex min-w-0 max-w-full flex-wrap gap-1.5">
      {resolved.acpProviders.length > 0 && (
        <Badge variant="destructive" className={chipClass}>
          {t("capabilityAcpProviders")}:{" "}
          {resolved.acpProviders.map((provider) => provider.name).join(", ")}
        </Badge>
      )}
      {resolved.hasServerRuntime && (
        <Badge variant="outline" className={chipClass}>
          {t("capabilityServerRuntime")}
        </Badge>
      )}
      {resolved.hasClientUi && (
        <Badge variant="outline" className={chipClass}>
          {t("capabilityClientUi")}
        </Badge>
      )}
      {resolved.lifecycleHooks.map((hook) => (
        <Badge
          key={`${hook.event}:${hook.blocking ? "blocking" : "observe"}`}
          variant={hook.blocking ? "destructive" : "outline"}
          className={chipClass}
        >
          {hook.event} · {t(hook.blocking ? "hookBlocking" : "hookObserve")}
        </Badge>
      ))}
      {resolved.writableFilePanels.length > 0 && (
        <Badge variant="outline" className={chipClass}>
          {t("capabilityWritableFilePanels")}:{" "}
          {resolved.writableFilePanels.join(", ")}
        </Badge>
      )}
      {resolved.modelTools.length > 0 && (
        <Badge variant="outline" className={chipClass}>
          {t("capabilityModelTools")}: {resolved.modelTools.join(", ")}
        </Badge>
      )}
      {resolved.servicesProvided.length > 0 && (
        <Badge variant="outline" className={chipClass}>
          {t("capabilityServicesProvided")}:{" "}
          {resolved.servicesProvided.join(", ")}
        </Badge>
      )}
      {resolved.servicesRequired.length > 0 && (
        <Badge variant="outline" className={chipClass}>
          {t("capabilityServicesRequired")}:{" "}
          {resolved.servicesRequired.join(", ")}
        </Badge>
      )}
    </div>
  )
}

function CapabilityItemList({
  label,
  items,
}: {
  label: string
  items: string[]
}) {
  if (items.length === 0) return null
  return (
    <div className="grid gap-1">
      <div className="text-xs font-medium text-muted-foreground">{label}</div>
      <div className="flex flex-wrap gap-1.5">
        {items.map((item) => (
          <code
            key={item}
            className="break-all rounded bg-muted px-1.5 py-0.5 font-mono text-xs"
          >
            {item}
          </code>
        ))}
      </div>
    </div>
  )
}

export function InstallReview({
  preview,
  busy,
  onBack,
  onConfirm,
  confirmLabel,
  confirmingLabel,
}: {
  preview: PluginInstallPreview
  busy: boolean
  onBack: () => void
  onConfirm: () => void
  confirmLabel?: string
  confirmingLabel?: string
}) {
  const t = useTranslations("HostPlugins")
  const locale = useLocale()
  const { manifest, source } = preview
  const pluginName = resolvePluginText(
    manifest.name,
    manifest.nameTranslations,
    locale
  )
  const capabilities = resolvePluginCapabilities(preview.capabilities, manifest)
  const isNative = capabilities.riskLevel === "native"
  const isElevated = capabilities.riskLevel === "elevated"
  const extended = hasExtendedCapabilities(capabilities)
  const serverMethodNames = getPluginServerMethodNames(manifest)

  return (
    <section className="grid min-w-0 gap-4" aria-label={t("reviewInstall")}>
      <div className="grid max-h-[min(55vh,28rem)] min-w-0 gap-3 overflow-auto pr-0.5">
        <div className="grid gap-1 rounded-lg border p-3 text-sm">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p className="break-words font-medium">{pluginName}</p>
            <RiskBadge riskLevel={capabilities.riskLevel} />
          </div>
          <p className="break-all text-muted-foreground">
            {manifest.id} · {manifest.version}
          </p>
          {source && (
            <p className="break-all">
              {source.type === "gitHub"
                ? `${source.repository}${source.directory ? `/${source.directory}` : ""}#${source.commit}`
                : sourceText(source)}
              {source.type === "npm" &&
                ` · ${source.registry === "mirror" ? t("mirror") : "npm"}`}
            </p>
          )}
          <PluginContractsSummary manifest={manifest} locale={locale} />
        </div>

        {isNative && (
          <div
            role="alert"
            data-risk-warning="native"
            className="grid gap-3 rounded-lg border border-destructive/50 bg-destructive/10 p-3 text-sm dark:border-destructive/60 dark:bg-destructive/15"
          >
            <div className="flex gap-2.5 text-destructive">
              <ShieldAlert className="mt-0.5 size-4 shrink-0" />
              <div className="grid gap-1">
                <p className="font-semibold">{t("nativeWarningTitle")}</p>
                <p className="text-xs leading-relaxed text-foreground">
                  {t("nativeWarningBody")}
                </p>
              </div>
            </div>
            {capabilities.acpProviders.length > 0 && (
              <div className="grid gap-2">
                <div className="text-xs font-medium text-destructive">
                  {t("capabilityAcpProviders")}
                </div>
                <ul className="grid gap-2">
                  {capabilities.acpProviders.map((provider) => (
                    <li
                      key={provider.id}
                      className="grid gap-1.5 rounded-md border border-destructive/30 bg-background/85 p-2.5 text-xs text-foreground"
                    >
                      <div className="flex flex-wrap items-center justify-between gap-1.5">
                        <span className="break-words font-semibold">
                          {provider.name}
                        </span>
                        <span className="break-all font-mono text-muted-foreground">
                          {provider.id}
                        </span>
                      </div>
                      <dl className="grid gap-1">
                        <div className="flex flex-wrap gap-x-2">
                          <dt className="text-muted-foreground">
                            {t("providerDistribution")}:
                          </dt>
                          <dd className="break-all font-medium">
                            {provider.distribution}
                          </dd>
                        </div>
                        <div className="flex flex-wrap gap-x-2">
                          <dt className="text-muted-foreground">
                            {t("providerSpec")}:
                          </dt>
                          <dd className="break-all font-mono">
                            {provider.specSummary}
                          </dd>
                        </div>
                        {provider.args.length > 0 && (
                          <div className="flex flex-wrap gap-x-2">
                            <dt className="text-muted-foreground">
                              {t("providerArgs")}:
                            </dt>
                            <dd className="break-all font-mono">
                              {provider.args.join(" ")}
                            </dd>
                          </div>
                        )}
                        {provider.envKeys.length > 0 && (
                          <div className="flex flex-wrap gap-x-2">
                            <dt className="text-muted-foreground">
                              {t("providerEnvKeys")}:
                            </dt>
                            <dd className="break-all font-mono">
                              {provider.envKeys.join(", ")}
                            </dd>
                          </div>
                        )}
                        {provider.sha256 && (
                          <div className="flex flex-wrap gap-x-2">
                            <dt className="text-muted-foreground">
                              {t("providerSha256")}:
                            </dt>
                            <dd className="break-all font-mono">
                              {provider.sha256}
                            </dd>
                          </div>
                        )}
                      </dl>
                    </li>
                  ))}
                </ul>
              </div>
            )}
          </div>
        )}

        {isElevated && (
          <div
            data-risk-warning="elevated"
            className="flex gap-3 rounded-lg border border-amber-300 bg-amber-50 p-3 text-sm text-amber-950 dark:border-amber-700 dark:bg-amber-950/30 dark:text-amber-100"
          >
            <AlertTriangle className="mt-0.5 size-4 shrink-0" />
            <div className="grid gap-1">
              <p className="font-semibold">{t("elevatedWarningTitle")}</p>
              <p className="text-xs leading-relaxed">
                {t("elevatedWarningBody")}
              </p>
            </div>
          </div>
        )}

        <div className="grid gap-2.5 rounded-lg border p-3 text-sm">
          <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
            {t("capabilitiesTitle")}
          </p>
          {!extended ? (
            <p className="text-xs text-muted-foreground">
              {t("capabilitiesDeclarativeOnly")}
            </p>
          ) : (
            <div className="grid gap-2.5">
              {(capabilities.hasServerRuntime || capabilities.hasClientUi) && (
                <div className="flex flex-wrap gap-1.5">
                  {capabilities.hasServerRuntime && (
                    <Badge variant="outline">
                      {t("capabilityServerRuntime")}
                    </Badge>
                  )}
                  {capabilities.hasClientUi && (
                    <Badge variant="outline">{t("capabilityClientUi")}</Badge>
                  )}
                </div>
              )}
              <CapabilityItemList
                label={t("capabilityServerMethods")}
                items={capabilities.serverMethods}
              />
              {capabilities.lifecycleHooks.length > 0 && (
                <div className="grid gap-1">
                  <div className="text-xs font-medium text-muted-foreground">
                    {t("capabilityLifecycleHooks")}
                  </div>
                  <ul className="grid gap-1">
                    {capabilities.lifecycleHooks.map((hook) => (
                      <li
                        key={`${hook.event}:${hook.blocking ? "blocking" : "observe"}`}
                        className="flex flex-wrap items-center gap-2 text-xs"
                      >
                        <code className="break-all rounded bg-muted px-1.5 py-0.5 font-mono">
                          {hook.event}
                        </code>
                        <Badge
                          variant={hook.blocking ? "destructive" : "secondary"}
                        >
                          {t(hook.blocking ? "hookBlocking" : "hookObserve")}
                        </Badge>
                      </li>
                    ))}
                  </ul>
                </div>
              )}
              <CapabilityItemList
                label={t("capabilityWritableFilePanels")}
                items={capabilities.writableFilePanels}
              />
              <CapabilityItemList
                label={t("capabilityModelTools")}
                items={capabilities.modelTools}
              />
              <CapabilityItemList
                label={t("capabilityServicesProvided")}
                items={capabilities.servicesProvided}
              />
              <CapabilityItemList
                label={t("capabilityServicesRequired")}
                items={capabilities.servicesRequired}
              />
            </div>
          )}
        </div>

        <div
          className={
            isNative || isElevated
              ? "flex gap-2.5 rounded-lg border bg-muted/40 p-2.5 text-xs text-muted-foreground"
              : "flex gap-3 rounded-lg border border-amber-300 bg-amber-50 p-3 text-sm text-amber-950 dark:border-amber-700 dark:bg-amber-950/30 dark:text-amber-100"
          }
        >
          <AlertTriangle className="mt-0.5 size-4 shrink-0" />
          <div className="grid min-w-0 gap-1">
            <p>{t(manifest.server ? "serverTrustWarning" : "trustWarning")}</p>
            {manifest.client && (
              <p className="break-all">
                {t("clientEntry", { entry: manifest.client.entry })}
              </p>
            )}
            {manifest.server && (
              <p className="break-all">
                {manifest.server.entry} · {serverMethodNames.join(", ")}
              </p>
            )}
          </div>
        </div>
      </div>

      <DialogFooter>
        <Button variant="outline" disabled={busy} onClick={onBack}>
          {t("backToSource")}
        </Button>
        <Button
          variant={isNative ? "destructive" : "default"}
          disabled={busy}
          onClick={onConfirm}
        >
          {busy
            ? (confirmingLabel ?? t("installing"))
            : (confirmLabel ?? t("install"))}
        </Button>
      </DialogFooter>
    </section>
  )
}

function eventScopeTranslationKey(scope?: PluginEventScope) {
  switch (scope) {
    case "workspace":
      return "eventScopeWorkspace" as const
    case "session":
      return "eventScopeSession" as const
    default:
      return "eventScopeHost" as const
  }
}

function PluginContractsSummary({
  manifest,
  locale,
}: {
  manifest: HostPluginManifest
  locale: string
}) {
  const t = useTranslations("HostPlugins")
  const provides = manifest.services?.provides ?? []
  const requires = manifest.services?.requires ?? []
  const publishes = manifest.events?.publishes ?? []

  if (
    provides.length === 0 &&
    requires.length === 0 &&
    publishes.length === 0
  ) {
    return null
  }

  return (
    <div
      data-slot="plugin-contracts-summary"
      className="flex min-w-0 max-w-full flex-wrap items-center gap-1.5 pt-1"
    >
      {provides.map((service) => {
        const description = service.description
          ? resolvePluginText(
              service.description,
              service.descriptionTranslations,
              locale
            ).trim()
          : ""
        const methods = service.methods.join(", ")
        const tooltip = [description, methods].filter(Boolean).join(" · ")
        return (
          <span
            key={`provide:${service.name}`}
            title={tooltip || undefined}
            className="inline-flex max-w-full items-center whitespace-normal break-all rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground"
          >
            {t("providesService", {
              name: service.name,
              version: service.version,
            })}
          </span>
        )
      })}
      {requires.map((dependency) => {
        const serviceLabel = formatServiceDependencyLabel(dependency)
        return (
          <span
            key={`require:${dependency.service}`}
            data-pinned-provider={dependency.providerPluginId || undefined}
            className="inline-flex max-w-full items-center whitespace-normal break-all rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground"
          >
            {t(
              dependency.optional
                ? "requiresOptionalService"
                : "requiresService",
              {
                service: serviceLabel,
              }
            )}
          </span>
        )
      })}
      {publishes.map((event) => {
        const description = event.description
          ? resolvePluginText(
              event.description,
              event.descriptionTranslations,
              locale
            ).trim()
          : ""
        const scope = t(eventScopeTranslationKey(event.scope))
        return (
          <span
            key={`publish:${event.name}`}
            title={description || undefined}
            className="inline-flex max-w-full items-center whitespace-normal break-all rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground"
          >
            {t("publishesEvent", { name: event.name, scope })}
          </span>
        )
      })}
    </div>
  )
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function PluginSchemaSettingsDialog({
  plugin,
  target,
  onClose,
}: {
  plugin: InstalledPlugin
  target: BoundHostTarget
  onClose: () => void
}) {
  const t = useTranslations("HostPlugins")
  const locale = useLocale()
  const actions = useHostPluginActions()
  const { manifest } = plugin
  const pluginName = resolvePluginText(
    manifest.name,
    manifest.nameTranslations,
    locale
  )
  const schema = manifest.settings?.schema
  const properties =
    isPlainObject(schema) && isPlainObject(schema.properties)
      ? (schema.properties as Record<string, Record<string, unknown>>)
      : null

  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [revision, setRevision] = useState<number>(0)
  const [draftObject, setDraftObject] = useState<Record<string, unknown>>({})
  const [jsonFieldDrafts, setJsonFieldDrafts] = useState<
    Record<string, string>
  >({})
  const [invalidJsonFields, setInvalidJsonFields] = useState<
    Record<string, boolean>
  >({})
  const [rawJson, setRawJson] = useState<string>("{}")
  const [error, setError] = useState<string>()
  const [savedNotice, setSavedNotice] = useState(false)

  const requiredKeys = useMemo(() => {
    const rawRequired =
      isPlainObject(schema) && Array.isArray(schema.required)
        ? schema.required
        : []
    return new Set(
      rawRequired.filter((entry): entry is string => typeof entry === "string")
    )
  }, [schema])

  const isJsonTextareaProperty = (prop: Record<string, unknown>) => {
    const enumValues = Array.isArray(prop.enum) ? prop.enum : null
    if (prop.type === "boolean") return false
    if (enumValues && enumValues.length > 0) return false
    if (prop.type === "number" || prop.type === "integer") return false
    if (prop.type === "string") return false
    return true
  }

  const buildJsonFieldDrafts = (valueObj: Record<string, unknown>) => {
    if (!properties) return {}
    const nextDrafts: Record<string, string> = {}
    for (const [key, prop] of Object.entries(properties)) {
      if (isJsonTextareaProperty(prop)) {
        nextDrafts[key] =
          valueObj[key] === undefined
            ? ""
            : JSON.stringify(valueObj[key], null, 2)
      }
    }
    return nextDrafts
  }

  useEffect(() => {
    let cancelled = false
    void actions
      .readSettings(manifest.id, target)
      .then((snapshot) => {
        if (cancelled || !isBoundHostCurrent(target)) return
        setRevision(snapshot.revision)
        const val = isPlainObject(snapshot.value)
          ? snapshot.value
          : isPlainObject(manifest.settings?.defaults)
            ? manifest.settings.defaults
            : {}
        setDraftObject(val)
        setJsonFieldDrafts(buildJsonFieldDrafts(val))
        setInvalidJsonFields({})
        setRawJson(JSON.stringify(snapshot.value ?? val, null, 2))
      })
      .catch((cause) => {
        if (cancelled) return
        setError(
          isStaleHostError(cause)
            ? t("hostChangedAborted")
            : formatHostPluginError(cause, t)
        )
      })
      .finally(() => {
        if (!cancelled) setLoading(false)
      })
    return () => {
      cancelled = true
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [actions, manifest.id, manifest.settings?.defaults, t, target])

  const useFormMode = Boolean(properties && Object.keys(properties).length > 0)

  const handleSave = async () => {
    if (saving || loading) return
    let nextValue: unknown
    if (useFormMode && properties) {
      const mergedDraft: Record<string, unknown> = { ...draftObject }
      const nextInvalid: Record<string, boolean> = {}
      let hasInvalidJson = false
      for (const [key, prop] of Object.entries(properties)) {
        if (!isJsonTextareaProperty(prop)) continue
        const rawFieldText =
          key in jsonFieldDrafts
            ? jsonFieldDrafts[key]!
            : draftObject[key] === undefined
              ? ""
              : JSON.stringify(draftObject[key], null, 2)
        if (rawFieldText.trim() === "") {
          if (!requiredKeys.has(key)) {
            delete mergedDraft[key]
            continue
          }
          nextInvalid[key] = true
          hasInvalidJson = true
          continue
        }
        try {
          mergedDraft[key] = JSON.parse(rawFieldText)
        } catch {
          nextInvalid[key] = true
          hasInvalidJson = true
        }
      }
      if (hasInvalidJson) {
        setInvalidJsonFields(nextInvalid)
        setError(t("invalidJson"))
        setSavedNotice(false)
        return
      }
      setInvalidJsonFields({})
      setDraftObject(mergedDraft)
      nextValue = mergedDraft
    } else {
      try {
        nextValue = JSON.parse(rawJson)
      } catch {
        setError(t("invalidJson"))
        setSavedNotice(false)
        return
      }
    }
    setSaving(true)
    setError(undefined)
    setSavedNotice(false)
    try {
      const updated = await actions.saveSettings(
        manifest.id,
        revision,
        nextValue,
        target
      )
      if (!isBoundHostCurrent(target)) {
        setError(t("hostChangedAborted"))
        return
      }
      setRevision(updated.revision)
      if (isPlainObject(updated.value)) {
        setDraftObject(updated.value)
        setJsonFieldDrafts(buildJsonFieldDrafts(updated.value))
        setInvalidJsonFields({})
      }
      setRawJson(JSON.stringify(updated.value, null, 2))
      setSavedNotice(true)
    } catch (cause) {
      setError(
        isStaleHostError(cause)
          ? t("hostChangedAborted")
          : formatHostPluginError(cause, t)
      )
    } finally {
      setSaving(false)
    }
  }

  return (
    <Dialog
      open
      onOpenChange={(nextOpen) => {
        if (!nextOpen && !saving) onClose()
      }}
    >
      <DialogContent showCloseButton={!saving}>
        <DialogHeader>
          <DialogTitle>{t("pluginSettings", { name: pluginName })}</DialogTitle>
          <DialogDescription>
            {t("schemaSettingsDescription")}
          </DialogDescription>
        </DialogHeader>
        {loading ? (
          <p className="text-sm text-muted-foreground">{t("loading")}</p>
        ) : useFormMode && properties ? (
          <div className="grid max-h-[min(55vh,24rem)] gap-3 overflow-y-auto pr-0.5">
            {Object.entries(properties).map(([key, prop]) => {
              const label =
                typeof prop.title === "string" && prop.title.trim()
                  ? prop.title
                  : key
              const description =
                typeof prop.description === "string" && prop.description.trim()
                  ? prop.description
                  : undefined
              const value = draftObject[key]
              const enumValues = Array.isArray(prop.enum) ? prop.enum : null

              if (prop.type === "boolean") {
                return (
                  <div
                    key={key}
                    className="flex items-center justify-between gap-3 rounded-lg border p-2.5"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="break-words text-sm font-medium">
                        {label}
                      </div>
                      {description && (
                        <p className="text-xs text-muted-foreground">
                          {description}
                        </p>
                      )}
                    </div>
                    <Switch
                      aria-label={label}
                      checked={Boolean(value)}
                      disabled={saving}
                      onCheckedChange={(checked) => {
                        setSavedNotice(false)
                        setDraftObject((prev) => ({ ...prev, [key]: checked }))
                      }}
                    />
                  </div>
                )
              }

              if (enumValues && enumValues.length > 0) {
                return (
                  <label key={key} className="grid gap-1 text-sm">
                    <span className="font-medium">{label}</span>
                    {description && (
                      <span className="text-xs text-muted-foreground">
                        {description}
                      </span>
                    )}
                    <select
                      aria-label={label}
                      className="h-8 rounded-md border bg-background px-2 text-sm"
                      disabled={saving}
                      value={String(value ?? enumValues[0] ?? "")}
                      onChange={(event) => {
                        const raw = event.target.value
                        const matched = enumValues.find(
                          (item) => String(item) === raw
                        )
                        setSavedNotice(false)
                        setDraftObject((prev) => ({
                          ...prev,
                          [key]: matched !== undefined ? matched : raw,
                        }))
                      }}
                    >
                      {enumValues.map((option) => (
                        <option key={String(option)} value={String(option)}>
                          {String(option)}
                        </option>
                      ))}
                    </select>
                  </label>
                )
              }

              if (prop.type === "number" || prop.type === "integer") {
                return (
                  <label key={key} className="grid gap-1 text-sm">
                    <span className="font-medium">{label}</span>
                    {description && (
                      <span className="text-xs text-muted-foreground">
                        {description}
                      </span>
                    )}
                    <Input
                      type="number"
                      aria-label={label}
                      disabled={saving}
                      step={prop.type === "integer" ? 1 : "any"}
                      value={typeof value === "number" ? String(value) : ""}
                      onChange={(event) => {
                        const raw = event.target.value
                        const parsed =
                          prop.type === "integer"
                            ? Number.parseInt(raw, 10)
                            : Number.parseFloat(raw)
                        setSavedNotice(false)
                        if (Number.isFinite(parsed)) {
                          setDraftObject((prev) => ({
                            ...prev,
                            [key]: parsed,
                          }))
                        }
                      }}
                    />
                  </label>
                )
              }

              if (prop.type === "string") {
                return (
                  <label key={key} className="grid gap-1 text-sm">
                    <span className="font-medium">{label}</span>
                    {description && (
                      <span className="text-xs text-muted-foreground">
                        {description}
                      </span>
                    )}
                    <Input
                      type="text"
                      aria-label={label}
                      disabled={saving}
                      value={typeof value === "string" ? value : ""}
                      onChange={(event) => {
                        setSavedNotice(false)
                        setDraftObject((prev) => ({
                          ...prev,
                          [key]: event.target.value,
                        }))
                      }}
                    />
                  </label>
                )
              }

              const rawFieldValue =
                key in jsonFieldDrafts
                  ? jsonFieldDrafts[key]!
                  : value === undefined
                    ? ""
                    : JSON.stringify(value, null, 2)
              const fieldInvalid = Boolean(invalidJsonFields[key])

              return (
                <label key={key} className="grid gap-1 text-sm">
                  <span className="font-medium">{label}</span>
                  {description && (
                    <span className="text-xs text-muted-foreground">
                      {description}
                    </span>
                  )}
                  <textarea
                    aria-label={label}
                    aria-invalid={fieldInvalid}
                    className={`min-h-20 rounded-md border bg-background p-2 font-mono text-xs ${
                      fieldInvalid ? "border-destructive" : ""
                    }`}
                    disabled={saving}
                    value={rawFieldValue}
                    onChange={(event) => {
                      const nextText = event.target.value
                      setSavedNotice(false)
                      setJsonFieldDrafts((prev) => ({
                        ...prev,
                        [key]: nextText,
                      }))
                      if (nextText.trim() === "" && !requiredKeys.has(key)) {
                        setDraftObject((prev) => {
                          if (!(key in prev)) return prev
                          const next = { ...prev }
                          delete next[key]
                          return next
                        })
                        setInvalidJsonFields((prev) => {
                          if (!prev[key]) return prev
                          const next = { ...prev }
                          delete next[key]
                          if (Object.keys(next).length === 0) {
                            setError(undefined)
                          }
                          return next
                        })
                        return
                      }
                      try {
                        const parsed = JSON.parse(nextText)
                        setDraftObject((prev) => ({ ...prev, [key]: parsed }))
                        setInvalidJsonFields((prev) => {
                          if (!prev[key]) return prev
                          const next = { ...prev }
                          delete next[key]
                          if (Object.keys(next).length === 0) {
                            setError(undefined)
                          }
                          return next
                        })
                      } catch {
                        // Keep raw text; onBlur and handleSave report & block invalid JSON.
                      }
                    }}
                    onBlur={(event) => {
                      const nextText = event.target.value
                      if (nextText.trim() === "" && !requiredKeys.has(key)) {
                        setDraftObject((prev) => {
                          if (!(key in prev)) return prev
                          const next = { ...prev }
                          delete next[key]
                          return next
                        })
                        setInvalidJsonFields((prev) => {
                          const next = { ...prev }
                          delete next[key]
                          if (Object.keys(next).length === 0) {
                            setError(undefined)
                          }
                          return next
                        })
                        return
                      }
                      try {
                        const parsed = JSON.parse(nextText)
                        setDraftObject((prev) => ({ ...prev, [key]: parsed }))
                        setInvalidJsonFields((prev) => {
                          const next = { ...prev }
                          delete next[key]
                          if (Object.keys(next).length === 0) {
                            setError(undefined)
                          }
                          return next
                        })
                      } catch {
                        setInvalidJsonFields((prev) => ({
                          ...prev,
                          [key]: true,
                        }))
                        setError(t("invalidJson"))
                      }
                    }}
                  />
                </label>
              )
            })}
          </div>
        ) : (
          <textarea
            aria-label={t("pluginSettings", { name: pluginName })}
            className="min-h-32 rounded-md border bg-background p-2 font-mono text-xs"
            disabled={saving}
            value={rawJson}
            onChange={(event) => {
              setSavedNotice(false)
              setRawJson(event.target.value)
            }}
          />
        )}
        {error && (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        )}
        {savedNotice && (
          <p role="status" className="text-xs text-muted-foreground">
            {t("settingsSaved")}
          </p>
        )}
        <DialogFooter>
          <Button
            variant="outline"
            type="button"
            disabled={saving}
            onClick={onClose}
          >
            {t("cancel")}
          </Button>
          <Button
            type="button"
            disabled={saving || loading}
            onClick={() => void handleSave()}
          >
            {t(saving ? "savingSettings" : "saveSettings")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
