"use client"

import { useCallback, useEffect, useMemo, useState } from "react"
import { Loader2, Pencil, Plus, Server, Trash2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { Badge } from "@/components/ui/badge"
import { ScrollArea } from "@/components/ui/scroll-area"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { AgentIcon } from "@/components/agent-icon"
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip"
import { listModelProviders, deleteModelProvider } from "@/lib/api"
import {
  PROVIDER_PROTOCOLS,
  type ModelProviderInfo,
  type ProviderProtocol,
} from "@/lib/types"
import { getAgentLabel } from "@/lib/custom-agents"
import { findPreset } from "@/lib/provider-presets"
import { ModelProviderDialog, usePresetLabel } from "./model-provider-dialog"

export function ModelProviderSettings() {
  const t = useTranslations("ModelProviderSettings")
  const [providers, setProviders] = useState<ModelProviderInfo[]>([])
  const [loading, setLoading] = useState(true)
  const presetLabel = usePresetLabel()
  const [filter, setFilter] = useState<ProviderProtocol | null>(null)
  const [dialogOpen, setDialogOpen] = useState(false)
  const [editTarget, setEditTarget] = useState<ModelProviderInfo | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<ModelProviderInfo | null>(
    null
  )

  const loadProviders = useCallback(async () => {
    try {
      const rows = await listModelProviders()
      setProviders(rows)
    } catch {
      toast.error(t("loadFailed"))
    } finally {
      setLoading(false)
    }
  }, [t])

  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- initial provider list fetch
    loadProviders().catch(console.error)
  }, [loadProviders])

  const filteredProviders = useMemo(() => {
    if (!filter) return providers
    return providers.filter((p) =>
      p.endpoints.some((e) => e.protocol === filter)
    )
  }, [providers, filter])

  const handleDelete = useCallback(async () => {
    if (!deleteTarget) return
    try {
      await deleteModelProvider(deleteTarget.id)
      toast.success(t("deleteSuccess"))
      setDeleteTarget(null)
      await loadProviders()
    } catch (err: unknown) {
      const raw = err as Record<string, unknown>
      const msg =
        typeof raw?.message === "string"
          ? raw.message
          : err instanceof Error
            ? err.message
            : String(err)
      const prefix = "PROVIDER_IN_USE:"
      if (msg.includes(prefix)) {
        const agentNames = msg.substring(msg.indexOf(prefix) + prefix.length)
        toast.error(t("deleteBlockedByAgent", { agents: agentNames }))
      } else {
        toast.error(msg)
      }
    }
  }, [deleteTarget, loadProviders, t])

  return (
    <ScrollArea className="h-full">
      <section className="space-y-3 px-3 pt-3 md:px-4 md:pt-4">
        <div>
          <h1 className="text-sm font-semibold">{t("sectionTitle")}</h1>
          <p className="text-sm text-muted-foreground">
            {t("sectionDescription")}
          </p>
        </div>
      </section>

      <section className="mt-4 space-y-2 px-3 pb-3 md:px-4 md:pb-4">
        <div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
          <Select
            value={filter ?? "__all__"}
            onValueChange={(v) =>
              setFilter(v === "__all__" ? null : (v as ProviderProtocol))
            }
          >
            <SelectTrigger
              className="h-8 w-full text-xs sm:w-52"
              aria-label={t("filterByProtocol")}
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="__all__">{t("filterAll")}</SelectItem>
              {PROVIDER_PROTOCOLS.map((protocol) => (
                <SelectItem key={protocol} value={protocol}>
                  {t(`protocols.${protocol}`)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <Button
            size="sm"
            className="h-8 self-end text-xs sm:self-auto"
            onClick={() => {
              setEditTarget(null)
              setDialogOpen(true)
            }}
          >
            <Plus className="h-3.5 w-3.5 mr-1" />
            {t("addProvider")}
          </Button>
        </div>

        {loading ? (
          <div className="flex items-center justify-center py-8">
            <Loader2 className="h-5 w-5 animate-spin text-muted-foreground" />
          </div>
        ) : filteredProviders.length === 0 ? (
          <div className="flex flex-col items-center justify-center py-8 text-muted-foreground">
            <Server className="h-8 w-8 mb-2 opacity-40" />
            <span className="text-xs">{t("noProviders")}</span>
          </div>
        ) : (
          <TooltipProvider>
            <div className="space-y-2">
              {filteredProviders.map((p) => {
                const preset = findPreset(p.preset_id)
                return (
                  <div
                    key={p.id}
                    className="flex items-center justify-between gap-3 rounded-md border px-3 py-2.5"
                  >
                    <div className="min-w-0 flex-1 space-y-1">
                      <div className="flex min-w-0 items-center gap-2">
                        <span className="truncate text-sm font-medium">
                          {p.name}
                        </span>
                        {preset && presetLabel(preset) !== p.name && (
                          <span className="truncate text-xs text-muted-foreground">
                            {presetLabel(preset)}
                          </span>
                        )}
                      </div>
                      {/* Narrow or touch, where there is no hover to show
                          it, each endpoint's URL is spelled out on a line of
                          its own beside its format. */}
                      <div className="flex flex-wrap items-center gap-1 max-sm:flex-col max-sm:items-start pointer-coarse:flex-col pointer-coarse:items-start">
                        {p.endpoints.map((e) => (
                          <span
                            key={e.protocol}
                            className="inline-flex min-w-0 max-w-full items-center gap-1.5"
                          >
                            <Tooltip>
                              <TooltipTrigger asChild>
                                <Badge
                                  variant="secondary"
                                  className="px-1.5 py-0 text-3xs"
                                >
                                  {t(`protocols.${e.protocol}`)}
                                </Badge>
                              </TooltipTrigger>
                              <TooltipContent className="font-mono">
                                {e.baseUrl}
                              </TooltipContent>
                            </Tooltip>
                            <span className="hidden min-w-0 truncate font-mono text-2xs text-muted-foreground max-sm:inline pointer-coarse:inline">
                              {e.baseUrl}
                            </span>
                          </span>
                        ))}
                        {p.bound_agents.length > 0 && (
                          <span className="ml-1 flex items-center gap-1 text-2xs text-muted-foreground max-sm:ml-0 pointer-coarse:ml-0">
                            {t("usedBy")}
                            {p.bound_agents.map((b) => (
                              <Tooltip key={b.agentType}>
                                <TooltipTrigger asChild>
                                  <span className="inline-flex">
                                    <AgentIcon
                                      agentType={b.agentType}
                                      className="h-3.5 w-3.5"
                                    />
                                  </span>
                                </TooltipTrigger>
                                <TooltipContent>
                                  {getAgentLabel(b.agentType)}
                                </TooltipContent>
                              </Tooltip>
                            ))}
                          </span>
                        )}
                      </div>
                    </div>
                    <div className="flex shrink-0 gap-1">
                      <Button
                        size="icon"
                        variant="ghost"
                        className="h-7 w-7 pointer-coarse:size-10"
                        onClick={() => {
                          setEditTarget(p)
                          setDialogOpen(true)
                        }}
                        aria-label={t("editProvider")}
                      >
                        <Pencil className="h-3.5 w-3.5" />
                      </Button>
                      <Button
                        size="icon"
                        variant="ghost"
                        className="h-7 w-7 text-destructive pointer-coarse:size-10"
                        onClick={() => setDeleteTarget(p)}
                        aria-label={t("delete")}
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </Button>
                    </div>
                  </div>
                )
              })}
            </div>
          </TooltipProvider>
        )}
      </section>

      <ModelProviderDialog
        provider={editTarget}
        open={dialogOpen}
        onOpenChange={(open) => {
          setDialogOpen(open)
          if (!open) setEditTarget(null)
        }}
        onSaved={loadProviders}
      />

      <AlertDialog
        open={!!deleteTarget}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t("deleteConfirmTitle")}</AlertDialogTitle>
            <AlertDialogDescription>
              {t("deleteConfirmMessage", { name: deleteTarget?.name ?? "" })}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t("cancel")}</AlertDialogCancel>
            <AlertDialogAction onClick={handleDelete}>
              {t("delete")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </ScrollArea>
  )
}
