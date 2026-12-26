"use client"

import { useTranslations } from "next-intl"

import {
  ReadinessRow,
  readinessStatus,
  type RowAction,
} from "@/components/agents/readiness-row"
import { hasSignIn } from "@/components/settings/agents/sources/source-view"
import type { KindSources, ReadinessSnapshot } from "@/lib/agent-contract"
import { openSettingsWindow } from "@/lib/api"
import { getAgentLabel } from "@/lib/custom-agents"
import { findSource, sourceLabel } from "@/lib/source-label"
import { useSources } from "@/stores/sources-store"

import type { AgentSetup } from "./use-agent-setup"

export interface AgentSetupRowProps {
  setup: AgentSetup
  /** The agent's own, as `agentReadiness` gives it. */
  snapshot: ReadinessSnapshot
  highlighted?: boolean
}

interface Connected {
  state?: string
  connection?: string
  action?: RowAction
  otherActions?: RowAction[]
}

/**
 * One agent to set up: what is missing on this computer, and once the agent
 * is there, what it runs on or the ways to give it something to run on.
 */
export function AgentSetupRow({
  setup,
  snapshot,
  highlighted,
}: AgentSetupRowProps) {
  const t = useTranslations("AgentReadiness.connection")
  const tState = useTranslations("AcpAgentSettings.list.state")
  const tLabel = useTranslations("Sources.label")
  const kind = snapshot.instance
  const name = getAgentLabel(kind)
  const { current } = useSources(kind)
  const status = readinessStatus(snapshot)

  const toSettings: RowAction = {
    label: t("openSettings"),
    onClick: () => void openSettingsWindow("agents", { agentType: kind }),
  }

  const nothingYet = ({ add }: KindSources): Connected => {
    const ways: RowAction[] = []
    if (add.login) {
      ways.push({
        label: t("signIn"),
        onClick: () => setup.connect(kind, "login"),
      })
    }
    if (add.key || add.protocols?.length) {
      ways.push({
        label: t("useKey"),
        onClick: () => setup.connect(kind, "key"),
      })
    }
    const [action = toSettings, ...otherActions] = ways
    return { state: t("none"), action, otherActions }
  }

  const connected = (sources: KindSources): Connected => {
    const { next, sources: listed } = sources
    if (next.type === "no_source" && next.why.type === "all_off") {
      return { state: tState("all_off"), action: toSettings }
    }
    const snapshotOf = (id: string) =>
      setup.snapshots?.find((one) => one.instance === id)
    if (next.type === "no_source" && next.why.type === "sign_in_needed") {
      const signedOut = listed.find(
        (one) =>
          one.enabled &&
          hasSignIn(one) &&
          snapshotOf(one.id)?.auth === "signed_out"
      )
      if (!signedOut) return { action: toSettings }
      return {
        connection: sourceLabel(signedOut, name, tLabel),
        action: {
          label: t("signIn"),
          onClick: () => setup.fix(signedOut.id, "sign_in"),
        },
      }
    }
    const source =
      (next.type === "picked" ? findSource([sources], next.instance) : null) ??
      listed.find((one) => one.enabled) ??
      listed[0]
    if (!source) return nothingYet(sources)
    const label = sourceLabel(source, name, tLabel)
    const from = source.found_in
    if (hasSignIn(source) && snapshotOf(source.id)?.auth === "unknown") {
      return {
        connection: t("unsure", { name: label }),
        otherActions: [
          {
            label: t("recheck"),
            onClick: () => setup.recheck(source.id),
            busy: setup.busy.has(source.id),
          },
        ],
      }
    }
    return {
      connection:
        from?.type === "variable"
          ? t("fromVariable", { name: label, variable: from.name })
          : label,
    }
  }

  // What is wrong with the agent itself comes first.
  const said: Connected =
    current && (status === "ready" || status === "needs_sign_in")
      ? current.next.type === "no_source" &&
        current.next.why.type === "not_set_up"
        ? nothingYet(current)
        : connected(current)
      : {}

  return (
    <ReadinessRow
      snapshot={snapshot}
      name={name}
      busy={setup.busy.has(kind)}
      error={setup.errors[kind]}
      highlighted={highlighted}
      onFix={(fix) => setup.fix(kind, fix)}
      onCancelInstall={() => setup.cancelInstall(kind)}
      {...said}
    />
  )
}
