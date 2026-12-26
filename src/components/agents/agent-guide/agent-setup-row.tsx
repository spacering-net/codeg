"use client"

import type { ReactNode } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  ReadinessRow,
  readinessStatus,
} from "@/components/agents/readiness-row"
import { hasSignIn } from "@/components/settings/agents/sources/source-view"
import { Button } from "@/components/ui/button"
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
  actions?: ReactNode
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

  const toSettings = () =>
    void openSettingsWindow("agents", { agentType: kind })

  const nothingYet = ({ add }: KindSources): Connected => {
    const takesKey = !!add.key || !!add.protocols?.length
    return {
      state: t("none"),
      actions: (
        <>
          {takesKey ? (
            <Button
              type="button"
              variant={add.login ? "outline" : "default"}
              size="sm"
              onClick={() => setup.connect(kind, "key")}
            >
              {t("useKey")}
            </Button>
          ) : null}
          {add.login ? (
            <Button
              type="button"
              size="sm"
              onClick={() => setup.connect(kind, "login")}
            >
              {t("signIn")}
            </Button>
          ) : null}
          {!takesKey && !add.login ? (
            <Button type="button" size="sm" onClick={toSettings}>
              {t("openSettings")}
            </Button>
          ) : null}
        </>
      ),
    }
  }

  const connected = (sources: KindSources): Connected => {
    const { next, sources: listed } = sources
    if (next.type === "no_source" && next.why.type === "all_off") {
      return {
        state: tState("all_off"),
        actions: (
          <Button type="button" size="sm" onClick={toSettings}>
            {t("openSettings")}
          </Button>
        ),
      }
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
      return {
        connection: signedOut && sourceLabel(signedOut, name, tLabel),
        actions: (
          <Button
            type="button"
            size="sm"
            onClick={() =>
              signedOut ? setup.fix(signedOut.id, "sign_in") : toSettings()
            }
          >
            {signedOut ? t("signIn") : t("openSettings")}
          </Button>
        ),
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
      const busy = setup.busy.has(source.id)
      return {
        connection: t("unsure", { name: label }),
        actions: (
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={busy}
            onClick={() => setup.recheck(source.id)}
          >
            {busy ? <Loader2 className="animate-spin" aria-hidden /> : null}
            {t("recheck")}
          </Button>
        ),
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
