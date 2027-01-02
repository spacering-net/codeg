"use client"

import {
  Fragment,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react"
import { Loader2, Pencil, Plus, Server, Trash2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  ProviderAgentsDialog,
  agentsServedBy,
  kindsOf,
  useAgentNames,
  useProviderAgents,
} from "@/components/settings/model-provider-agents"
import { usePresetLabel } from "@/components/settings/model-provider-choice"
import { ModelProviderDeleteDialog } from "@/components/settings/model-provider-delete-dialog"
import { ModelProviderDialog } from "@/components/settings/model-provider-dialog"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { ScrollArea } from "@/components/ui/scroll-area"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip"
import {
  useHeadlineBalance,
  useWindowLabel,
} from "@/components/usage-limits/usage-limit-card"
import { listModelProviders } from "@/lib/api/model-providers"
import { SOURCES_CHANGED_EVENT } from "@/lib/api/sources"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import { findPreset } from "@/lib/provider-presets"
import { usageReportOf } from "@/lib/source-label"
import {
  PROVIDER_PROTOCOLS,
  type ModelProviderInfo,
  type ProviderProtocol,
  type UsageReport,
} from "@/lib/types"
import {
  figuresOf,
  headlineWindows,
  shownPercent,
} from "@/lib/usage-limits/format"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"

const ALL = "__all__"

/** The dialog on screen and the provider it is about, as it was when that was
 *  opened. It stays while the dialog closes, and once the provider is gone, so
 *  that neither the text changes nor an edit turns into a new one. */
interface Shown {
  dialog: "edit" | "agents" | "delete" | null
  provider: ModelProviderInfo | null
}

export function ModelProviderSettings() {
  const t = useTranslations("ModelProviderSettings")
  const [providers, setProviders] = useState<ModelProviderInfo[]>([])
  const [loading, setLoading] = useState(true)
  const [filter, setFilter] = useState<ProviderProtocol | null>(null)
  const [shown, setShown] = useState<Shown>({ dialog: null, provider: null })
  const agents = useProviderAgents()

  const lastRead = useRef(0)
  /** `quietly`: the user didn't do anything, so a failure isn't said. */
  const load = useCallback(
    async (quietly = false) => {
      const read = ++lastRead.current
      try {
        const list = await listModelProviders()
        // A later read answers for this one.
        if (read === lastRead.current) setProviders(list)
      } catch {
        if (read === lastRead.current && !quietly) toast.error(t("loadFailed"))
      } finally {
        setLoading(false)
      }
    },
    [t]
  )

  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- initial provider list fetch
    void load()
  }, [load])

  // Who uses a provider changes with the agents' connections, here or in
  // another window, which is told. A provider nobody uses may change there
  // without a word: it is read when this window is come back to.
  useEffect(() => {
    let stop: (() => void) | null = null
    let left = false
    const again = () => void load(true)
    window.addEventListener("focus", again)
    const offReconnect = onTransportReconnect(again)
    subscribe(SOURCES_CHANGED_EVENT, again).then(
      (unsubscribe) => {
        if (left) unsubscribe()
        else stop = unsubscribe
      },
      () => {}
    )
    return () => {
      left = true
      stop?.()
      offReconnect?.()
      window.removeEventListener("focus", again)
    }
  }, [load])

  // Balances as far as they are known: opening the page asks nobody.
  const ensureUsage = useUsageLimitsStore((s) => s.ensure)
  useEffect(() => ensureUsage(), [ensureUsage])

  const listed = useMemo(
    () =>
      filter
        ? providers.filter((p) =>
            p.endpoints.some((e) => e.protocol === filter)
          )
        : providers,
    [providers, filter]
  )

  const target =
    providers.find((p) => p.id === shown.provider?.id) ?? shown.provider
  const show = (
    dialog: Shown["dialog"],
    provider: ModelProviderInfo | null = null
  ) => setShown({ dialog, provider })
  const dialogProps = (dialog: Shown["dialog"]) => ({
    provider: target,
    open: shown.dialog === dialog,
    onOpenChange: (open: boolean) => {
      if (!open) setShown((now) => ({ ...now, dialog: null }))
    },
  })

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
            value={filter ?? ALL}
            onValueChange={(v) =>
              setFilter(v === ALL ? null : (v as ProviderProtocol))
            }
          >
            <SelectTrigger
              className="h-8 w-full text-xs sm:w-52"
              aria-label={t("filterByProtocol")}
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value={ALL}>{t("filterAll")}</SelectItem>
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
            onClick={() => show("edit")}
          >
            <Plus className="h-3.5 w-3.5 mr-1" />
            {t("newProvider")}
          </Button>
        </div>

        {loading ? (
          <div className="flex items-center justify-center py-8">
            <Loader2 className="h-5 w-5 animate-spin text-muted-foreground" />
          </div>
        ) : listed.length === 0 ? (
          <div className="flex flex-col items-center justify-center py-8 text-muted-foreground">
            <Server className="h-8 w-8 mb-2 opacity-40" />
            <span className="text-xs">{t("noProviders")}</span>
          </div>
        ) : (
          <TooltipProvider>
            <div className="space-y-2">
              {listed.map((provider) => {
                const used = kindsOf(provider.sources)
                const more = agentsServedBy(agents ?? [], provider.endpoints)
                return (
                  <ProviderRow
                    key={provider.id}
                    provider={provider}
                    canUseForMore={more.some((a) => !used.includes(a.kind))}
                    onUseFor={() => show("agents", provider)}
                    onEdit={() => show("edit", provider)}
                    onDelete={() => show("delete", provider)}
                  />
                )
              })}
            </div>
          </TooltipProvider>
        )}
      </section>

      <ModelProviderDialog
        {...dialogProps("edit")}
        onSaved={() => void load()}
      />
      <ProviderAgentsDialog
        {...dialogProps("agents")}
        onAdded={() => void load()}
      />
      <ModelProviderDeleteDialog
        {...dialogProps("delete")}
        onDeleted={() => void load()}
      />
    </ScrollArea>
  )
}

/** What is left with a provider, in a few words: its money, or the most
 *  strained window of its plan. */
function useLeftText(): (report: UsageReport) => string | null {
  const t = useTranslations("ModelProviderSettings")
  const tUsage = useTranslations("UsageLimits")
  const windowLabel = useWindowLabel()
  const headlineBalance = useHeadlineBalance()
  return (report) => {
    const [headline] = headlineWindows([report])
    if (headline?.window) {
      const pct = shownPercent(headline.window.used_percent, "left")
      return `${windowLabel(headline.window)} ${tUsage("percentLeft", { pct })}`
    }
    const figures = figuresOf(report.state)
    const amount = figures ? headlineBalance(figures) : null
    // What was spent says so itself.
    return amount && figures?.balances.some((b) => b.remaining != null)
      ? t("balance", { amount })
      : amount
  }
}

function ProviderRow({
  provider,
  canUseForMore,
  onUseFor,
  onEdit,
  onDelete,
}: {
  provider: ModelProviderInfo
  /** An agent that doesn't use it yet could. */
  canUseForMore: boolean
  onUseFor: () => void
  onEdit: () => void
  onDelete: () => void
}) {
  const t = useTranslations("ModelProviderSettings")
  const presetLabel = usePresetLabel()
  const agentNames = useAgentNames()
  const leftText = useLeftText()
  const usage = useUsageLimitsStore((s) => s.snapshot)

  const preset = findPreset(provider.preset_id)
  const billing = provider.billing ?? preset?.billing
  const report = provider.sources
    .map((source) => usageReportOf(usage, source.instance))
    .find((found) => found !== null)
  const left = report ? leftText(report) : null

  const facts: { id: string; text: ReactNode }[] = [
    {
      id: "key",
      text: provider.no_key ? (
        t("keyNotNeeded")
      ) : !provider.has_key ? (
        <span className="text-destructive">{t("keyMissing")}</span>
      ) : provider.key_hint ? (
        t("keyHint", { hint: provider.key_hint })
      ) : (
        t("keySaved")
      ),
    },
  ]
  if (billing) {
    facts.push({
      id: "billing",
      text: billing === "metered" ? t("billingMetered") : t("billingPlan"),
    })
  }
  if (left) facts.push({ id: "left", text: left })

  return (
    <div className="flex flex-col gap-2 rounded-md border px-3 py-2.5 sm:flex-row sm:items-center sm:justify-between sm:gap-3">
      <div className="min-w-0 flex-1 space-y-1">
        <div className="flex min-w-0 items-center gap-2">
          <span className="truncate text-sm font-medium">{provider.name}</span>
          {preset && presetLabel(preset) !== provider.name && (
            <span className="truncate text-xs text-muted-foreground">
              {presetLabel(preset)}
            </span>
          )}
        </div>
        <p className="text-xs text-muted-foreground tabular-nums">
          {facts.map(({ id, text }, index) => (
            <Fragment key={id}>
              {index > 0 ? " · " : null}
              <span>{text}</span>
            </Fragment>
          ))}
        </p>
        {/* Narrow or touch, where there is no hover to show it, each
            endpoint's URL is spelled out on a line of its own beside its
            format. */}
        <div className="flex flex-wrap items-center gap-1 max-sm:flex-col max-sm:items-start pointer-coarse:flex-col pointer-coarse:items-start">
          {provider.endpoints.map((e) => (
            <span
              key={e.protocol}
              className="inline-flex min-w-0 max-w-full items-center gap-1.5"
            >
              <Tooltip>
                <TooltipTrigger asChild>
                  <Badge variant="secondary" className="px-1.5 py-0 text-3xs">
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
        </div>
      </div>
      <div className="flex min-w-0 items-center gap-1 sm:max-w-[55%] sm:shrink-0">
        {provider.sources.length > 0 ? (
          <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground sm:text-end">
            {t("usedBy", { agents: agentNames(kindsOf(provider.sources)) })}
          </span>
        ) : (
          <span className="flex-1" />
        )}
        {canUseForMore ? (
          <Button
            size="sm"
            variant="ghost"
            className="h-7 text-xs pointer-coarse:h-10"
            onClick={onUseFor}
          >
            {t("useForOpen")}
          </Button>
        ) : null}
        <Button
          size="icon"
          variant="ghost"
          className="h-7 w-7 pointer-coarse:size-10"
          onClick={onEdit}
          aria-label={t("editProvider")}
        >
          <Pencil className="h-3.5 w-3.5" />
        </Button>
        <Button
          size="icon"
          variant="ghost"
          className="h-7 w-7 text-destructive pointer-coarse:size-10"
          onClick={onDelete}
          aria-label={t("delete")}
        >
          <Trash2 className="h-3.5 w-3.5" />
        </Button>
      </div>
    </div>
  )
}
