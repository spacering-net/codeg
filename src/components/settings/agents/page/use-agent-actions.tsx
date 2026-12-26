"use client"

import { useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import {
  ArrowUpToLine,
  BookOpen,
  Download,
  MessageSquarePlus,
  Pencil,
  RefreshCw,
  Settings2,
  Trash2,
  Wrench,
} from "lucide-react"
import { toast } from "sonner"

import { instanceKind } from "@/components/agents/readiness-row"
import { AgentSignInDialog } from "@/components/agents/sign-in"
import { SourceIcon } from "@/components/agents/source-picker"
import { AddCustomAgentDialog } from "@/components/settings/add-custom-agent-dialog"
import { AgentDiagnosticsDialog } from "@/components/settings/agent-diagnostics-dialog"
import { useAgentFixDialogs } from "@/components/settings/agents/install"
import { OpencodePluginsModal } from "@/components/settings/opencode-plugins-modal"
import type {
  AgentInstanceId,
  KindSources,
  ReadinessFix,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import { acpDeleteCustomAgent } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { openNewConversation } from "@/lib/new-conversation-open"
import { openUrl } from "@/lib/platform"
import { sourceLabelOf } from "@/lib/source-label"
import { customAgentId, type AcpAgentInfo, type AgentType } from "@/lib/types"

import { hasSignIn } from "../sources/source-view"
import {
  AgentScope,
  ConnectDialog,
  InstallVersionDialog,
  useDialogTarget,
} from "./agent-dialogs"
import type { AgentMenuItem } from "./agent-menu"
import { isInUse, type AgentRow, type AgentRowAction } from "./agent-row"
import type { AgentTab } from "./agent-tabs"
import { ownCliCopy, type UiFixAction } from "./checks"
import { ConfirmDialog } from "./confirm-dialog"
import type { AgentReadinessState } from "./use-agent-readiness"
import type { AgentsState } from "./use-agents"
import type { AgentChecks } from "./use-checks"
import {
  uninstallKind,
  upgradeKind,
  type AgentInstaller,
} from "./use-installer"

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
  /** Opens an agent's settings, at a part of them. */
  open: (
    agentType: AgentType,
    at?: { tab?: AgentTab; status?: boolean }
  ) => void
  /** An agent was deleted. */
  onDeleted: (agentType: AgentType) => void
  /** An agent is on its way into use: turned on, or being installed. */
  onJoining: (agentType: AgentType) => void
}

/** Everything that is done to an agent as a whole, from its row, its menu and
 *  the header of its settings, with the dialogs that belong to it. */
export function useAgentActions({
  agents,
  rows,
  kinds,
  readiness,
  checks,
  installer,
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
  const plugins = useDialogTarget<true>()

  const snapshotOf = (id: AgentInstanceId): ReadinessSnapshot | null =>
    readiness.snapshots.find(({ instance }) => instance === id) ?? null
  // Only of an agent that was looked at: the others are once they are shown.
  const checkAgain = (agentType: AgentType) => {
    if (checks.results[agentType]) void checks.run(agentType, true)
  }
  const recheck = (agentType: AgentType) => {
    void readiness.refresh(agentType)
    checkAgain(agentType)
  }

  const fixDialogs = useAgentFixDialogs({
    onSnapshot: (snapshot) => {
      readiness.receive(snapshot)
      if (snapshot.install.type !== "installing") {
        checkAgain(instanceKind(snapshot.instance))
      }
    },
  })

  const install = (agentType: AgentType) => {
    onJoining(agentType)
    fixDialogs.handle(agentType, "install")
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
    if (wanted === "install") return install(agentType)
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

  const signIn = ({ agent }: AgentRow) => {
    const { agent_type: agentType } = agent
    const sources = kinds?.find(({ kind }) => kind === agentType)?.sources
    if (!sources) return signingIn.show(agentType)
    const signedOut = sources.find(
      (source) =>
        source.enabled &&
        hasSignIn(source) &&
        snapshotOf(source.id)?.auth === "signed_out"
    )
    if (signedOut) signingIn.show(signedOut.id)
    // What is missing isn't a sign-in: its connections say what is.
    else open(agentType, { tab: "sources" })
  }

  const guide = (agent: AcpAgentInfo) => {
    if (agent.install_url) void openUrl(agent.install_url)
    else open(agent.agent_type, { status: true })
  }

  const update = ({ agent, readiness: found }: AgentRow) => {
    if (agent.distribution_type === "system") {
      return agent.supports_self_update
        ? setAsked({ type: "own_update", agent })
        : guide(agent)
    }
    if (agent.distribution_type !== "native") {
      return void installer.run(agent, upgradeKind(agent))
    }
    if (found?.fix === "use_managed") return fix(agent, "use_managed")
    if (ownCliCopy(found)) return diagnosing.show(agent.agent_type)
    void installer.run(agent, upgradeKind(agent))
  }

  const act = (row: AgentRow, action: AgentRowAction) => {
    const { agent, state } = row
    const { agent_type: agentType } = agent
    switch (action) {
      case "install":
        if (state.type === "broken") return fix(agent, "install_runtime")
        return install(agentType)
      case "install_guide":
        return guide(agent)
      case "cancel_install":
        return readiness.cancelInstall(agentType)
      case "update":
        return update(row)
      case "connect":
        return connecting.show(agentType)
      case "sign_in":
        return signIn(row)
      case "retry":
        if (state.type === "broken" && state.why === "install_failed") {
          return install(agentType)
        }
        // What is wrong with it, and what helps, is there.
        open(agentType, { status: true })
        return recheck(agentType)
    }
  }

  const fixCheck = (agent: AcpAgentInfo, wanted: UiFixAction) => {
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
        void installer.run(agent, wanted.kind)
    }
  }

  const used = rows
    .filter((row) => isInUse(row.enabled, row.state))
    .map((row) => row.agent.agent_type)

  const menuOf = (row: AgentRow): AgentMenuItem[] => {
    const { agent, newer, state } = row
    const { agent_type: agentType } = agent
    const there = state.type !== "not_installed"
    const customId = customAgentId(agentType)
    const changing = installer.running !== null || state.type === "installing"
    const items: AgentMenuItem[] = []
    if (row.enabled && there) {
      items.push({
        id: "new_conversation",
        label: t("menu.newConversation"),
        icon: MessageSquarePlus,
        onSelect: () => {
          openNewConversation(agentType).catch((err: unknown) =>
            toast.error(toErrorMessage(err))
          )
        },
      })
    }
    items.push({
      id: "settings",
      label: t("menu.settings"),
      icon: Settings2,
      onSelect: () => open(agentType),
    })
    if (there) {
      items.push(
        {
          id: "sources",
          label: t("menu.sources"),
          icon: SourceIcon,
          onSelect: () => open(agentType, { tab: "sources" }),
        },
        {
          id: "recheck",
          label: t("menu.recheck"),
          icon: RefreshCw,
          disabled: row.busy,
          onSelect: () => recheck(agentType),
        },
        // Its own updater can't look for a newer one without installing it.
        newer || agent.supports_self_update
          ? {
              id: "update",
              label: newer
                ? t("menu.update", { version: newer })
                : t("menu.ownUpdate"),
              icon: Wrench,
              disabled: changing,
              onSelect: () => update(row),
            }
          : {
              id: "check_update",
              label: t("menu.checkUpdate"),
              icon: Wrench,
              disabled: changing,
              onSelect: () => {
                open(agentType, { status: true })
                recheck(agentType)
              },
            }
      )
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
    } else if (agent.distribution_type !== "system") {
      items.push({
        id: "install",
        label: t("actions.install"),
        icon: Download,
        disabled: changing,
        onSelect: () => install(agentType),
      })
    }
    if (agent.install_url) {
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
          installer={installer}
          onClose={close}
          onOwnUpdate={(agent) => {
            // What it prints is in the agent's status.
            open(agent.agent_type, { status: true })
            void installer.run(agent, "upgrade_system")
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
    menuOf,
    dialogs,
  }
}

function Question({
  asked,
  installer,
  onDelete,
  onOwnUpdate,
  onClose,
}: {
  asked: Asked
  installer: AgentInstaller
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
          onConfirm={async () => {
            const kind = uninstallKind(agent)
            if (kind) await installer.run(agent, kind)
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
          // What it prints is in the agent's status.
          onInstall={(version) =>
            void installer.run(agent, "custom_install", version)
          }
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
          onConfirm={() => {
            void installer.run(agent, "upgrade_latest", asked.version)
          }}
          onClose={onClose}
        />
      )
  }
}
