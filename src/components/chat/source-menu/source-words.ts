"use client"

// What the menu, and the cards that offer the same choices, say of a source:
// how it stands, how the conversation would go on with it, and why it is the
// one in use.

import { useMemo } from "react"
import { useLocale, useTranslations } from "next-intl"

import { useSourceName } from "@/components/agents/source-picker"
import {
  billingOf,
  type SourceItem,
} from "@/components/settings/agents/sources/source-view"
import { useModelLabels } from "@/hooks/use-model-labels"
import type {
  HandoffReason,
  PickReason,
  SwitchOption,
} from "@/lib/agent-contract"
import {
  accountWindows,
  sourceStatusText,
  type OutCause,
} from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import { shownPercent } from "@/lib/usage-limits/format"

/** Whether going on with it needs a model from the user first: it hasn't the
 *  conversation's, and none was picked for it before. */
export function needsModel(
  option: Pick<SwitchOption, "same_model" | "model">
): boolean {
  return !option.same_model && !option.model
}

/** The reasons that are said of a source only the latest goes along to. The others
 *  go without saying, or nobody knows. */
const SAID = [
  "provider_mismatch",
  "refused",
  "other_folder",
  "session_taken",
  "history_unreadable",
] as const satisfies readonly HandoffReason[]

export interface SourceWords {
  /** Why it can't be used, with when it can again where that is known. */
  out: (reason: OutCause, now: number, until?: string) => string
  /** How it stands: what is wrong with it, else what is left of it, else how
   *  it charges. */
  standing: (item: SourceItem, now: number) => string
  /** What becomes of the conversation there, and why no more of it goes along;
   *  `null` when it can't go on. `keepAll`: all of it is to go along where it can. */
  goesOn: (option: SwitchOption, keepAll?: boolean) => string | null
  /** Why it is the one in use; `null` when the user picked it, or nothing is
   *  known. */
  why: (reason: PickReason) => string | null
}

export function useSourceWords(kind: AgentType): SourceWords {
  const t = useTranslations("SourceMenu")
  const tStatus = useTranslations("Sources.status")
  const tPicker = useTranslations("Sources.picker")
  const tLine = useTranslations("SourceSettings.line")
  const locale = useLocale()
  const nameOf = useSourceName()
  const modelLabel = useModelLabels(kind)
  return useMemo(() => {
    const out: SourceWords["out"] = (reason, now, until) => {
      switch (reason) {
        case "usage_limit":
          return sourceStatusText(
            { type: "used_up", until },
            tStatus,
            locale,
            now
          )
        case "signed_out":
        case "key_refused":
        case "no_key":
        case "no_balance":
        case "service_down":
          return tStatus(reason)
        case "turned_off":
          return tStatus("off")
        case "removed":
          return tPicker("removed")
        default:
          return t(`out.${reason}`)
      }
    }
    return {
      out,
      standing: ({ source, status, report }, now) => {
        const known = status.type === "ready" || status.type === "checking"
        if (known) {
          const used = accountWindows(report).map((w) => w.used_percent)
          if (used.length > 0) {
            const percent = shownPercent(Math.max(...used), "left")
            return t("left", { percent })
          }
          const billing = billingOf(source)
          if (billing) return tLine(billing)
        }
        return sourceStatusText(status, tStatus, locale, now)
      },
      goesOn: (option, keepAll = false) => {
        if (!option.carried) return null
        const copied = keepAll && option.can_keep_all
        const why = SAID.find((reason) => reason === option.why)
        const parts = [
          option.carried === "recent" && !copied && why
            ? t(`recent.${why}`)
            : t(`carried.${copied ? "copied" : option.carried}`),
        ]
        const model = modelLabel(option.model)
        if (model) parts.push(t("switchModel", { model }))
        else if (needsModel(option)) parts.push(t("askModel"))
        return parts.join(" · ")
      },
      why: (reason) => {
        switch (reason.type) {
          case "rule":
            return t(`why.${reason.rule}`)
          case "fixed":
          case "as_parent":
          case "went_back":
            return t(`why.${reason.type}`)
          case "switched":
            return t("why.switched", { from: nameOf(reason.from) })
          case "by_hand":
          case "only":
          case "unknown":
            return null
        }
      },
    }
  }, [t, tStatus, tPicker, tLine, locale, nameOf, modelLabel])
}
