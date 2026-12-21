"use client"

import { useTranslations } from "next-intl"

import type { QuickMessagesParts } from "@/components/settings/quick-messages/quick-messages-parts"

import { MobileSettingsBar } from "../mobile-settings-bar"

/**
 * A quick message's editor on the phone: the whole screen, under ← back to
 * the list and the message's name; the page's own editor (`parts.editor`,
 * its fields over delete and save) fills the rest.
 * Its ← is always the way back to the list (`nested`).
 */
export function MobileQuickMessageEditor({
  parts,
  onBack,
}: {
  parts: QuickMessagesParts
  onBack: () => void
}) {
  const t = useTranslations("QuickMessagesSettings")
  return (
    <>
      <MobileSettingsBar
        title={parts.selected?.title || t("untitled")}
        onBack={onBack}
        nested
      />
      <div className="min-h-0 flex-1">{parts.editor}</div>
    </>
  )
}
