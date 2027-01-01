"use client"

import type { ReactNode } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { useSourceName } from "@/components/agents/source-picker"
import { billingOf } from "@/components/settings/agents/sources/source-view"
import type { AdaptedSegmentBoundaryPart } from "@/lib/adapters/ai-elements-adapter"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type MoveMethod,
  type OutReason,
  type SourceSummary,
} from "@/lib/agent-contract"
import { openSettingsWindow } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { findSource, hasSignIn } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import { useSources } from "@/stores/sources-store"

import { useModelLabel } from "./model-label-context"
import { Divider } from "./transcript-line-parts"
import { useAgentSourceName } from "./use-agent-source-name"

/** What went along, in the menu's words. */
const CARRIED = {
  resume_in_group: "carried.native",
  resume_copied: "carried.native",
  fresh_with_handoff: "carried.recent",
  resume_with_handoff: "carried.since_then",
} as const satisfies Record<MoveMethod, string>

type OutWords = OutReason | "five_hour" | "weekly" | "monthly"

/** An allowance is told by its period, from the usage reports' ids or an
 *  agent's own: `weekly_model:opus` and `seven_day` are both weekly. */
function outWords(because: OutReason, window: string | null): OutWords {
  if (because !== "usage_limit" || window === null) return because
  if (window.startsWith("five_hour")) return "five_hour"
  if (/^(weekly|seven_day)/.test(window)) return "weekly"
  return window.startsWith("monthly") ? "monthly" : because
}

/** The source the conversation went on with: opens it in the settings, while
 *  it is there. */
function TargetName({
  source,
  children,
}: {
  source: SourceSummary | null
  children: ReactNode
}) {
  const agentType = source && kindOf(source.id)
  if (!source || source.removed_at || !agentType) return children
  const open = () => {
    openSettingsWindow("agents", { agentType, source: source.id }).catch(
      (error: unknown) => toast.error(toErrorMessage(error))
    )
  }
  return (
    <button
      type="button"
      className="cursor-pointer rounded-sm underline underline-offset-4 outline-none hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/50"
      onClick={open}
    >
      {children}
    </button>
  )
}

function kindOf(id: AgentInstanceId): AgentType | null {
  return parseAgentInstanceId(id)?.kind ?? null
}

/** Where the conversation went on with another agent or source, or in another
 *  session of its own: why, with which, and what went along. */
export function SegmentBoundaryPart({
  part,
}: {
  part: AdaptedSegmentBoundaryPart
}) {
  const t = useTranslations("ChatTranscript.segmentBoundary")
  const tMenu = useTranslations("SourceMenu")
  const tLine = useTranslations("SourceSettings.line")
  const { kinds } = useSources()
  const sourceName = useSourceName()
  const agentName = useAgentSourceName()
  const modelLabel = useModelLabel()
  const { fromInstance: from, toInstance: to, reason, because } = part
  const otherAgent = kindOf(from) !== kindOf(to)

  /** An agent with a single source goes by its own name, too. */
  const nameOf = (id: AgentInstanceId): string => {
    if (otherAgent) return agentName(id)
    const kind = kindOf(id)
    const several =
      (kinds?.find((of) => of.kind === kind)?.sources.length ?? 0) > 1
    return kind === id && !several ? getAgentLabel(id) : sourceName(id)
  }

  const source = findSource(kinds, to)
  // What a login charges goes without saying.
  const billing =
    source && billingOf(source) === "metered" ? tLine("metered") : null
  const target = {
    name: otherAgent ? agentName(to, billing) : nameOf(to),
    to: (name: ReactNode) => (
      <>
        <TargetName source={source}>{name}</TargetName>
        {billing && !otherAgent ? t("billing", { billing }) : null}
      </>
    ),
  }
  const sentence = () => {
    // The same one: only its session is new.
    if (from === to) {
      return t.rich(
        reason === "source_changed" ? "sourceChanged" : "historyRefused",
        target
      )
    }
    if (reason === "went_back") return t.rich("wentBack", target)
    // A switch by hand needs no reason.
    if (reason === "manual" || because === null) return t.rich("now", target)
    const left = findSource(kinds, from)
    // Agents report a refused key as a sign-in that is needed, too.
    const cause =
      because === "signed_out" && left && !hasSignIn(left)
        ? "key_refused"
        : because
    const why = t(`out.${outWords(cause, part.window)}`, {
      name: nameOf(from),
    })
    return t.rich("switched", { ...target, why })
  }

  const model = part.model && (modelLabel(part.model) ?? part.model)
  const along = part.method ? [tMenu(CARRIED[part.method])] : []
  // Another agent has models of its own: it isn't changed there, only named.
  if (model) along.push(otherAgent ? model : tMenu("switchModel", { model }))
  return (
    <Divider testId="segment-boundary">
      {sentence()}
      {along.map((what) => ` · ${what}`).join("")}
    </Divider>
  )
}
