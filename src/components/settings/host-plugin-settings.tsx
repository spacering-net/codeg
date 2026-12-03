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
  findEnabledServiceDependents,
  formatHostPluginError,
  formatServiceDependencyLabel,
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
    manifestText: string
    preview: PluginInstallPreview
    target: BoundHostTarget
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
            void (async () => {
              if (!boundTarget) {
                setFailure(t("hostChangedAborted"))
                return
              }
              if (file.size > 64 * 1024) {
                setFailure(t("fileTooLarge"))
                return
              }
              let manifestText: string
              try {
                manifestText = await file.text()
              } catch (cause) {
                if (isBoundHostCurrent(boundTarget)) {
                  setFailure(toErrorMessage(cause))
                }
                return
              }
              if (!isBoundHostCurrent(boundTarget)) {
                setFailure(t("hostChangedAborted"))
                return
              }
              // P0-2: manifests declaring native ACP providers MUST go through
              // the full InstallReview native risk warning before installing.
              const reviewPreview = buildNativeJsonImportPreview(
                manifestText,
                file.name
              )
              if (reviewPreview) {
                setFailure(undefined)
                setNotice(undefined)
                setPendingJsonImport({
                  manifestText,
                  preview: reviewPreview,
                  target: boundTarget,
                })
                return
              }
              await apply(boundTarget, () => ({
                type: "install",
                manifest: manifestText,
              }))
            })()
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
                  <PluginContractsSummary manifest={manifest} locale={locale} />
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
                  {settingsSurface && (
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
                  )}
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
                await apply(current.target, () => ({
                  type: "install",
                  manifest: current.manifestText,
                }))
                setPendingJsonImport(null)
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

  return (
    <div className="mt-1.5 flex flex-wrap gap-1.5">
      {resolved.acpProviders.length > 0 && (
        <Badge variant="destructive">
          {t("capabilityAcpProviders")}:{" "}
          {resolved.acpProviders.map((provider) => provider.name).join(", ")}
        </Badge>
      )}
      {resolved.hasServerRuntime && (
        <Badge variant="outline">{t("capabilityServerRuntime")}</Badge>
      )}
      {resolved.hasClientUi && (
        <Badge variant="outline">{t("capabilityClientUi")}</Badge>
      )}
      {resolved.lifecycleHooks.map((hook) => (
        <Badge
          key={`${hook.event}:${hook.blocking ? "blocking" : "observe"}`}
          variant={hook.blocking ? "destructive" : "outline"}
        >
          {hook.event} · {t(hook.blocking ? "hookBlocking" : "hookObserve")}
        </Badge>
      ))}
      {resolved.writableFilePanels.length > 0 && (
        <Badge variant="outline">
          {t("capabilityWritableFilePanels")}:{" "}
          {resolved.writableFilePanels.join(", ")}
        </Badge>
      )}
      {resolved.modelTools.length > 0 && (
        <Badge variant="outline">
          {t("capabilityModelTools")}: {resolved.modelTools.join(", ")}
        </Badge>
      )}
      {resolved.servicesProvided.length > 0 && (
        <Badge variant="outline">
          {t("capabilityServicesProvided")}:{" "}
          {resolved.servicesProvided.join(", ")}
        </Badge>
      )}
      {resolved.servicesRequired.length > 0 && (
        <Badge variant="outline">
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

function buildNativeJsonImportPreview(
  manifestText: string,
  fileName: string
): PluginInstallPreview | null {
  try {
    const parsed = JSON.parse(manifestText) as Partial<
      InstalledPlugin["manifest"]
    >
    if (!parsed || typeof parsed !== "object") return null
    const capabilities = resolvePluginCapabilities(undefined, parsed)
    if (capabilities.acpProviders.length === 0) return null
    const manifest: InstalledPlugin["manifest"] = {
      apiVersion: parsed.apiVersion,
      id: typeof parsed.id === "string" ? parsed.id : fileName,
      name:
        typeof parsed.name === "string"
          ? parsed.name
          : typeof parsed.id === "string"
            ? parsed.id
            : fileName,
      nameTranslations: parsed.nameTranslations,
      version: typeof parsed.version === "string" ? parsed.version : "0.0.0",
      server: parsed.server,
      client: parsed.client,
      settings: parsed.settings,
      contributes: {
        workspacePanels: parsed.contributes?.workspacePanels ?? [],
        commands: parsed.contributes?.commands ?? [],
        hooks: parsed.contributes?.hooks ?? [],
        ...parsed.contributes,
      },
    }
    return {
      ticket: "",
      manifest,
      source: { type: "directory", path: fileName },
      capabilities,
    }
  } catch {
    return null
  }
}

export function InstallReview({
  preview,
  busy,
  onBack,
  onConfirm,
}: {
  preview: PluginInstallPreview
  busy: boolean
  onBack: () => void
  onConfirm: () => void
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
          <p className="break-all">
            {source.type === "gitHub"
              ? `${source.repository}${source.directory ? `/${source.directory}` : ""}#${source.commit}`
              : sourceText(source)}
            {source.type === "npm" &&
              ` · ${source.registry === "mirror" ? t("mirror") : "npm"}`}
          </p>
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
                {manifest.server.entry} · {manifest.server.methods.join(", ")}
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
          {t(busy ? "installing" : "install")}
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
      className="flex flex-wrap items-center gap-1.5 pt-1"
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
            className="inline-flex max-w-full items-center rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground"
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
            className="inline-flex max-w-full items-center rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground"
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
            className="inline-flex max-w-full items-center rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground"
          >
            {t("publishesEvent", { name: event.name, scope })}
          </span>
        )
      })}
    </div>
  )
}
