"use client"

import { useCallback, useEffect, useMemo, useState } from "react"
import { ExternalLink, Eye, EyeOff, Loader2, Plus, Trash2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { ModelIdListField } from "@/components/settings/provider-models"
import { useProviderModels } from "@/hooks/use-provider-models"
import { createModelProvider, updateModelProvider } from "@/lib/api"
import { describeCodexSaveError } from "@/lib/codex-catalog-error"
import type { CodexCatalogTranslator } from "@/lib/codex-catalog-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { openUrl } from "@/lib/platform"
import { agentsTalking, modelsProtocolOf } from "@/lib/provider-binding"
import {
  PROVIDER_PRESETS,
  findPreset,
  type ProviderPreset,
} from "@/lib/provider-presets"
import {
  PROVIDER_PROTOCOLS,
  normalizeModelIds,
  type ModelProviderInfo,
  type ProviderEndpoint,
  type ProviderModelEntry,
  type ProviderProtocol,
} from "@/lib/types"
import { cn } from "@/lib/utils"

const CUSTOM_PRESET = "__custom__"

interface EndpointRow {
  /** Stable React key; rows can be removed from the middle. */
  key: number
  protocol: ProviderProtocol
  baseUrl: string
}

let nextRowKey = 1
function rows(endpoints: readonly ProviderEndpoint[]): EndpointRow[] {
  return endpoints.map((e) => ({
    key: nextRowKey++,
    protocol: e.protocol,
    baseUrl: e.baseUrl,
  }))
}

/** The rows as the backend takes them: trimmed, the empty ones left out. */
export function endpointsOf(
  list: readonly Pick<EndpointRow, "protocol" | "baseUrl">[]
): ProviderEndpoint[] {
  return list
    .map((r) => ({ protocol: r.protocol, baseUrl: r.baseUrl.trim() }))
    .filter((e) => e.baseUrl.length > 0)
}

/** Ids to entries, keeping what was known about each id already. */
function entriesOf(
  ids: readonly string[],
  known: readonly ProviderModelEntry[]
): ProviderModelEntry[] {
  return ids.map((id) => known.find((m) => m.id === id) ?? { id })
}

/** "Kimi (China)" / "Anthropic". */
export function usePresetLabel() {
  const t = useTranslations("ModelProviderSettings")
  return useCallback(
    (preset: ProviderPreset) =>
      preset.region
        ? t("presetWithRegion", {
            name: preset.name,
            region: t(`presetRegion.${preset.region}`),
          })
        : preset.name,
    [t]
  )
}

interface ModelProviderDialogProps {
  /** `null` adds a provider; a provider edits it. */
  provider: ModelProviderInfo | null
  open: boolean
  onOpenChange: (open: boolean) => void
  onSaved: () => void
}

/**
 * Add or edit a model provider: its name and key, one base URL per wire
 * format it serves, and the models it lists. Which agents can use it follows
 * from the formats; how each agent uses it (its model settings) is set on the
 * agent's own page.
 */
export function ModelProviderDialog({
  provider,
  open,
  onOpenChange,
  onSaved,
}: ModelProviderDialogProps) {
  const t = useTranslations("ModelProviderSettings")
  const tCatalog = useTranslations(
    "CodexModelEditor.catalogSource"
  ) as unknown as CodexCatalogTranslator
  const presetLabel = usePresetLabel()
  const editing = provider != null

  const [presetId, setPresetId] = useState<string | null>(null)
  const [name, setName] = useState("")
  const [apiKey, setApiKey] = useState("")
  const [showKey, setShowKey] = useState(false)
  const [endpointRows, setEndpointRows] = useState<EndpointRow[]>([])
  const [modelIds, setModelIds] = useState<string[]>([])
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)

  // Seed the form each time it opens.
  useEffect(() => {
    if (!open) return
    /* eslint-disable react-hooks/set-state-in-effect -- seeding the form from the provider when the dialog opens */
    setPresetId(provider?.preset_id ?? null)
    setName(provider?.name ?? "")
    setApiKey(provider?.api_key ?? "")
    setShowKey(false)
    setEndpointRows(
      rows(
        provider?.endpoints ?? [{ protocol: "anthropic_messages", baseUrl: "" }]
      )
    )
    setModelIds(provider?.models.map((m) => m.id) ?? [])
    setError(null)
    /* eslint-enable react-hooks/set-state-in-effect */
  }, [open, provider])

  const preset = findPreset(presetId)

  const applyPreset = useCallback(
    (id: string) => {
      if (id === CUSTOM_PRESET) {
        setPresetId(null)
        return
      }
      const next = findPreset(id)
      if (!next) return
      // The name follows the preset until the user types their own.
      setName((current) =>
        !current.trim() || current === (preset ? presetLabel(preset) : "")
          ? presetLabel(next)
          : current
      )
      setPresetId(next.id)
      setEndpointRows(rows(next.endpoints))
    },
    [preset, presetLabel]
  )

  const usedProtocols = endpointRows.map((r) => r.protocol)
  const freeProtocols = PROVIDER_PROTOCOLS.filter(
    (p) => !usedProtocols.includes(p)
  )

  const updateRow = (key: number, patch: Partial<EndpointRow>) =>
    setEndpointRows((current) =>
      current.map((r) => (r.key === key ? { ...r, ...patch } : r))
    )

  // Models are listed through the first endpoint that has a URL, with the
  // key typed here (or, editing, the saved one).
  const listing = endpointsOf(endpointRows)[0] ?? null
  const providerModels = useProviderModels(
    open && listing
      ? {
          protocol: modelsProtocolOf(listing.protocol),
          baseUrl: listing.baseUrl,
          apiKey,
          providerId: editing ? provider.id : null,
        }
      : null
  )

  const handleSubmit = useCallback(async () => {
    const endpoints = endpointsOf(endpointRows)
    if (!name.trim()) {
      setError(t("nameRequired"))
      return
    }
    if (!apiKey.trim()) {
      setError(t("apiKeyRequired"))
      return
    }
    if (endpoints.length === 0) {
      setError(t("endpointRequired"))
      return
    }
    const known = [
      ...(provider?.models ?? []),
      ...providerModels.models.map((m) => ({
        id: m.id,
        name: m.displayName,
        contextWindow: m.contextWindow,
      })),
    ]
    const models = entriesOf(normalizeModelIds(modelIds), known)
    setLoading(true)
    setError(null)
    try {
      if (provider) {
        const { affectedRunningSessions } = await updateModelProvider({
          id: provider.id,
          name: name.trim(),
          apiKey: apiKey.trim(),
          endpoints,
          models,
          presetId: presetId ?? "",
        })
        toast.success(t("editSuccess"))
        // Bound agents' running sessions stay on the old endpoint and key
        // until restarted.
        if (affectedRunningSessions > 0) {
          toast.info(
            t("affectedRunningSessions", { count: affectedRunningSessions })
          )
        }
      } else {
        await createModelProvider({
          name: name.trim(),
          apiKey: apiKey.trim(),
          endpoints,
          models,
          presetId,
        })
        toast.success(t("createSuccess"))
      }
      onOpenChange(false)
      onSaved()
    } catch (err: unknown) {
      const message = describeCodexSaveError(err, tCatalog)
      const prefix = "PROVIDER_ENDPOINT_IN_USE:"
      setError(
        message.includes(prefix)
          ? t("endpointInUse", {
              agents: message.substring(
                message.indexOf(prefix) + prefix.length
              ),
            })
          : message
      )
    } finally {
      setLoading(false)
    }
  }, [
    apiKey,
    endpointRows,
    modelIds,
    name,
    onOpenChange,
    onSaved,
    presetId,
    provider,
    providerModels.models,
    t,
    tCatalog,
  ])

  const presetItems = useMemo(
    () => PROVIDER_PRESETS.map((p) => ({ id: p.id, label: presetLabel(p) })),
    [presetLabel]
  )

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        className={cn(
          "max-h-[90vh] overflow-y-auto sm:max-w-xl",
          // A phone: the whole screen, edge to edge, its top and its footer
          // clear of the notch and the home indicator.
          "max-sm:fixed max-sm:inset-0 max-sm:h-dvh max-sm:max-h-none max-sm:w-auto max-sm:max-w-none max-sm:rounded-none max-sm:ring-0 max-sm:pt-[max(1.5rem,env(safe-area-inset-top))] max-sm:pb-[max(1.5rem,env(safe-area-inset-bottom))]"
        )}
        closeButtonClassName="max-sm:top-[max(1rem,env(safe-area-inset-top))]"
      >
        <DialogHeader>
          <DialogTitle>
            {editing ? t("editProvider") : t("addProvider")}
          </DialogTitle>
        </DialogHeader>

        <div className="space-y-4">
          <div className="space-y-1.5">
            <label className="text-xs font-medium">{t("preset")}</label>
            <div className="flex items-center gap-2">
              <Select
                value={presetId ?? CUSTOM_PRESET}
                onValueChange={applyPreset}
              >
                <SelectTrigger
                  className="h-8 flex-1 text-xs"
                  aria-label={t("preset")}
                >
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value={CUSTOM_PRESET}>
                    {t("presetCustom")}
                  </SelectItem>
                  {presetItems.map((p) => (
                    <SelectItem key={p.id} value={p.id}>
                      {p.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              {preset && (
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  className="h-8 gap-1 text-xs"
                  onClick={() => void openUrl(preset.keysUrl)}
                >
                  <ExternalLink className="h-3.5 w-3.5" />
                  {t("getApiKey")}
                </Button>
              )}
            </div>
          </div>

          <div className="space-y-1.5">
            <label htmlFor="mp-name" className="text-xs font-medium">
              {t("providerName")}
            </label>
            <Input
              id="mp-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={t("providerNamePlaceholder")}
            />
          </div>

          <div className="space-y-1.5">
            <label htmlFor="mp-key" className="text-xs font-medium">
              {t("apiKey")}
            </label>
            <div className="flex items-center gap-2">
              <Input
                id="mp-key"
                type={showKey ? "text" : "password"}
                value={apiKey}
                onChange={(e) => setApiKey(e.target.value)}
                placeholder={t("apiKeyPlaceholder")}
              />
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={() => setShowKey((v) => !v)}
                aria-label={showKey ? t("hideApiKey") : t("showApiKey")}
              >
                {showKey ? (
                  <EyeOff className="h-3.5 w-3.5" />
                ) : (
                  <Eye className="h-3.5 w-3.5" />
                )}
              </Button>
            </div>
          </div>

          <div className="space-y-2">
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-medium">{t("endpoints")}</span>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="h-7 gap-1 text-xs"
                disabled={freeProtocols.length === 0}
                onClick={() =>
                  setEndpointRows((current) => [
                    ...current,
                    {
                      key: nextRowKey++,
                      protocol: freeProtocols[0],
                      baseUrl: "",
                    },
                  ])
                }
              >
                <Plus className="h-3.5 w-3.5" />
                {t("addEndpoint")}
              </Button>
            </div>
            <p className="text-2xs text-muted-foreground">
              {t("endpointsHint")}
            </p>
            {endpointRows.map((row) => {
              const agents = agentsTalking(row.protocol)
              return (
                <div
                  key={row.key}
                  className="space-y-1 rounded-md border px-2.5 py-2"
                >
                  {/* A phone: the format and its remove button over the
                      URL, which gets the full width. */}
                  <div className="flex flex-wrap items-center gap-2 sm:flex-nowrap">
                    <Select
                      value={row.protocol}
                      onValueChange={(value) =>
                        updateRow(row.key, {
                          protocol: value as ProviderProtocol,
                        })
                      }
                    >
                      <SelectTrigger
                        className="h-8 shrink-0 text-xs max-sm:w-auto max-sm:min-w-0 max-sm:flex-1 sm:w-48"
                        aria-label={t("protocol")}
                      >
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        {PROVIDER_PROTOCOLS.filter(
                          (p) =>
                            p === row.protocol || !usedProtocols.includes(p)
                        ).map((p) => (
                          <SelectItem key={p} value={p}>
                            {t(`protocols.${p}`)}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                    <Input
                      className="h-8 flex-1 font-mono text-xs max-sm:order-last max-sm:basis-full"
                      value={row.baseUrl}
                      onChange={(e) =>
                        updateRow(row.key, { baseUrl: e.target.value })
                      }
                      placeholder={t(`protocolUrlPlaceholder.${row.protocol}`)}
                      aria-label={t("baseUrl")}
                    />
                    <Button
                      type="button"
                      size="icon"
                      variant="ghost"
                      className="h-7 w-7 shrink-0 text-destructive"
                      disabled={endpointRows.length <= 1}
                      onClick={() =>
                        setEndpointRows((current) =>
                          current.filter((r) => r.key !== row.key)
                        )
                      }
                      aria-label={t("removeEndpoint")}
                    >
                      <Trash2 className="h-3.5 w-3.5" />
                    </Button>
                  </div>
                  <p className="text-2xs text-muted-foreground">
                    {agents.length > 0
                      ? t("usableBy", {
                          agents: agents
                            .map((a) => getAgentLabel(a))
                            .join(", "),
                        })
                      : t("usableByNone")}
                  </p>
                </div>
              )
            })}
          </div>

          <ModelIdListField
            ids={modelIds}
            onChange={setModelIds}
            state={providerModels}
            title={t("models")}
            hint={t("modelsHint")}
          />

          {error && (
            <div className="rounded-md border border-red-500/30 bg-red-500/5 px-3 py-2 text-xs text-red-400">
              {error}
            </div>
          )}
        </div>

        <DialogFooter>
          <Button
            variant="outline"
            onClick={() => onOpenChange(false)}
            disabled={loading}
          >
            {t("cancel")}
          </Button>
          <Button onClick={handleSubmit} disabled={loading}>
            {loading && <Loader2 className="mr-1 h-3.5 w-3.5 animate-spin" />}
            {editing ? t("save") : t("create")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
