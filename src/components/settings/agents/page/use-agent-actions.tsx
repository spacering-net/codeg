"use client"

import { useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import {
  ArrowUpToLine,
  BookOpen,
  Pencil,
  RefreshCw,
  Settings2,
  Trash2,
  Wrench,
} from "lucide-react"
import { toast } from "sonner"

import { instanceKind } from "@/components/agents/readiness-row"
import { AgentSignInDialog } from "@/components/agents/sign-in"
import { AddCustomAgentDialog } from "@/components/settings/add-custom-agent-dialog"
import { AgentDiagnosticsDialog } from "@/components/settings/agent-diagnostics-dialog"
import { useAgentFixDialogs } from "@/components/settings/agents/install"
import { OpencodePluginsModal } from "@/components/settings/opencode-plugins-modal"
import type {
  AgentInstanceId,
  KindSources,
  ReadinessFix,
} from "@/lib/agent-contract"
import { acpDeleteCustomAgent } from "@/lib/api"
import { openUrl } from "@/lib/platform"
import { hasSignIn, keyIsOurs, sourceLabelOf } from "@/lib/source-label"
import { customAgentId, type AcpAgentInfo, type AgentType } from "@/lib/types"
import { refreshSources } from "@/stores/sources-store"

import type { UpgradeAll } from "../agent-settings-parts"
import { ChangeKeyDialog } from "../sources/change-key-dialog"
import { firstShutOut } from "../sources/source-view"
import {
  AgentScope,
  ConnectDialog,
  InstallVersionDialog,
  useDialogTarget,
} from "./agent-dialogs"
import type { AgentMenuItem } from "./agent-menu"
import {
  canUpgrade,
  hasNewer,
  isInUse,
  isPackage,
  isUpgrading,
  programAction,
  type AgentRow,
  type AgentRowAction,
} from "./agent-row"
import type { AgentTab } from "./agent-tabs"
import {
  ownCliCopy,
  PACKAGE_ACTION_FIX_KINDS,
  type RunningActionKind,
  type UiFixAction,
} from "./checks"
import { ConfirmDialog } from "./confirm-dialog"
import type { AgentReadinessState } from "./use-agent-readiness"
import type { AgentsState } from "./use-agents"
import type { AgentChecks } from "./use-checks"
import {
  uninstallKind,
  upgradeKind,
  type AgentInstaller,
} from "./use-installer"
import { useUpgrades } from "./use-upgrades"

/** Something asked before it is done. */
type Asked =
  | { type: "uninstall"; agent: AcpAgentInfo }
  | { type: "delete"; agent: AcpAgentInfo }
  | { type: "install_version"; agent: AcpAgentInfo }
  | { type: "install_latest"; agent: AcpAgentInfo; version: string }
  /** The user's own copy, updated by the program it came from. */
  | { type: "own_update"; agent: AcpAgentInfo }

export interface AgentActions {
  /** Does what a row's button says. */
  act: (row: AgentRow, action: AgentRowAction) => void
  enable: (row: AgentRow, enabled: boolean) => void
  /** Carries out a fix readiness offers. */
  fix: (agent: AcpAgentInfo, fix: ReadinessFix) => void
  /** Carries out a fix of one of the checks. */
  fixCheck: (agent: AcpAgentInfo, fix: UiFixAction) => void
  /** Looks at an agent again, from scratch. */
  recheck: (agentType: AgentType) => void
  diagnose: (agentType: AgentType) => void
  addCustomAgent: () => void
  upgradeAll: UpgradeAll | null
  /** The agents whose upgrade was asked for and isn't answered yet. */
  asking: readonly AgentType[]
  /** What an agent's menu holds. */
  menuOf: (row: AgentRow) => AgentMenuItem[]
  dialogs: ReactNode
}

export interface AgentActionsInput {
  agents: AgentsState
  rows: readonly AgentRow[]
  kinds: readonly KindSources[] | null
  readiness: AgentReadinessState
  checks: AgentChecks
  installer: AgentInstaller
  /** An agent's package is being changed, or waits for that. */
  blocked: boolean
  /** Opens an agent's settings, at a part of them. */
  open: (agentType: AgentType, tab?: AgentTab) => void
  /** An agent was deleted. */
  onDeleted: (agentType: AgentType) => void
  /** An agent is on its way into use: turned on, or being installed. */
  onJoining: (agentType: AgentType) => void
}

/** Everything that is done to an agent as a whole, from its row, its menu and
 *  its settings, with the dialogs that belong to it. */
export function useAgentActions({
  agents,
  rows,
  kinds,
  readiness,
  checks,
  installer,
  blocked,
  open,
  onDeleted,
  onJoining,
}: AgentActionsInput): AgentActions {
  const t = useTranslations("AcpAgentSettings")
  const tLabel = useTranslations("Sources.label")
  const [asked, setAsked] = useState<Asked | null>(null)
  const custom = useDialogTarget<{ editId?: string }>()
  const connecting = useDialogTarget<AgentType>()
  const diagnosing = useDialogTarget<AgentType>()
  const signingIn = useDialogTarget<AgentInstanceId>()
  const changingKey = useDialogTarget<AgentInstanceId>()
  const plugins = useDialogTarget<true>()

  // Only of an agent that was looked at: the others are once they are shown.
  const checkAgain = (agentType: AgentType) => {
    if (checks.results[agentType]) void checks.run(agentType, true)
  }
  const recheck = (agentType: AgentType) => {
    void readiness.refresh(agentType)
    checkAgain(agentType)
  }

  const { upgrade, asking } = useUpgrades({
    agents,
    snapshots: readiness.snapshots,
    onEnded: checkAgain,
  })

  // Packages are changed one at a time. The buttons for it look the same all
  // through that, so it is said when one is pressed.
  const taken = () => {
    if (blocked) toast.info(t("toasts.packageBusy"))
    return blocked
  }
  const change = (
    agent: AcpAgentInfo,
    kind: RunningActionKind,
    version?: string
  ) => {
    if (!taken()) void installer.run(agent, kind, version)
  }

  const fixDialogs = useAgentFixDialogs({
    onSnapshot: (snapshot) => {
      readiness.receive(snapshot)
      if (snapshot.install.type !== "installing") {
        checkAgain(instanceKind(snapshot.instance))
      }
    },
  })

  const install = (agent: AcpAgentInfo) => {
    const { agent_type: agentType } = agent
    if (isPackage(agent) && taken()) return
    onJoining(agentType)
    if (agent.distribution_type !== "uvx") {
      fixDialogs.handle(agentType, "install")
      return
    }
    // There is no plan of it to show first: what it prints, and what it
    // needs, is there.
    open(agentType, "version")
    change(agent, "install_npx")
  }

  const enable = ({ agent }: AgentRow, enabled: boolean) => {
    const { agent_type: agentType } = agent
    if (enabled) onJoining(agentType)
    void agents
      .save(agents.setEnabled(agentType, enabled))
      .then(() => readiness.refresh(agentType))
  }

  const fix = (agent: AcpAgentInfo, wanted: ReadinessFix) => {
    const { agent_type: agentType } = agent
    if (wanted === "install") return install(agent)
    if (fixDialogs.handle(agentType, wanted)) return
    switch (wanted) {
      case "unknown":
        return
      case "sign_in":
        return signingIn.show(agentType)
      case "update_mine":
        // Its own copy is the user's to update: the command for it is there.
        return diagnosing.show(agentType)
      case "enable": {
        const row = rows.find((one) => one.agent.agent_type === agentType)
        if (row) enable(row, true)
        return
      }
      default:
        void readiness
          .apply(agentType, wanted)
          .then(() => checkAgain(agentType))
    }
  }

  /** Gets a program that starts, the way its readiness says: more than an
   *  install where another copy was chosen, or what it runs on is missing. */
  const getProgram = ({ agent, readiness: found }: AgentRow) => {
    switch (found?.fix) {
      case "install_runtime":
        // Where to get it is said there, if Codeg can't install it.
        open(agent.agent_type, "version")
        return fix(agent, found.fix)
      case "use_managed":
      case "choose_binary":
        return fix(agent, found.fix)
      default:
        return install(agent)
    }
  }

  /** Lets the agent back in to one of its connections. */
  const letIn = (agentType: AgentType) => {
    const sources = kinds?.find(({ kind }) => kind === agentType)
    if (!sources) return signingIn.show(agentType)
    const source = firstShutOut(sources)
    if (source && hasSignIn(source)) signingIn.show(source.id)
    else if (source && keyIsOurs(source)) changingKey.show(source.id)
    else open(agentType, "sources")
  }

  const guide = (agent: AcpAgentInfo) => {
    if (agent.install_url) void openUrl(agent.install_url)
    else open(agent.agent_type, "version")
  }

  // It waits for the others by itself, not for what this page does to the
  // same agent.
  const upgradePackage = (agent: AcpAgentInfo) => {
    if (installer.running?.agentType !== agent.agent_type) upgrade([agent])
    else taken()
  }

  const update = ({ agent, readiness: found }: AgentRow) => {
    if (agent.distribution_type === "system") {
      return agent.supports_self_update
        ? setAsked({ type: "own_update", agent })
        : guide(agent)
    }
    if (isPackage(agent)) return upgradePackage(agent)
    if (found?.fix === "use_managed") return fix(agent, "use_managed")
    if (ownCliCopy(found)) return diagnosing.show(agent.agent_type)
    change(agent, upgradeKind(agent))
  }

  const upgradable = rows.filter(canUpgrade)
  const upgrading = rows.filter(isUpgrading)
  const upgradeAll: UpgradeAll | null =
    upgradable.length > 0
      ? {
          count: upgradable.length,
          start: () =>
            upgrade(
              upgradable.map(({ agent }) => agent),
              // They keep their link: it leads to the command that updates
              // them.
              rows
                .filter((row) => hasNewer(row) && !isPackage(row.agent))
                .map(({ agent }) => agent.name)
            ),
        }
      : upgrading.length > 0
        ? { count: upgrading.length, start: null }
        : null

  const act = (row: AgentRow, action: AgentRowAction) => {
    const { agent, program } = row
    const { agent_type: agentType } = agent
    switch (action) {
      case "install":
        return getProgram(row)
      case "install_guide":
        return guide(agent)
      case "cancel_install":
        return readiness.cancelInstall(agentType)
      case "update":
        return update(row)
      case "connect":
        return connecting.show(agentType)
      case "sign_in":
      case "change_key":
        return letIn(agentType)
      case "retry":
        if (program?.type === "broken" && program.why === "install_failed") {
          return getProgram(row)
        }
        // What is wrong with it, and what helps, is there.
        open(agentType, "version")
        return recheck(agentType)
    }
  }

  const fixCheck = (agent: AcpAgentInfo, wanted: UiFixAction) => {
    const { kind } = wanted
    if (
      isPackage(agent) &&
      (kind === "upgrade_npx" || kind === "upgrade_binary")
    ) {
      return upgradePackage(agent)
    }
    // Before it is asked about: nothing would come of the answer.
    if (PACKAGE_ACTION_FIX_KINDS.includes(kind) && taken()) return
    switch (wanted.kind) {
      case "open_url":
        return void openUrl(wanted.payload)
      case "uninstall_binary":
      case "uninstall_npx":
        return setAsked({ type: "uninstall", agent })
      case "custom_install":
        return setAsked({ type: "install_version", agent })
      case "upgrade_latest":
        return setAsked({
          type: "install_latest",
          agent,
          version: wanted.payload,
        })
      case "upgrade_system":
        return setAsked({ type: "own_update", agent })
      case "manage_opencode_plugins":
        return plugins.show(true)
      case "retry_connection":
      case "open_agents_settings":
        return void checks.run(agent.agent_type)
      default:
        if (
          wanted.kind === "install_npx" ||
          wanted.kind === "download_binary"
        ) {
          onJoining(agent.agent_type)
        }
        change(agent, wanted.kind)
    }
  }

  const used = rows.filter(isInUse).map((row) => row.agent.agent_type)

  const menuOf = (row: AgentRow): AgentMenuItem[] => {
    const { agent, program } = row
    const { agent_type: agentType } = agent
    const there = program?.type !== "not_installed"
    const customId = customAgentId(agentType)
    const changing = blocked || program?.type === "installing"
    const items: AgentMenuItem[] = [
      {
        id: "settings",
        label: t("menu.settings"),
        icon: Settings2,
        onSelect: () => open(agentType),
      },
      {
        id: "recheck",
        label: t("menu.recheck"),
        icon: RefreshCw,
        disabled: row.busy,
        onSelect: () => recheck(agentType),
      },
    ]
    // Nobody can tell whether there is a newer one: its own updater can't
    // look for one without installing it.
    if (
      there &&
      agent.distribution_type === "system" &&
      agent.supports_self_update
    ) {
      items.push({
        id: "own_update",
        label: t("menu.ownUpdate"),
        icon: Wrench,
        disabled: changing,
        onSelect: () => update(row),
      })
    }
    if (used.indexOf(agentType) > 0) {
      items.push({
        id: "to_front",
        label: t("menu.toFront"),
        icon: ArrowUpToLine,
        onSelect: () =>
          void agents.setOrder([
            agentType,
            ...used.filter((other) => other !== agentType),
          ]),
      })
    }
    // Unless it is the row's button.
    if (agent.install_url && programAction(row) !== "install_guide") {
      items.push({
        id: "install_guide",
        label: t("actions.installGuide"),
        icon: BookOpen,
        onSelect: () => guide(agent),
      })
    }
    if (customId) {
      items.push(
        {
          id: "edit",
          label: t("customAgentEdit"),
          icon: Pencil,
          onSelect: () => custom.show({ editId: customId }),
        },
        {
          id: "delete",
          label: t("customAgentRemove"),
          icon: Trash2,
          destructive: true,
          apart: true,
          disabled: changing,
          onSelect: () => setAsked({ type: "delete", agent }),
        }
      )
    } else if (
      there &&
      agent.installed_version &&
      uninstallKind(agent) &&
      !ownCliCopy(row.readiness)
    ) {
      items.push({
        id: "uninstall",
        label: t("actions.uninstall"),
        icon: Trash2,
        destructive: true,
        apart: true,
        disabled: changing,
        onSelect: () => setAsked({ type: "uninstall", agent }),
      })
    }
    return items
  }

  const close = () => setAsked(null)
  const dialogs = (
    <>
      {fixDialogs.dialogs}
      {asked ? (
        <Question
          asked={asked}
          onChange={change}
          onClose={close}
          onOwnUpdate={(agent) => {
            // What it prints is there.
            open(agent.agent_type, "version")
            change(agent, "upgrade_system")
          }}
          onDelete={async (agent) => {
            const id = customAgentId(agent.agent_type)
            if (!id) return
            await acpDeleteCustomAgent(id, false)
            toast.success(t("customAgentRemoved", { name: agent.name }))
            onDeleted(agent.agent_type)
            await agents.refresh()
          }}
        />
      ) : null}
      {custom.value ? (
        <AddCustomAgentDialog
          key={`custom-${custom.shown}`}
          open={custom.open}
          onOpenChange={custom.onOpenChange}
          onAdded={() => void agents.refresh()}
          editRegistryId={custom.value.editId}
        />
      ) : null}
      {connecting.value ? (
        <AgentScope
          key={`connect-${connecting.shown}`}
          agents={agents}
          agentType={connecting.value}
        >
          <ConnectDialog kind={connecting.value} />
        </AgentScope>
      ) : null}
      {diagnosing.value ? (
        <AgentDiagnosticsDialog
          open={diagnosing.open}
          onOpenChange={diagnosing.onOpenChange}
          agentType={diagnosing.value}
          instance={diagnosing.value}
        />
      ) : null}
      {signingIn.value ? (
        <AgentSignInDialog
          instance={signingIn.value}
          name={
            signingIn.value === instanceKind(signingIn.value)
              ? undefined
              : sourceLabelOf(kinds, signingIn.value, tLabel)
          }
          open={signingIn.open}
          onOpenChange={signingIn.onOpenChange}
          onSucceeded={() => {
            if (signingIn.value) void readiness.refresh(signingIn.value)
          }}
        />
      ) : null}
      {changingKey.value ? (
        <ChangeKeyDialog
          id={changingKey.value}
          open={changingKey.open}
          onOpenChange={changingKey.onOpenChange}
          onSaved={() => {
            const id = changingKey.value
            if (!id) return
            void readiness
              .refresh(id)
              .then(() => refreshSources(instanceKind(id)))
          }}
        />
      ) : null}
      {plugins.value ? (
        <OpencodePluginsModal
          open={plugins.open}
          onOpenChange={plugins.onOpenChange}
          onCompleted={() => {
            void agents.refresh()
            checkAgain("open_code")
          }}
        />
      ) : null}
    </>
  )

  return {
    act,
    enable,
    fix,
    fixCheck,
    recheck,
    diagnose: diagnosing.show,
    addCustomAgent: () => custom.show({}),
    upgradeAll,
    asking,
    menuOf,
    dialogs,
  }
}

function Question({
  asked,
  onChange,
  onDelete,
  onOwnUpdate,
  onClose,
}: {
  asked: Asked
  onChange: (
    agent: AcpAgentInfo,
    kind: RunningActionKind,
    version?: string
  ) => void
  onOwnUpdate: (agent: AcpAgentInfo) => void
  onDelete: (agent: AcpAgentInfo) => Promise<void>
  onClose: () => void
}) {
  const t = useTranslations("AcpAgentSettings")
  const { agent } = asked
  const { name } = agent
  switch (asked.type) {
    case "delete":
      return (
        <ConfirmDialog
          title={t("customAgentRemove")}
          description={t("customAgentRemoveConfirm", { name })}
          confirm={t("customAgentRemove")}
          destructive
          onConfirm={() => onDelete(agent)}
          onClose={onClose}
        />
      )
    case "uninstall":
      return (
        <ConfirmDialog
          title={t("dialogs.confirmUninstall", { name })}
          description={t("dialogs.confirmUninstallDescription")}
          confirm={t("actions.confirmUninstall")}
          destructive
          onConfirm={() => {
            const kind = uninstallKind(agent)
            if (kind) onChange(agent, kind)
          }}
          onClose={onClose}
        />
      )
    case "own_update":
      return (
        <ConfirmDialog
          title={t("dialogs.ownUpdateTitle", { name })}
          description={t("dialogs.ownUpdateDescription", { name })}
          confirm={t("list.action.update")}
          onConfirm={() => onOwnUpdate(agent)}
          onClose={onClose}
        />
      )
    case "install_version":
      return (
        <InstallVersionDialog
          agent={agent}
          onInstall={(version) => onChange(agent, "custom_install", version)}
          onClose={onClose}
        />
      )
    case "install_latest":
      return (
        <ConfirmDialog
          title={t("dialogs.confirmUpgradeToLatest", {
            name,
            version: asked.version,
          })}
          description={t("dialogs.confirmUpgradeToLatestDescription", {
            name,
            recommendedVersion: agent.registry_version ?? "",
          })}
          confirm={t("actions.upgrade")}
          onConfirm={() => onChange(agent, "upgrade_latest", asked.version)}
          onClose={onClose}
        />
      )
  }
}
