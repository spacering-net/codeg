"use client"

/**
 * Multi-agent delegation settings panel. Three top-level concerns split into
 * tabs:
 *
 *   * "General" — the switch, how deep agents may start agents, and how many
 *     may run at once in one conversation. Persisted as `delegation.enabled`
 *     / `delegation.depth_limit` / `delegation.parallel_limit`.
 *   * "Agent defaults" — per-agent overrides (connection, mode and
 *     config_values) an agent started by another one runs with, where the call
 *     names none. Persisted as `delegation.agent_defaults` (one JSON blob).
 *   * "Assistants" — the user's assistants. Each change is written at once,
 *     so the section's save bar does not apply to (and is hidden on) it.
 *
 * Mounted under `/settings/collaboration` above the in-conversation tools,
 * because delegation is a global feature — not per-agent — and doesn't belong
 * on `/settings/agents`.
 */

import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import {
  AlertTriangle,
  Bubbles,
  Gauge,
  Layers,
  Power,
  Users,
} from "lucide-react"
import { toast } from "sonner"

import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import {
  SettingsError,
  SettingsSaveBar,
  SettingsSection,
} from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Switch } from "@/components/ui/switch"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import {
  acpListAgents,
  type DelegationSettings,
  getDelegationSettings,
  setDelegationSettings,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { subscribe } from "@/lib/platform"
import { DELEGATION_SETTINGS_CHANGED_EVENT } from "@/lib/types"
import type { AgentType, DelegationAgentDefaults } from "@/lib/types"
import { openPersonalAgentPage } from "@/lib/personal-agent-open"
import { DelegationAgentDefaultsPanel } from "./delegation-agent-defaults"

type DelegationTab = "general" | "agentDefaults"

type AgentDefaults = Partial<Record<AgentType, DelegationAgentDefaults>>

/** Whether two entries say the same: one with neither options nor a source
 *  fixed is no entry. */
function sameEntry(
  a: DelegationAgentDefaults | undefined,
  b: DelegationAgentDefaults | undefined
): boolean {
  if ((a?.agent_instance ?? null) !== (b?.agent_instance ?? null)) return false
  if ((a?.mode_id ?? null) !== (b?.mode_id ?? null)) return false
  const av = a?.config_values ?? {}
  const bv = b?.config_values ?? {}
  const ids = new Set([...Object.keys(av), ...Object.keys(bv)])
  for (const id of ids) if (av[id] !== bv[id]) return false
  return true
}

function agentsOf(...sets: AgentDefaults[]): AgentType[] {
  return [...new Set(sets.flatMap((set) => Object.keys(set)))] as AgentType[]
}

function sameDefaults(a: AgentDefaults, b: AgentDefaults): boolean {
  return agentsOf(a, b).every((kind) => sameEntry(a[kind], b[kind]))
}

/** `draft` with the agents the user didn't edit (they are as in `base`) as
 *  `next` has them. */
function followDefaults(
  draft: AgentDefaults,
  base: AgentDefaults,
  next: AgentDefaults
): AgentDefaults {
  if (sameDefaults(draft, base)) return next
  const out: AgentDefaults = {}
  for (const kind of agentsOf(draft, next)) {
    const from = sameEntry(draft[kind], base[kind]) ? next : draft
    if (from[kind]) out[kind] = from[kind]
  }
  return out
}

function sameSettings(a: DelegationSettings, b: DelegationSettings): boolean {
  return (
    a.enabled === b.enabled &&
    a.depth_limit === b.depth_limit &&
    a.parallel_limit === b.parallel_limit &&
    sameDefaults(a.agent_defaults ?? {}, b.agent_defaults ?? {})
  )
}

const DEPTH_MIN = 1
const DEPTH_MAX = 8
const PARALLEL_MIN = 1
const PARALLEL_MAX = 64
const DEFAULT_PARALLEL = 20

/** The form until the settings are read. */
const UNREAD: DelegationSettings = {
  enabled: false,
  depth_limit: 1,
  parallel_limit: DEFAULT_PARALLEL,
}

function clamp(n: number, lo: number, hi: number): number {
  if (!Number.isFinite(n)) return lo
  return Math.min(hi, Math.max(lo, Math.trunc(n)))
}

/** A cleared field is the default, not the lowest allowed. */
function clampParallel(n: number): number {
  if (!Number.isFinite(n)) return DEFAULT_PARALLEL
  return clamp(n, PARALLEL_MIN, PARALLEL_MAX)
}

export function DelegationSettingsSection() {
  const t = useTranslations("AcpAgentSettings.multiAgent")
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [enabled, setEnabled] = useState(UNREAD.enabled)
  const [depth, setDepth] = useState(UNREAD.depth_limit)
  const [parallel, setParallel] = useState(UNREAD.parallel_limit)
  const [agentDefaults, setAgentDefaults] = useState<AgentDefaults>({})
  const [loadError, setLoadError] = useState<string | null>(null)
  // Enabled agents whose per-agent sandbox switch withholds the delegation
  // tools (see `withheldByHostTools`). Empty until the agent list loads, and
  // left empty if it fails — this is an explanatory note, never a gate.
  const [withheldAgents, setWithheldAgents] = useState<string[]>([])
  /** What the backend has saved, whole, as opposed to the form's draft. Drives
   * the unsaved-changes dots; `null` until it is known. */
  const [persisted, setPersisted] = useState<DelegationSettings | null>(null)
  /** What the draft was last level with: a field that differs from it is an
   * edit of the user's. */
  const baseRef = useRef(UNREAD)
  /** Whether a broadcast arrived: it is newer than the first read's answer. */
  const heardRef = useRef(false)
  /** The broadcasts that arrived while a save is out; `null` when none is. */
  const heldRef = useRef<DelegationSettings[] | null>(null)
  const [tab, setTab] = useState<DelegationTab>("general")

  /** Take over what the backend has saved. What the user has edited keeps their
   * draft, so it still wins on save; every other field follows, or the next
   * save, which submits the whole record, would write its old value back. */
  const follow = useCallback((next: DelegationSettings) => {
    const base = baseRef.current
    baseRef.current = next
    setPersisted(next)
    setEnabled((draft) => (draft === base.enabled ? next.enabled : draft))
    setDepth((draft) => (draft === base.depth_limit ? next.depth_limit : draft))
    setParallel((draft) =>
      draft === base.parallel_limit ? next.parallel_limit : draft
    )
    setAgentDefaults((draft) =>
      followDefaults(
        draft,
        base.agent_defaults ?? {},
        next.agent_defaults ?? {}
      )
    )
  }, [])

  useEffect(() => {
    let cancelled = false
    void getDelegationSettings()
      .then((s) => {
        if (cancelled) return
        if (!heardRef.current) follow(s)
        setLoadError(null)
      })
      .catch((err: unknown) => {
        if (cancelled) return
        setLoadError(toErrorMessage(err))
      })
      .finally(() => {
        if (cancelled) return
        setLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [follow])

  // The switch above is not the only thing that decides whether an agent gets
  // the tools that start others: the per-agent "the agent handles files and commands
  // itself" switch withholds the delegation tool group too, because delegation
  // routes the same work back through codeg's process. That override is
  // invisible from here, which reads as "I turned multi-agent on and the tools
  // are gone" — so name the agents it applies to.
  //
  // `host_tools_agent_mode` is the backend's RESOLVED verdict, not a re-read of
  // `env`: the knob also resolves from codeg's own process env, and an operator
  // who exported it there would otherwise see no warning while every agent
  // silently lost delegation.
  useEffect(() => {
    let cancelled = false
    void acpListAgents()
      .then((agents) => {
        if (cancelled) return
        setWithheldAgents(
          agents
            .filter((a) => a.enabled && a.host_tools_agent_mode)
            .map((a) => a.name)
        )
      })
      .catch(() => {
        // Nothing to say if we can't tell — leave the note off rather than
        // warning about agents that may well be able to delegate.
        if (!cancelled) setWithheldAgents([])
      })
    return () => {
      cancelled = true
    }
  }, [])

  // Writes made elsewhere: another window's or client's form, the status-bar
  // popover's switch. Held while a save is out, whose answer says which of them
  // came after it.
  useEffect(() => {
    let disposed = false
    let unsubscribe: (() => void) | undefined
    void subscribe<DelegationSettings>(
      DELEGATION_SETTINGS_CHANGED_EVENT,
      (remote) => {
        heardRef.current = true
        if (heldRef.current) heldRef.current.push(remote)
        else follow(remote)
      }
    )
      .then((fn) => {
        if (disposed) fn()
        else unsubscribe = fn
      })
      // Transport not ready is not a reason to break the form; this window just
      // keeps whatever it loaded.
      .catch(() => {})
    return () => {
      disposed = true
      unsubscribe?.()
    }
  }, [follow])

  const save = useCallback(async () => {
    const payload: DelegationSettings = {
      enabled,
      depth_limit: clamp(depth, DEPTH_MIN, DEPTH_MAX),
      parallel_limit: clampParallel(parallel),
      agent_defaults: agentDefaults,
    }
    setDepth(payload.depth_limit)
    setParallel(payload.parallel_limit)
    setSaving(true)
    const held: DelegationSettings[] = []
    heldRef.current = held
    try {
      const applied = await setDelegationSettings(payload)
      // Broadcasts arrive in commit order. With this save's own among them, the
      // last one is what is saved now; without, they are all older, and its own
      // is still to come.
      const own = held.some((remote) => sameSettings(remote, applied))
      // What was submitted is no edit any more: the form takes what the backend
      // made of it.
      baseRef.current = payload
      follow(own ? held[held.length - 1] : applied)
      toast.success(t("saved"))
    } catch (err: unknown) {
      if (held.length > 0) follow(held[held.length - 1])
      toast.error(t("saveFailed"), {
        description: toErrorMessage(err),
      })
    } finally {
      heldRef.current = null
      setSaving(false)
    }
  }, [enabled, depth, parallel, agentDefaults, follow, t])

  const generalDirty =
    persisted !== null &&
    (enabled !== persisted.enabled ||
      clamp(depth, DEPTH_MIN, DEPTH_MAX) !== persisted.depth_limit ||
      clampParallel(parallel) !== persisted.parallel_limit)
  const defaultsDirty =
    persisted !== null &&
    !sameDefaults(agentDefaults, persisted.agent_defaults ?? {})
  const unsavedDot = (
    <span
      role="img"
      className="size-1.5 shrink-0 rounded-full bg-amber-500"
      aria-label={t("unsavedChanges")}
      title={t("unsavedChanges")}
    />
  )

  return (
    <SettingsSection
      icon={Bubbles}
      title={t("title")}
      description={t("description")}
    >
      {loadError && (
        <SettingsError>{t("loadFailed", { detail: loadError })}</SettingsError>
      )}

      <Tabs value={tab} onValueChange={(v) => setTab(v as DelegationTab)}>
        <TabsList>
          <TabsTrigger value="general">
            {t("tabGeneral")}
            {generalDirty ? unsavedDot : null}
          </TabsTrigger>
          <TabsTrigger value="agentDefaults">
            {t("tabAgentDefaults")}
            {defaultsDirty ? unsavedDot : null}
          </TabsTrigger>
        </TabsList>

        {/* The kill switch and the two valves it gates are one decision, so
            they share a card — the greyed-out inputs then read as belonging to
            the switch above them rather than as three unrelated lines. */}
        <TabsContent value="general" className="pt-2">
          <SettingCard>
            <SettingRow
              icon={Power}
              title={t("enable")}
              description={t("enableHint")}
              htmlFor="delegation-enabled"
              control={
                <Switch
                  id="delegation-enabled"
                  checked={enabled}
                  onCheckedChange={setEnabled}
                  disabled={loading}
                />
              }
            />
            {enabled && withheldAgents.length > 0 && (
              // Padded like a `SettingRow` (`px-3`) so the glyph and text line
              // up with the rows it sits between, rather than hanging a notch
              // to their left inside the shared card.
              <p className="flex items-start gap-1.5 px-3 py-2 text-2xs text-amber-700 dark:text-amber-400">
                <AlertTriangle className="mt-0.5 h-3 w-3 shrink-0" />
                <span>
                  {t("withheldByHostTools", {
                    agents: withheldAgents.join(", "),
                  })}
                </span>
              </p>
            )}
            <SettingRow
              icon={Gauge}
              title={t("depthLimit")}
              description={t("depthHint", { min: DEPTH_MIN, max: DEPTH_MAX })}
              htmlFor="delegation-depth"
              control={
                <Input
                  id="delegation-depth"
                  type="number"
                  min={DEPTH_MIN}
                  max={DEPTH_MAX}
                  value={depth}
                  onChange={(e) => setDepth(Number(e.target.value))}
                  disabled={loading || !enabled}
                  className="h-8 w-24 bg-background text-xs"
                />
              }
            />
            <SettingRow
              icon={Layers}
              title={t("parallelLimit")}
              description={t("parallelHint", {
                min: PARALLEL_MIN,
                max: PARALLEL_MAX,
              })}
              htmlFor="delegation-parallel"
              control={
                <Input
                  id="delegation-parallel"
                  type="number"
                  min={PARALLEL_MIN}
                  max={PARALLEL_MAX}
                  value={Number.isNaN(parallel) ? "" : parallel}
                  onChange={(e) => {
                    const raw = e.target.value
                    setParallel(raw === "" ? NaN : Number(raw))
                  }}
                  disabled={loading || !enabled}
                  className="h-8 w-24 bg-background text-xs"
                />
              }
            />
          </SettingCard>
          {/* The assistants @ hands work to are the owner's assistants,
              managed in the sidebar's group of them. */}
          <SettingCard className="mt-3">
            <SettingRow
              icon={Users}
              title={t("assistantsMoved")}
              description={t("assistantsMovedHint")}
              control={
                <Button
                  size="sm"
                  variant="outline"
                  data-assistants-moved
                  onClick={() =>
                    void openPersonalAgentPage("assistants").catch((err) =>
                      toast.error(toErrorMessage(err))
                    )
                  }
                >
                  {t("assistantsMovedOpen")}
                </Button>
              }
            />
          </SettingCard>
        </TabsContent>

        <TabsContent value="agentDefaults" className="pt-2">
          <DelegationAgentDefaultsPanel
            value={agentDefaults}
            onChange={setAgentDefaults}
            disabled={loading || !enabled}
            delegationEnabled={loading ? null : enabled}
            onShowGeneral={() => setTab("general")}
          />
        </TabsContent>
      </Tabs>

      <SettingsSaveBar
        onSave={() => void save()}
        saving={saving}
        disabled={loading}
        label={t("save")}
        savingLabel={t("saving")}
      />
    </SettingsSection>
  )
}
