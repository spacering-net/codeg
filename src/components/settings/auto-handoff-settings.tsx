"use client"

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import {
  ArrowDown,
  ArrowUp,
  Gauge,
  Percent,
  Plus,
  Power,
  RefreshCw,
  X,
} from "lucide-react"
import { toast } from "sonner"

import { AgentIcon } from "@/components/agent-icon"
import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import {
  SettingsError,
  SettingsSaveBar,
  SettingsSection,
} from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Switch } from "@/components/ui/switch"
import {
  acpListAgents,
  type AutoHandoffSettings,
  getAutoHandoffSettings,
  setAutoHandoffSettings,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { subscribe } from "@/lib/platform"
import {
  AUTO_HANDOFF_SETTINGS_CHANGED_EVENT,
  type AcpAgentInfo,
  type AgentType,
} from "@/lib/types"

const MIN_REMAINING_LO = 1
const MIN_REMAINING_HI = 50
const MAX_HANDOFFS_LO = 1
const MAX_HANDOFFS_HI = 10

function clamp(n: number, lo: number, hi: number): number {
  if (!Number.isFinite(n)) return lo
  return Math.min(hi, Math.max(lo, Math.trunc(n)))
}

function sameAgentList(a: AgentType[], b: AgentType[]): boolean {
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false
  }
  return true
}

export function AutoHandoffSettingsSection() {
  const t = useTranslations("AcpAgentSettings.autoHandoff")
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [enabled, setEnabled] = useState(false)
  const [fallbackAgents, setFallbackAgents] = useState<AgentType[]>([])
  const [minRemainingPercent, setMinRemainingPercent] = useState(5)
  const [maxConsecutiveHandoffs, setMaxConsecutiveHandoffs] = useState(4)
  const [agents, setAgents] = useState<AcpAgentInfo[]>([])
  const [loadError, setLoadError] = useState<string | null>(null)
  const [persisted, setPersisted] = useState<AutoHandoffSettings | null>(null)
  const remoteGenRef = useRef(0)

  useEffect(() => {
    let cancelled = false
    const gen = remoteGenRef.current
    void getAutoHandoffSettings()
      .then((s) => {
        if (cancelled) return
        if (remoteGenRef.current === gen) {
          setEnabled(s.enabled)
          setFallbackAgents(s.fallbackAgents)
          setMinRemainingPercent(s.minRemainingPercent)
          setMaxConsecutiveHandoffs(s.maxConsecutiveHandoffs)
          setPersisted(s)
        }
        setLoadError(null)
      })
      .catch((err: unknown) => {
        if (cancelled) return
        setLoadError(toErrorMessage(err))
      })
      .finally(() => {
        if (!cancelled) setLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [])

  useEffect(() => {
    let cancelled = false
    void acpListAgents()
      .then((list) => {
        if (cancelled) return
        setAgents(list.filter((a) => a.enabled && a.agent_type !== "open_claw"))
      })
      .catch(() => {
        if (!cancelled) setAgents([])
      })
    return () => {
      cancelled = true
    }
  }, [])

  useEffect(() => {
    let disposed = false
    let unsubscribe: (() => void) | undefined
    void subscribe<AutoHandoffSettings>(
      AUTO_HANDOFF_SETTINGS_CHANGED_EVENT,
      (remote) => {
        remoteGenRef.current += 1
        setPersisted(remote)
        setEnabled(remote.enabled)
        setFallbackAgents(remote.fallbackAgents)
        setMinRemainingPercent(remote.minRemainingPercent)
        setMaxConsecutiveHandoffs(remote.maxConsecutiveHandoffs)
      }
    )
      .then((fn) => {
        if (disposed) fn()
        else unsubscribe = fn
      })
      .catch(() => {})
    return () => {
      disposed = true
      unsubscribe?.()
    }
  }, [])

  const agentInfoMap = useMemo(() => {
    const map = new Map<AgentType, AcpAgentInfo>()
    for (const info of agents) map.set(info.agent_type, info)
    return map
  }, [agents])

  const availableToAdd = useMemo(() => {
    const chosen = new Set(fallbackAgents)
    return agents.filter((a) => !chosen.has(a.agent_type))
  }, [agents, fallbackAgents])

  const addFallback = useCallback((agent: AgentType) => {
    setFallbackAgents((prev) =>
      prev.includes(agent) ? prev : [...prev, agent]
    )
  }, [])

  const removeFallback = useCallback((agent: AgentType) => {
    setFallbackAgents((prev) => prev.filter((item) => item !== agent))
  }, [])

  const moveFallback = useCallback((index: number, delta: -1 | 1) => {
    setFallbackAgents((prev) => {
      const target = index + delta
      if (target < 0 || target >= prev.length) return prev
      const next = [...prev]
      const [moved] = next.splice(index, 1)
      next.splice(target, 0, moved)
      return next
    })
  }, [])

  const save = useCallback(async () => {
    const payload: AutoHandoffSettings = {
      enabled,
      fallbackAgents,
      minRemainingPercent: clamp(
        minRemainingPercent,
        MIN_REMAINING_LO,
        MIN_REMAINING_HI
      ),
      maxConsecutiveHandoffs: clamp(
        maxConsecutiveHandoffs,
        MAX_HANDOFFS_LO,
        MAX_HANDOFFS_HI
      ),
    }
    setSaving(true)
    const gen = remoteGenRef.current
    try {
      const applied = await setAutoHandoffSettings(payload)
      if (remoteGenRef.current === gen) {
        setPersisted(applied)
        setEnabled(applied.enabled)
        setFallbackAgents(applied.fallbackAgents)
        setMinRemainingPercent(applied.minRemainingPercent)
        setMaxConsecutiveHandoffs(applied.maxConsecutiveHandoffs)
      }
      toast.success(t("saved"))
    } catch (err: unknown) {
      toast.error(t("saveFailed"), {
        description: toErrorMessage(err),
      })
    } finally {
      setSaving(false)
    }
  }, [enabled, fallbackAgents, minRemainingPercent, maxConsecutiveHandoffs, t])

  const dirty =
    persisted !== null &&
    (enabled !== persisted.enabled ||
      !sameAgentList(fallbackAgents, persisted.fallbackAgents) ||
      clamp(minRemainingPercent, MIN_REMAINING_LO, MIN_REMAINING_HI) !==
        persisted.minRemainingPercent ||
      clamp(maxConsecutiveHandoffs, MAX_HANDOFFS_LO, MAX_HANDOFFS_HI) !==
        persisted.maxConsecutiveHandoffs)

  return (
    <SettingsSection
      icon={RefreshCw}
      title={t("title")}
      description={t("description")}
    >
      {loadError && (
        <SettingsError>{t("loadFailed", { detail: loadError })}</SettingsError>
      )}

      <SettingCard>
        <SettingRow
          icon={Power}
          title={t("enable")}
          description={t("enableHint")}
          htmlFor="auto-handoff-enabled"
          control={
            <Switch
              id="auto-handoff-enabled"
              checked={enabled}
              onCheckedChange={setEnabled}
              disabled={loading}
            />
          }
        />

        <SettingRow
          icon={Percent}
          title={t("minRemaining")}
          description={t("minRemainingHint", {
            min: MIN_REMAINING_LO,
            max: MIN_REMAINING_HI,
          })}
          htmlFor="auto-handoff-min-remaining"
          control={
            <Input
              id="auto-handoff-min-remaining"
              type="number"
              min={MIN_REMAINING_LO}
              max={MIN_REMAINING_HI}
              value={minRemainingPercent}
              onChange={(e) => setMinRemainingPercent(Number(e.target.value))}
              disabled={loading || !enabled}
              className="h-8 w-24 bg-background text-xs"
            />
          }
        />

        <SettingRow
          icon={Gauge}
          title={t("maxConsecutive")}
          description={t("maxConsecutiveHint", {
            min: MAX_HANDOFFS_LO,
            max: MAX_HANDOFFS_HI,
          })}
          htmlFor="auto-handoff-max-consecutive"
          control={
            <Input
              id="auto-handoff-max-consecutive"
              type="number"
              min={MAX_HANDOFFS_LO}
              max={MAX_HANDOFFS_HI}
              value={maxConsecutiveHandoffs}
              onChange={(e) =>
                setMaxConsecutiveHandoffs(Number(e.target.value))
              }
              disabled={loading || !enabled}
              className="h-8 w-24 bg-background text-xs"
            />
          }
        />
      </SettingCard>

      <SettingCard>
        <div className="space-y-2.5 p-3">
          <div className="space-y-0.5">
            <p className="text-xs font-medium">{t("fallbacksTitle")}</p>
            <p className="text-2xs text-muted-foreground">
              {t("fallbacksHint")}
            </p>
          </div>

          {fallbackAgents.length > 0 ? (
            <ul className="space-y-1.5" aria-label={t("fallbacksTitle")}>
              {fallbackAgents.map((agent, index) => {
                const info = agentInfoMap.get(agent)
                const label = info?.name ?? getAgentLabel(agent)
                const accountCount = info?.named_accounts?.length ?? 0
                return (
                  <li
                    key={agent}
                    className="flex items-center justify-between gap-2 rounded-md border bg-background px-2.5 py-1.5 text-xs"
                  >
                    <div className="flex min-w-0 items-center gap-2">
                      <span className="w-4 text-center font-mono text-2xs text-muted-foreground">
                        {index + 1}
                      </span>
                      <AgentIcon
                        agentType={agent}
                        className="size-3.5 shrink-0"
                      />
                      <span className="truncate font-medium">{label}</span>
                      {accountCount > 0 && (
                        <span className="text-2xs text-muted-foreground">
                          {t("accountsBadge", { count: accountCount + 1 })}
                        </span>
                      )}
                    </div>
                    <div className="flex items-center gap-1">
                      <Button
                        type="button"
                        size="icon"
                        variant="ghost"
                        className="size-6"
                        disabled={loading || !enabled || index === 0}
                        onClick={() => moveFallback(index, -1)}
                        aria-label={t("moveUp", { agent: label })}
                      >
                        <ArrowUp className="size-3" />
                      </Button>
                      <Button
                        type="button"
                        size="icon"
                        variant="ghost"
                        className="size-6"
                        disabled={
                          loading ||
                          !enabled ||
                          index === fallbackAgents.length - 1
                        }
                        onClick={() => moveFallback(index, 1)}
                        aria-label={t("moveDown", { agent: label })}
                      >
                        <ArrowDown className="size-3" />
                      </Button>
                      <Button
                        type="button"
                        size="icon"
                        variant="ghost"
                        className="size-6"
                        disabled={loading || !enabled}
                        onClick={() => removeFallback(agent)}
                        aria-label={t("removeFallback", { agent: label })}
                      >
                        <X className="size-3" />
                      </Button>
                    </div>
                  </li>
                )
              })}
            </ul>
          ) : (
            <p className="text-2xs text-muted-foreground">
              {t("fallbacksEmpty")}
            </p>
          )}

          {availableToAdd.length > 0 && (
            <div className="flex flex-wrap gap-1.5 pt-1">
              {availableToAdd.map((agent) => (
                <Button
                  key={agent.agent_type}
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-7 gap-1.5 px-2 text-2xs"
                  disabled={loading || !enabled}
                  onClick={() => addFallback(agent.agent_type)}
                >
                  <Plus className="size-3" />
                  <AgentIcon
                    agentType={agent.agent_type}
                    className="size-3 shrink-0"
                  />
                  <span>{agent.name}</span>
                </Button>
              ))}
            </div>
          )}
        </div>
      </SettingCard>

      <SettingsSaveBar
        onSave={() => void save()}
        saving={saving}
        disabled={loading || !dirty}
        label={t("save")}
        savingLabel={t("saving")}
      />
    </SettingsSection>
  )
}
