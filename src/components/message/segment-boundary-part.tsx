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
} from "@/lib/agent-contract"
import { openSettingsWindow } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { findSource, hasSignIn } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import { useSources } from "@/stores/sources-store"

import { useModelLabel } from "./model-label-context"
import { Divider } from "./transcript-line-parts"

/** What went along, in the menu's words. */
const CARRIED = {
  resume_in_group: "carried.native",
  transplant: "carried.native",
  fresh_with_history: "carried.full",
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
  id,
  children,
}: {
  id: AgentInstanceId
  children: ReactNode
}) {
  const tLine = useTranslations("SourceSettings.line")
  const t = useTranslations("ChatTranscript.segmentBoundary")
  const { kinds } = useSources()
  const source = findSource(kinds, id)
  const agentType = parseAgentInstanceId(id)?.kind
  // What a login charges goes without saying.
  const metered = source !== null && billingOf(source) === "metered"
  const open = (kind: AgentType, sourceId: AgentInstanceId) => {
    openSettingsWindow("agents", { agentType: kind, source: sourceId }).catch(
      (error: unknown) => toast.error(toErrorMessage(error))
    )
  }
  return (
    <>
      {source && !source.removed_at && agentType ? (
        <button
          type="button"
          className="cursor-pointer rounded-sm underline underline-offset-4 outline-none hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/50"
          onClick={() => open(agentType, source.id)}
        >
          {children}
        </button>
      ) : (
        children
      )}
      {metered ? t("billing", { billing: tLine("metered") }) : null}
    </>
  )
}

/** Where the conversation went on with another source, or in another session
 *  of its own: why, with which, and what went along. */
export function SegmentBoundaryPart({
  part,
}: {
  part: AdaptedSegmentBoundaryPart
}) {
  const t = useTranslations("ChatTranscript.segmentBoundary")
  const tMenu = useTranslations("SourceMenu")
  const { kinds } = useSources()
  const sourceName = useSourceName()
  const modelLabel = useModelLabel()
  const { fromInstance: from, toInstance: to, reason, because } = part

  /** An agent with a single source goes by its own name. */
  const nameOf = (id: AgentInstanceId): string => {
    const single = kinds?.some(
      ({ kind, sources }) => kind === id && sources.length <= 1
    )
    return single ? getAgentLabel(id) : sourceName(id)
  }

  const target = {
    name: nameOf(to),
    to: (name: ReactNode) => <TargetName id={to}>{name}</TargetName>,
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
    const source = findSource(kinds, from)
    // Agents report a refused key as a sign-in that is needed, too.
    const cause =
      because === "signed_out" && source && !hasSignIn(source)
        ? "key_refused"
        : because
    const why = t(`out.${outWords(cause, part.window)}`, {
      name: nameOf(from),
    })
    return t.rich("switched", { ...target, why })
  }

  const model = part.model && (modelLabel(part.model) ?? part.model)
  const along = [tMenu(CARRIED[part.method])]
  if (model) along.push(tMenu("switchModel", { model }))
  return (
    <Divider testId="segment-boundary">
      {sentence()}
      {` · ${along.join(" · ")}`}
    </Divider>
  )
}
