"use client"

/**
 * "Extension sources" (prototype ⑧, plan §10.4): indexes (add, remove,
 * refresh, last fetch, "not encrypted" for http), the npm registry and its
 * token (never shown back), GitHub hosts and their account status with a
 * link to the forge settings. Export name and props are final.
 */

import { useEffect, useId, useState, type ReactNode } from "react"
import { Loader2, RotateCw, Trash2 } from "lucide-react"
import { useFormatter, useTranslations } from "next-intl"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { DiscoverMark } from "@/components/harness/discover/discover-card"
import { MachineText } from "@/components/harness/machine-text"
import { McpDialogFrame } from "@/components/harness/mcp/mcp-dialog-frame"
import { FailureNote } from "@/components/harness/skills/skill-bits"
import { useHarnessSlot, useHarnessView } from "@/contexts/harness-view-context"
import {
  addExtensionIndex,
  refreshExtensionIndexes,
  removeExtensionIndex,
  setNpmRegistry,
  setNpmToken,
} from "@/lib/extensions/api"
import {
  applyExtensionSources,
  EXTENSION_SOURCES,
  extMessageOf,
  indexDisplayName,
  reloadExtensionSources,
} from "./extensions-state"

export interface ExtensionSourcesDialogProps {
  onClose: () => void
}

function Part({
  title,
  hint,
  children,
}: {
  title: string
  hint?: string
  children: ReactNode
}) {
  return (
    <section className="min-w-0 space-y-2">
      <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
        <h3 className="text-sm font-semibold">{title}</h3>
        {hint && <span className="text-xs text-muted-foreground">{hint}</span>}
      </div>
      {children}
    </section>
  )
}

export function ExtensionSourcesDialog({
  onClose,
}: ExtensionSourcesDialogProps) {
  const t = useTranslations("extensions.U1")
  const format = useFormatter()
  const { slots } = useHarnessView()
  const [sources] = useHarnessSlot(EXTENSION_SOURCES)
  const indexInputId = useId()
  const registryInputId = useId()
  const tokenInputId = useId()

  const [indexUrl, setIndexUrl] = useState("")
  // What is being written: one at a time.
  const [busy, setBusy] = useState<string | null>(null)
  const [indexError, setIndexError] = useState<string | null>(null)
  // `null` until the user edits it: the stored registry shows until then.
  const [registryDraft, setRegistryDraft] = useState<string | null>(null)
  // The token is typed here and sent; it never comes back, and it never
  // goes into a slot.
  const [token, setToken] = useState<string | null>(null)

  useEffect(() => {
    void reloadExtensionSources(slots)
  }, [slots])

  const value = sources.value
  const npm = value?.npm ?? null
  const registry = registryDraft ?? npm?.url ?? ""

  const run = async (key: string, write: () => Promise<void>) => {
    if (busy) return
    setBusy(key)
    try {
      await write()
    } finally {
      setBusy(null)
    }
  }

  const addIndex = () =>
    run("index:add", async () => {
      const url = indexUrl.trim()
      if (!url) return
      setIndexError(null)
      try {
        await addExtensionIndex(url)
        setIndexUrl("")
      } catch (error) {
        setIndexError(extMessageOf(error))
      }
      await reloadExtensionSources(slots)
    })

  const refreshIndex = (url: string) =>
    run(`index:refresh:${url}`, async () => {
      try {
        await refreshExtensionIndexes(url)
      } catch (error) {
        toast.error(t("sources.refreshFailed"), {
          description: extMessageOf(error),
        })
      }
      await reloadExtensionSources(slots)
    })

  const removeIndex = (url: string) =>
    run(`index:remove:${url}`, async () => {
      try {
        await removeExtensionIndex(url)
      } catch (error) {
        toast.error(t("sources.removeFailed"), {
          description: extMessageOf(error),
        })
      }
      await reloadExtensionSources(slots)
    })

  const saveRegistry = (url: string | null) =>
    run("npm:registry", async () => {
      try {
        applyExtensionSources(slots, await setNpmRegistry(url))
        setRegistryDraft(null)
      } catch (error) {
        toast.error(t("sources.npm.registryFailed"), {
          description: extMessageOf(error),
        })
      }
    })

  const saveToken = (next: string | null) =>
    run("npm:token", async () => {
      try {
        applyExtensionSources(slots, await setNpmToken(next))
        setToken(null)
      } catch (error) {
        toast.error(t("sources.npm.tokenFailed"), {
          description: extMessageOf(error),
        })
      }
    })

  const manageAccounts = async () => {
    try {
      const { openSettingsWindow } = await import("@/lib/api")
      await openSettingsWindow("version-control")
    } catch (error) {
      toast.error(extMessageOf(error))
    }
  }

  const when = (ms: number) => format.relativeTime(new Date(ms), new Date())

  return (
    <McpDialogFrame
      title={t("sources.title")}
      description={t("sources.description")}
      onRequestClose={onClose}
      size="wide"
      footer={
        <Button type="button" onClick={onClose}>
          {t("common.done")}
        </Button>
      }
    >
      <div className="space-y-6">
        {!value ? (
          sources.phase === "error" && sources.failure ? (
            <FailureNote>
              <p className="font-medium">{t("sources.loadFailed")}</p>
              <p>{sources.failure.message}</p>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="mt-2"
                onClick={() => void reloadExtensionSources(slots)}
              >
                <RotateCw aria-hidden="true" />
                {t("section.retry")}
              </Button>
            </FailureNote>
          ) : (
            <p className="text-sm text-muted-foreground">
              {t("common.loading")}
            </p>
          )
        ) : (
          <>
            <Part
              title={t("sources.indexes.title")}
              hint={t("sources.indexes.hint")}
            >
              {value.indexes.length === 0 ? (
                <p className="text-sm text-muted-foreground">
                  {t("sources.indexes.none")}
                </p>
              ) : (
                <ul
                  aria-label={t("sources.indexes.title")}
                  className="divide-y rounded-lg border"
                >
                  {value.indexes.map((status) => {
                    const url = status.subscription.url
                    const name = indexDisplayName(status)
                    return (
                      <li
                        key={url}
                        aria-label={name}
                        className="flex min-w-0 items-start gap-2 px-3 py-2"
                      >
                        <div className="min-w-0 flex-1 space-y-0.5">
                          <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                            <span className="text-sm font-medium break-words">
                              {name}
                            </span>
                            {status.insecure && (
                              <DiscoverMark size="sm" tone="warning">
                                {t("sources.indexes.insecure")}
                              </DiscoverMark>
                            )}
                          </div>
                          {name !== url && (
                            <p className="text-xs text-muted-foreground">
                              <MachineText>{url}</MachineText>
                            </p>
                          )}
                          {status.error ? (
                            <p className="text-xs text-tone-danger">
                              {t("sources.indexes.fetchFailed", {
                                message: status.error,
                              })}
                            </p>
                          ) : status.fetchedAtMs != null ? (
                            <p className="text-xs text-muted-foreground">
                              {t("sources.indexes.fetched", {
                                count: status.entries ?? 0,
                                time: when(status.fetchedAtMs),
                              })}
                            </p>
                          ) : (
                            <p className="text-xs text-muted-foreground">
                              {t("sources.indexes.notFetched")}
                            </p>
                          )}
                        </div>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon-sm"
                          aria-label={t("sources.indexes.refresh", { name })}
                          title={t("sources.indexes.refresh", { name })}
                          disabled={busy !== null}
                          onClick={() => void refreshIndex(url)}
                        >
                          {busy === `index:refresh:${url}` ? (
                            <Loader2
                              aria-hidden="true"
                              className="animate-spin"
                            />
                          ) : (
                            <RotateCw aria-hidden="true" />
                          )}
                        </Button>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon-sm"
                          aria-label={t("sources.indexes.remove", { name })}
                          title={t("sources.indexes.remove", { name })}
                          disabled={busy !== null}
                          onClick={() => void removeIndex(url)}
                        >
                          <Trash2 aria-hidden="true" />
                        </Button>
                      </li>
                    )
                  })}
                </ul>
              )}
              <form
                className="flex min-w-0 items-center gap-2"
                onSubmit={(event) => {
                  event.preventDefault()
                  void addIndex()
                }}
              >
                <Label htmlFor={indexInputId} className="sr-only">
                  {t("sources.indexes.urlLabel")}
                </Label>
                <Input
                  id={indexInputId}
                  value={indexUrl}
                  autoComplete="off"
                  spellCheck={false}
                  placeholder={t("sources.indexes.placeholder")}
                  onChange={(event) => setIndexUrl(event.target.value)}
                  className="min-w-0 flex-1 font-mono text-sm"
                />
                <Button
                  type="submit"
                  variant="outline"
                  disabled={busy !== null || indexUrl.trim() === ""}
                >
                  {busy === "index:add" && (
                    <Loader2 aria-hidden="true" className="animate-spin" />
                  )}
                  {t("sources.indexes.add")}
                </Button>
              </form>
              {indexError && (
                <FailureNote>
                  <p className="font-medium">
                    {t("sources.indexes.addFailed")}
                  </p>
                  <p>{indexError}</p>
                </FailureNote>
              )}
            </Part>

            <Part title={t("sources.npm.title")}>
              <div className="space-y-1.5">
                <Label htmlFor={registryInputId}>
                  {t("sources.npm.registry")}
                </Label>
                <div className="flex min-w-0 flex-wrap items-center gap-2">
                  <Input
                    id={registryInputId}
                    value={registry}
                    autoComplete="off"
                    spellCheck={false}
                    placeholder={npm?.effectiveUrl}
                    onChange={(event) => setRegistryDraft(event.target.value)}
                    className="min-w-0 flex-1 font-mono text-sm"
                  />
                  {npm && npm.url == null && registryDraft === null && (
                    <DiscoverMark size="sm">
                      {t("sources.npm.default")}
                    </DiscoverMark>
                  )}
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={busy !== null || registryDraft === null}
                    onClick={() =>
                      void saveRegistry(
                        registry.trim() === "" ? null : registry.trim()
                      )
                    }
                  >
                    {t("sources.npm.saveRegistry")}
                  </Button>
                  {npm?.url != null && (
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      disabled={busy !== null}
                      onClick={() => void saveRegistry(null)}
                    >
                      {t("sources.npm.useDefault")}
                    </Button>
                  )}
                </div>
              </div>
              <div className="space-y-1.5">
                <Label htmlFor={tokenInputId}>{t("sources.npm.token")}</Label>
                {token === null ? (
                  <div className="flex min-w-0 flex-wrap items-center gap-2">
                    <span className="text-sm" role="status">
                      {npm?.tokenSet
                        ? t("sources.npm.tokenSet")
                        : t("sources.npm.tokenNotSet")}
                    </span>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      disabled={busy !== null}
                      onClick={() => setToken("")}
                    >
                      {t("sources.npm.setToken")}
                    </Button>
                    {npm?.tokenSet && (
                      <Button
                        type="button"
                        variant="ghost"
                        size="sm"
                        disabled={busy !== null}
                        onClick={() => void saveToken(null)}
                      >
                        {t("sources.npm.clearToken")}
                      </Button>
                    )}
                  </div>
                ) : (
                  <form
                    className="flex min-w-0 items-center gap-2"
                    onSubmit={(event) => {
                      event.preventDefault()
                      if (token.trim() !== "") void saveToken(token)
                    }}
                  >
                    <Input
                      id={tokenInputId}
                      type="password"
                      value={token}
                      autoComplete="off"
                      onChange={(event) => setToken(event.target.value)}
                      className="min-w-0 flex-1 font-mono text-sm"
                    />
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      onClick={() => setToken(null)}
                    >
                      {t("common.cancel")}
                    </Button>
                    <Button
                      type="submit"
                      variant="outline"
                      size="sm"
                      disabled={busy !== null || token.trim() === ""}
                    >
                      {t("sources.npm.saveToken")}
                    </Button>
                  </form>
                )}
              </div>
              <p className="text-xs text-muted-foreground">
                {t("sources.npm.hint")}
              </p>
            </Part>

            <Part title={t("sources.github.title")}>
              {value.github.length === 0 ? (
                <p className="text-sm text-muted-foreground">
                  {t("sources.github.none")}
                </p>
              ) : (
                <ul
                  aria-label={t("sources.github.title")}
                  className="divide-y rounded-lg border"
                >
                  {value.github.map((host) => (
                    <li
                      key={host.host}
                      aria-label={host.host}
                      className="flex min-w-0 flex-wrap items-baseline gap-x-2 px-3 py-2 text-sm"
                    >
                      <span className="font-medium">
                        <MachineText>{host.host}</MachineText>
                      </span>
                      {host.problem ? (
                        <span className="text-tone-danger">
                          {t("sources.github.problem", {
                            problem: host.problem,
                          })}
                        </span>
                      ) : host.username ? (
                        <span className="text-muted-foreground">
                          {t("sources.github.signedIn", {
                            username: host.username,
                          })}
                        </span>
                      ) : (
                        <span className="text-muted-foreground">
                          {t("sources.github.anonymous")}
                        </span>
                      )}
                    </li>
                  ))}
                </ul>
              )}
              <div className="flex min-w-0 flex-wrap items-center gap-2">
                <p className="text-xs text-muted-foreground">
                  {t("sources.github.hint")}
                </p>
                <Button
                  type="button"
                  variant="link"
                  size="xs"
                  className="h-auto px-0"
                  onClick={() => void manageAccounts()}
                >
                  {t("sources.github.manage")}
                </Button>
              </div>
            </Part>
          </>
        )}
      </div>
    </McpDialogFrame>
  )
}
