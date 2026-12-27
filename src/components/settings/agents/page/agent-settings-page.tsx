"use client"

import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react"
import { useSearchParams } from "next/navigation"
import { useTranslations } from "next-intl"
import { CircleArrowUp, Loader2, Plus, RefreshCw, Sparkles } from "lucide-react"
import { toast } from "sonner"

import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { acpFetchAgentLatestRelease } from "@/lib/api"
import { openWelcomePage } from "@/lib/api/onboarding"
import { toErrorMessage } from "@/lib/app-error"
import { sourceLabel } from "@/lib/source-label"
import type { AgentLatestRelease, AgentType } from "@/lib/types"
import { refreshSources, useSources } from "@/stores/sources-store"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"

import { renderAgentSettingsLayout } from "../agent-settings-layout"
import {
  AgentSettingsLayout,
  type AgentSettingsParts,
  type UpgradeAll,
} from "../agent-settings-parts"
import { AgentDetail } from "./agent-detail"
import { AgentScope } from "./agent-dialogs"
import { AgentList } from "./agent-list"
import {
  agentState,
  groupRows,
  installedVersion,
  isChanging,
  newerVersion,
  rowConnection,
  type AgentRow,
} from "./agent-row"
import { firstTabFor, type AgentTab } from "./agent-tabs"
import { AgentVersionPanel } from "./agent-version-panel"
import { setAcpTranslator, type AcpTranslator } from "./common"
import { ConfirmDialog } from "./confirm-dialog"
import { discardTexts, useUnsavedText } from "./text-drafts"
import { useAgentActions } from "./use-agent-actions"
import { useAgentReadiness } from "./use-agent-readiness"
import { useAgents } from "./use-agents"
import { useAgentChecks } from "./use-checks"
import { useInstallLogs } from "./use-install-logs"
import { upgradeKind, useInstaller } from "./use-installer"
import { canCheckLatestRelease } from "./versions"

export interface AcpAgentSettingsProps {
  /** The agent whose settings are open. Given (`null` for none), the page
   *  leaves that to its owner: it doesn't follow the address, and asks for
   *  another one with `onSelectAgent`. Left out, it keeps it itself. */
  selectedAgentType?: AgentType | null
  onSelectAgent?: (agentType: AgentType | null) => void
  /** The source whose details are open in them, kept by the same owner. */
  selectedSource?: AgentInstanceId | null
  onSelectSource?: (id: AgentInstanceId | null) => void
  /** Lays the page's parts out: by default the list, with the settings in a
   *  drawer over it. */
  renderLayout?: (parts: AgentSettingsParts) => ReactNode
}

/** Which settings are open, and where in them. */
interface View {
  agentType: AgentType | null
  /** `null`: a link opened them, which says nothing of a part. */
  tab: AgentTab | null
  source: AgentInstanceId | null
}

const viewOf = (agentType: AgentType | null): View => ({
  agentType,
  tab: null,
  source: null,
})

/** Takes a link's parameters out of the address, so that the same link works
 *  again. */
function dropLinkFromAddress() {
  const url = new URL(window.location.href)
  url.searchParams.delete("agent")
  url.searchParams.delete("source")
  window.history.replaceState(window.history.state, "", url)
}

/**
 * Settings → Agents: every agent, its version and what it runs on, and the
 * settings of the one that is open. This holds the state; `renderLayout`
 * says where its parts go.
 */
export function AcpAgentSettings({
  selectedAgentType,
  onSelectAgent,
  selectedSource = null,
  onSelectSource,
  renderLayout = renderAgentSettingsLayout,
}: AcpAgentSettingsProps = {}) {
  const t = useTranslations("AcpAgentSettings")
  const tLabel = useTranslations("Sources.label")
  // The module-level helpers behind `acpText` run while this renders, so they
  // need the translator before an effect could hand it to them.
  const translate = t as unknown as AcpTranslator
  setAcpTranslator((key, values) => translate(key, values))

  const agents = useAgents()
  const readiness = useAgentReadiness()
  const { kinds } = useSources()
  const usage = useUsageLimitsStore((state) => state.snapshot)
  useEffect(() => useUsageLimitsStore.getState().watch(), [])

  const { update, setOrder } = agents
  const checks = useAgentChecks(update)
  const { run: runChecks } = checks
  const { refresh: refreshReadiness, snapshots, loaded } = readiness
  const { logs, follow } = useInstallLogs()
  const installer = useInstaller({
    follow,
    update,
    onDone: useCallback(
      async (agentType: AgentType) => {
        await Promise.all([
          runChecks(agentType, true),
          refreshReadiness(agentType),
        ])
      },
      [refreshReadiness, runChecks]
    ),
  })
  const { running } = installer
  const blocked =
    running !== null ||
    agents.agents.some((agent) => isChanging(agent, snapshots))

  const rows = useMemo(
    () =>
      agents.agents.map((agent): AgentRow => {
        const { agent_type: agentType, enabled } = agent
        const found =
          snapshots.find(({ instance }) => instance === agentType) ?? null
        const sources = kinds?.find(({ kind }) => kind === agentType) ?? null
        const changing = running?.agentType === agentType ? running.kind : null
        return {
          ...agentState({
            enabled,
            readiness: found,
            loaded,
            sources,
            usage,
            changing,
          }),
          agent,
          enabled,
          readiness: found,
          connection: rowConnection(sources, usage, (source) =>
            sourceLabel(source, agent.name, tLabel)
          ),
          version: installedVersion(agent, found),
          newer: newerVersion(agent, found),
          busy: Boolean(
            readiness.busy[agentType] || readiness.refreshing[agentType]
          ),
          queued: found?.install.type === "queued",
        }
      }),
    [
      agents.agents,
      kinds,
      loaded,
      readiness.busy,
      readiness.refreshing,
      running,
      snapshots,
      tLabel,
      usage,
    ]
  )

  // An agent that comes into use goes behind the others in use.
  const used = groupRows(rows).used.map((row) => row.agent.agent_type)
  const joining = useRef(new Set<AgentType>())
  const usedKey = used.join("\n")
  useEffect(() => {
    const inUse = usedKey === "" ? [] : usedKey.split("\n")
    const came = inUse.filter((type) => joining.current.has(type))
    if (came.length === 0) return
    for (const type of came) joining.current.delete(type)
    void setOrder([...inUse.filter((type) => !came.includes(type)), ...came])
  }, [setOrder, usedKey])

  const controlled = selectedAgentType !== undefined
  const [view, setView] = useState<View>(() => viewOf(null))
  const selected = controlled ? selectedAgentType : view.agentType
  const at = view.agentType === selected ? view : viewOf(selected)
  const row = rows.find(({ agent }) => agent.agent_type === selected) ?? null
  // The drawer still shows it while it closes.
  const [lastShown, setLastShown] = useState<AgentType | null>(null)
  if (row && lastShown !== row.agent.agent_type) {
    setLastShown(row.agent.agent_type)
  }
  const shown =
    row ?? rows.find(({ agent }) => agent.agent_type === lastShown) ?? null

  const unsaved = useUnsavedText(selected)
  const [leaving, setLeaving] = useState<View | null>(null)
  const show = (to: View) => {
    setView(to)
    if (controlled && to.agentType !== selected) onSelectAgent?.(to.agentType)
  }
  const go = (to: View) => {
    if (unsaved && to.agentType !== selected) setLeaving(to)
    else show(to)
  }
  // What it shows stays as it is while it closes.
  const close = () => go({ ...at, agentType: null })
  const showTab = (tab: AgentTab) => {
    show({ ...at, tab })
    // The owner's level of one source is part of the connections.
    if (controlled && selectedSource !== null) onSelectSource?.(null)
  }
  const open = (agentType: AgentType, tab?: AgentTab) => {
    if (agentType === selected) {
      if (tab) showTab(tab)
      return
    }
    const to = rows.find((one) => one.agent.agent_type === agentType)
    const first = to ? firstTabFor(to) : null
    go({ ...viewOf(agentType), tab: tab ?? first ?? "version" })
  }

  const actions = useAgentActions({
    agents,
    rows,
    kinds,
    readiness,
    checks,
    installer,
    blocked,
    open,
    onDeleted: (agentType) => {
      discardTexts(agentType)
      if (agentType === selected) show(viewOf(null))
    },
    onJoining: (agentType) => {
      if (!used.includes(agentType)) joining.current.add(agentType)
    },
  })

  // A link opens its agent, and its source in it, once.
  const params = useSearchParams()
  const linked = controlled ? null : params.get("agent")
  const linkedSource = params.get("source")
  const read = agents.agents.length > 0
  useEffect(() => {
    if (!linked || !read) return
    if (agents.agents.some(({ agent_type: type }) => type === linked)) {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- applies the address once, and then takes it out of it
      go({
        ...viewOf(linked),
        // A source is among the connections, whatever else there is to do.
        ...(linkedSource ? { tab: "sources", source: linkedSource } : {}),
      })
    }
    dropLinkFromAddress()
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once for each link, whatever else changes
  }, [linked, linkedSource, read])

  // Its checks run when an agent is first shown, and again once an install
  // of it is over, whoever started that.
  const openType = row?.agent.agent_type ?? null
  const install = row?.readiness?.install.type ?? null
  const looked = useRef(new Set<AgentType>())
  const lastInstall = useRef<{
    type: AgentType | null
    install: string | null
  }>({ type: null, install: null })
  useEffect(() => {
    if (!openType) return
    const last = lastInstall.current
    lastInstall.current = { type: openType, install }
    const over =
      last.type === openType &&
      last.install === "installing" &&
      install !== "installing"
    if (looked.current.has(openType) && !over) return
    looked.current.add(openType)
    void runChecks(openType, over)
  }, [install, openType, runChecks])

  // The newest release, reviewed or not, asked for on each visit.
  const lookup = row && canCheckLatestRelease(row.agent) ? openType : null
  const [latest, setLatest] = useState<{
    agentType: AgentType
    release: AgentLatestRelease | null
  } | null>(null)
  useEffect(() => {
    if (!lookup) return
    let current = true
    acpFetchAgentLatestRelease(lookup).then(
      (release) => {
        if (current) setLatest({ agentType: lookup, release })
      },
      (err) => console.warn("[Settings] latest release lookup failed:", err)
    )
    return () => {
      current = false
    }
  }, [lookup])

  const anyUnsaved = useUnsavedText()
  useEffect(() => {
    if (!anyUnsaved) return
    const ask = (event: BeforeUnloadEvent) => event.preventDefault()
    window.addEventListener("beforeunload", ask)
    return () => window.removeEventListener("beforeunload", ask)
  }, [anyUnsaved])

  const [rechecking, setRechecking] = useState(false)
  const recheckAll = () => {
    setRechecking(true)
    void Promise.all([
      refreshReadiness(),
      refreshSources(),
      openType ? runChecks(openType, true) : null,
    ]).finally(() => setRechecking(false))
  }

  const detail = shown ? (
    <AgentScope
      key={shown.agent.agent_type}
      agents={agents}
      agentType={shown.agent.agent_type}
    >
      <AgentDetail
        row={shown}
        tab={controlled && selectedSource !== null ? "sources" : at.tab}
        onTab={showTab}
        source={controlled ? selectedSource : at.source}
        onSource={
          controlled
            ? (id) => onSelectSource?.(id)
            : (source) => show({ ...at, source })
        }
        version={
          <AgentVersionPanel
            row={shown}
            checks={checks.results[shown.agent.agent_type]}
            checking={Boolean(checks.running[shown.agent.agent_type])}
            latest={
              latest?.agentType === shown.agent.agent_type
                ? latest.release
                : null
            }
            fixing={readiness.busy[shown.agent.agent_type] ?? null}
            fixError={readiness.errors[shown.agent.agent_type] ?? null}
            doing={
              running?.agentType === shown.agent.agent_type
                ? running.kind
                : actions.asking.includes(shown.agent.agent_type)
                  ? upgradeKind(shown.agent)
                  : null
            }
            log={logs[shown.agent.agent_type] ?? []}
            onEnable={(enabled) => actions.enable(shown, enabled)}
            onAct={(action) => actions.act(shown, action)}
            onFix={(fix) => actions.fix(shown.agent, fix)}
            onCheckFix={(fix) => actions.fixCheck(shown.agent, fix)}
            onRecheck={() => actions.recheck(shown.agent.agent_type)}
            onDiagnose={() => actions.diagnose(shown.agent.agent_type)}
          />
        }
      />
    </AgentScope>
  ) : null

  return (
    <AgentSettingsLayout
      render={renderLayout}
      parts={{
        loading: agents.loading,
        error: agents.error ? (
          <SettingsError>{agents.error}</SettingsError>
        ) : null,
        agents: agents.agents.map(({ agent_type: agentType, name }) => ({
          agentType,
          name,
        })),
        toolbar: (
          <Toolbar
            rechecking={rechecking}
            upgradeAll={actions.upgradeAll}
            onRecheckAll={recheckAll}
            onAddCustomAgent={actions.addCustomAgent}
          />
        ),
        recheckAll,
        rechecking,
        upgradeAll: actions.upgradeAll,
        addCustomAgent: actions.addCustomAgent,
        list:
          rows.length > 0 ? (
            <AgentList
              rows={rows}
              selected={selected}
              menuOf={actions.menuOf}
              onOpen={(agentType, tab) => {
                if (agentType === selected && !tab) close()
                else open(agentType, tab)
              }}
              onAct={actions.act}
              onEnable={actions.enable}
              onOrder={(order) => void setOrder(order)}
            />
          ) : agents.error ? null : (
            <p className="py-10 text-center text-sm text-muted-foreground">
              {t("emptyNoAgent")}
            </p>
          ),
        selected,
        select: (agentType) => {
          if (agentType === null) close()
          else open(agentType)
        },
        detail: shown
          ? {
              agentType: shown.agent.agent_type,
              name: shown.agent.name,
              content: detail,
            }
          : null,
        dialogs: (
          <>
            {actions.dialogs}
            {leaving ? (
              <ConfirmDialog
                title={t("leave.title")}
                description={t("leave.description")}
                confirm={t("leave.discard")}
                cancel={t("leave.stay")}
                destructive
                onConfirm={() => {
                  if (selected) discardTexts(selected)
                  show(leaving)
                }}
                onClose={() => setLeaving(null)}
              />
            ) : null}
          </>
        ),
      }}
    />
  )
}

/** The page's title and its buttons, which keep only their icons where there
 *  is no room for their names. */
function Toolbar({
  rechecking,
  upgradeAll,
  onRecheckAll,
  onAddCustomAgent,
}: {
  rechecking: boolean
  upgradeAll: UpgradeAll | null
  onRecheckAll: () => void
  onAddCustomAgent: () => void
}) {
  const t = useTranslations("AcpAgentSettings")
  const label = (text: string) => (
    <span className="@max-2xl:sr-only">{text}</span>
  )
  return (
    <div className="flex items-center gap-3">
      <div className="min-w-0 flex-1 space-y-0.5">
        <h1 className="text-sm font-semibold">{t("title")}</h1>
        <p className="truncate text-xs text-muted-foreground">
          {t("list.hint")}
        </p>
      </div>
      <div className="flex shrink-0 items-center gap-1.5">
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          title={t("list.recheckAll")}
          aria-label={t("list.recheckAll")}
          disabled={rechecking}
          onClick={onRecheckAll}
        >
          {rechecking ? (
            <Loader2 className="animate-spin" aria-hidden />
          ) : (
            <RefreshCw aria-hidden />
          )}
        </Button>
        {upgradeAll ? (
          <Button
            type="button"
            variant="outline"
            size="sm"
            title={t(
              upgradeAll.start ? "list.upgradeAllOf" : "list.upgradingAllOf",
              { count: upgradeAll.count }
            )}
            disabled={!upgradeAll.start}
            onClick={upgradeAll.start ?? undefined}
          >
            {upgradeAll.start ? (
              <CircleArrowUp aria-hidden />
            ) : (
              <Loader2 className="animate-spin" aria-hidden />
            )}
            {label(
              t(upgradeAll.start ? "list.upgradeAll" : "list.upgradingAll")
            )}
            <span className="tabular-nums">{upgradeAll.count}</span>
          </Button>
        ) : null}
        <Button
          type="button"
          variant="outline"
          size="sm"
          title={t("setUpAgents")}
          onClick={() => {
            openWelcomePage({ section: "agents" }).catch((err) =>
              toast.error(toErrorMessage(err))
            )
          }}
        >
          <Sparkles aria-hidden />
          {label(t("setUpAgents"))}
        </Button>
        <Button
          type="button"
          variant="outline"
          size="sm"
          title={t("addCustomAgent")}
          onClick={onAddCustomAgent}
        >
          <Plus aria-hidden />
          {label(t("addCustomAgent"))}
        </Button>
      </div>
    </div>
  )
}
