"use client"

import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { AgentIcon } from "@/components/agent-icon"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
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
import { Switch } from "@/components/ui/switch"
import { usageLimitsSaveSettings } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import type {
  AgentUsageRow,
  UsageLimitsSettings,
  UsageLimitsSnapshot,
} from "@/lib/types"
import {
  useUsageViewPrefs,
  type StatusBarHeadlineMode,
} from "@/lib/usage-limits/view-prefs"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"
import { useNotApplicableText } from "./not-applicable"

const INTERVALS = [5, 10, 15, 30] as const
const HEADLINE_MODES: readonly {
  value: StatusBarHeadlineMode
  labelKey:
    | "statusBarHeadlineOptions.primary"
    | "statusBarHeadlineOptions.highest"
    | "statusBarHeadlineOptions.session"
    | "statusBarHeadlineOptions.weekly"
}[] = [
  { value: "primary", labelKey: "statusBarHeadlineOptions.primary" },
  { value: "highest", labelKey: "statusBarHeadlineOptions.highest" },
  { value: "session", labelKey: "statusBarHeadlineOptions.session" },
  { value: "weekly", labelKey: "statusBarHeadlineOptions.weekly" },
]

/**
 * The limits page's settings, in a dialog on the page (prototype ⑤): the
 * master switch, the refresh interval and a switch per agent. Every change
 * applies at once; "Done" only closes.
 */
export function UsageLimitsSettingsDialog({
  open,
  onOpenChange,
  snapshot,
  rows,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  snapshot: UsageLimitsSnapshot
  /** The agent rows to offer: enabled agents this window shows. */
  rows: AgentUsageRow[]
}) {
  const t = useTranslations("UsageLimits")
  const offer = useUsageLimitsStore((s) => s.offer)
  const statusBarHeadline = useUsageViewPrefs((s) => s.statusBarHeadline)
  const setStatusBarHeadline = useUsageViewPrefs((s) => s.setStatusBarHeadline)
  const showScopedDot = useUsageViewPrefs((s) => s.showScopedDot)
  const setShowScopedDot = useUsageViewPrefs((s) => s.setShowScopedDot)
  const hoverPreview = useUsageViewPrefs((s) => s.hoverPreview)
  const setHoverPreview = useUsageViewPrefs((s) => s.setHoverPreview)
  const notApplicableText = useNotApplicableText()
  const settings = snapshot.settings
  const statusBarControlsDisabled = !settings.enabled || !settings.status_bar

  const save = (next: UsageLimitsSettings) => {
    usageLimitsSaveSettings(next)
      .then(offer)
      .catch((error) => toast.error(toErrorMessage(error)))
  }

  const reportOf = (row: AgentUsageRow) =>
    row.status.kind === "report"
      ? snapshot.reports.find(
          (r) => row.status.kind === "report" && r.id === row.status.report_id
        )
      : undefined

  const describe = (row: AgentUsageRow) => {
    if (row.status.kind === "not_applicable")
      return notApplicableText(row.status.reason)
    if (row.status.kind === "off") return t("agentOff")
    const report = reportOf(row)
    if (!report) return t("agentSubscription")
    if (report.provider_name)
      return t("agentProvider", { name: report.provider_name })
    return report.plan_label
      ? `${t("agentSubscription")} · ${report.plan_label}`
      : t("agentSubscription")
  }

  const toggleAgent = (row: AgentUsageRow, on: boolean) => {
    const disabled = settings.disabled_agents.filter(
      (agent) => agent !== row.agent_type
    )
    save({
      ...settings,
      disabled_agents: on ? disabled : [...disabled, row.agent_type],
    })
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{t("settingsTitle")}</DialogTitle>
          <DialogDescription className="sr-only">
            {t("masterHint")}
          </DialogDescription>
        </DialogHeader>
        <div className="space-y-4">
          <SettingRow title={t("masterTitle")} hint={t("masterHint")}>
            <Switch
              checked={settings.enabled}
              onCheckedChange={(enabled) => save({ ...settings, enabled })}
              aria-label={t("masterTitle")}
            />
          </SettingRow>
          <SettingRow title={t("intervalTitle")} hint={t("intervalHint")}>
            <Select
              value={String(settings.interval_mins)}
              disabled={!settings.enabled}
              onValueChange={(value) =>
                save({ ...settings, interval_mins: Number(value) })
              }
            >
              <SelectTrigger
                className="h-8 w-28"
                aria-label={t("intervalTitle")}
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {INTERVALS.map((mins) => (
                  <SelectItem key={mins} value={String(mins)}>
                    {t("intervalOption", { minutes: mins })}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </SettingRow>
          <SettingRow title={t("statusBarTitle")} hint={t("statusBarHint")}>
            <Switch
              checked={settings.status_bar}
              disabled={!settings.enabled}
              onCheckedChange={(status_bar) =>
                save({ ...settings, status_bar })
              }
              aria-label={t("statusBarTitle")}
            />
          </SettingRow>
          <SettingRow
            title={t("statusBarHeadlineTitle")}
            hint={t("statusBarHeadlineHint")}
          >
            <Select
              value={statusBarHeadline}
              disabled={statusBarControlsDisabled}
              onValueChange={(value) =>
                setStatusBarHeadline(value as StatusBarHeadlineMode)
              }
            >
              <SelectTrigger
                className="h-8 min-w-36"
                aria-label={t("statusBarHeadlineTitle")}
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {HEADLINE_MODES.map(({ value, labelKey }) => (
                  <SelectItem key={value} value={value}>
                    {t(labelKey)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </SettingRow>
          <SettingRow
            title={t("statusBarScopedDotTitle")}
            hint={t("statusBarScopedDotHint")}
          >
            <Switch
              checked={showScopedDot}
              disabled={
                statusBarControlsDisabled || statusBarHeadline === "highest"
              }
              onCheckedChange={setShowScopedDot}
              aria-label={t("statusBarScopedDotTitle")}
            />
          </SettingRow>
          <SettingRow
            title={t("statusBarHoverPreviewTitle")}
            hint={t("statusBarHoverPreviewHint")}
          >
            <Switch
              checked={hoverPreview}
              disabled={statusBarControlsDisabled}
              onCheckedChange={setHoverPreview}
              aria-label={t("statusBarHoverPreviewTitle")}
            />
          </SettingRow>
          {rows.length > 0 ? (
            <div>
              <div className="text-[0.8125rem] font-medium">
                {t("agentsTitle")}
              </div>
              <p className="mt-0.5 text-xs text-muted-foreground">
                {t("agentsHint")}
              </p>
              <div className="mt-2 max-h-72 divide-y divide-border overflow-y-auto rounded-lg border border-border">
                {rows.map((row) => {
                  const applicable = row.status.kind !== "not_applicable"
                  const on = row.status.kind !== "off"
                  return (
                    <div
                      key={row.agent_type}
                      className="flex items-center gap-3 px-3 py-2"
                    >
                      <AgentIcon
                        agentType={row.agent_type}
                        className="size-4 shrink-0"
                      />
                      <div className="min-w-0 flex-1">
                        <div className="truncate text-[0.8125rem]">
                          {getAgentLabel(row.agent_type)}
                        </div>
                        <div className="truncate text-xs text-muted-foreground">
                          {describe(row)}
                        </div>
                      </div>
                      <Switch
                        checked={on && applicable}
                        disabled={!settings.enabled || (!applicable && on)}
                        onCheckedChange={(next) => toggleAgent(row, next)}
                        aria-label={getAgentLabel(row.agent_type)}
                      />
                    </div>
                  )
                })}
              </div>
            </div>
          ) : null}
        </div>
        <DialogFooter>
          <Button type="button" onClick={() => onOpenChange(false)}>
            {t("done")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

function SettingRow({
  title,
  hint,
  children,
}: {
  title: string
  hint: string
  children: React.ReactNode
}) {
  return (
    <div className="flex items-start gap-4">
      <div className="min-w-0 flex-1">
        <div className="text-[0.8125rem] font-medium">{title}</div>
        <p className="mt-0.5 text-xs leading-relaxed text-muted-foreground">
          {hint}
        </p>
      </div>
      <div className="shrink-0 pt-0.5">{children}</div>
    </div>
  )
}
