"use client"

import { memo, useState } from "react"
import { useTranslations } from "next-intl"

import {
  LabeledRow,
  LabeledRows,
} from "@/components/personal-agent/acceptance-bits"
import type { HandoffText } from "@/lib/handoff-text"

import { PlainTextWithBadges } from "./plain-text-with-badges"

/**
 * A message that hands an assistant's work over, as the dispatch's card shows
 * it: the owner's words and the notes. All of what the agent was given, `text`,
 * takes their place when asked for.
 */
export const HandoffTextCard = memo(function HandoffTextCard({
  handoff,
  text,
}: {
  handoff: HandoffText
  text: string
}) {
  const t = useTranslations("PersonalAgent.dispatchCard")
  const [full, setFull] = useState(false)
  const { owner, notes, task } = handoff
  return (
    <div
      data-testid="handoff-text-card"
      className="flex min-w-0 flex-col gap-2 text-sm"
    >
      <div className="flex items-center justify-between gap-4 text-xs">
        <span className="font-medium">{t("handoff")}</span>
        <button
          type="button"
          onClick={() => setFull((v) => !v)}
          className="shrink-0 rounded-sm text-muted-foreground transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
        >
          {full ? t("handoffBrief") : t("handoffFull")}
        </button>
      </div>
      {full ? (
        <PlainTextWithBadges text={text} />
      ) : (
        <>
          {task ? <PlainTextWithBadges text={task} /> : null}
          <LabeledRows>
            {owner ? (
              <LabeledRow label={t("ownerWords")}>
                <PlainTextWithBadges text={owner} className="leading-5" />
              </LabeledRow>
            ) : null}
            {notes ? (
              <LabeledRow label={t("notes")}>
                <PlainTextWithBadges text={notes} className="leading-5" />
              </LabeledRow>
            ) : null}
          </LabeledRows>
        </>
      )}
    </div>
  )
})
