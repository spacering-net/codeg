"use client"

import { useCallback, useEffect, type ReactNode } from "react"
import { useTranslations } from "next-intl"

import { QuickMessagesSettings } from "@/components/settings/quick-messages-settings"
import type { QuickMessagesParts } from "@/components/settings/quick-messages/quick-messages-parts"
import {
  QuickMessagesLoading,
  renderQuickMessagesSplitLayout,
} from "@/components/settings/quick-messages/quick-messages-split-layout"

import { useMobileLayout } from "../../mobile-layout"
import { MobileSettingsBar } from "../mobile-settings-bar"
import type { PhoneSettingsSectionProps } from "../mobile-settings-sections"
import { MobileQuickMessageEditor } from "./mobile-quick-message-editor"
import { MobileQuickMessageList } from "./mobile-quick-message-list"

/** The message id `sub` names (`&sub=12`), `null` for anything else. */
export function quickMessageIdOf(sub: string | null): number | null {
  if (sub === null || !/^\d+$/.test(sub)) return null
  const id = Number(sub)
  return Number.isSafeInteger(id) ? id : null
}

/**
 * The phone's quick messages, drilled into: the list, then a message's
 * editor as a level of its own (`sub` = its id). One state holder
 * (`QuickMessagesSettings`) under both, never mounted again on the way, so
 * an editor's unsaved text waits on the list for its return. Nothing is
 * picked for the user (no first message opened on arrival), a new message
 * opens straight into its editor, and a `sub` naming no message — deleted,
 * or never one — drops back to the list in place.
 */
function DrillDown({
  parts,
  sub,
  back,
  replaceSub,
}: {
  parts: QuickMessagesParts
  sub: string | null
  back: () => void
  replaceSub: (sub: string | null) => void
}) {
  const t = useTranslations("SettingsShell.nav")
  const title = t("quick_messages")

  const stale = sub !== null && !parts.loading && parts.selected === null
  useEffect(() => {
    if (stale) replaceSub(null)
  }, [stale, replaceSub])

  let screen: ReactNode
  if (parts.loading) {
    screen = (
      <>
        <MobileSettingsBar title={title} onBack={back} />
        <div className="min-h-0 flex-1">
          <QuickMessagesLoading />
        </div>
      </>
    )
  } else if (parts.selected) {
    screen = <MobileQuickMessageEditor parts={parts} onBack={back} />
  } else {
    screen = (
      <MobileQuickMessageList parts={parts} title={title} onBack={back} />
    )
  }
  return (
    <>
      {screen}
      {parts.dialogs}
    </>
  )
}

/** A wide screen: the desktop's list and editor side by side. */
function SideBySide({
  parts,
  back,
}: {
  parts: QuickMessagesParts
  back: () => void
}) {
  const t = useTranslations("SettingsShell.nav")
  return (
    <>
      <MobileSettingsBar title={t("quick_messages")} onBack={back} />
      <div className="min-h-0 flex-1">
        {renderQuickMessagesSplitLayout(parts)}
      </div>
    </>
  )
}

export default function MobileSettingsQuickMessages({
  sub,
  openSub,
  replaceSub,
  back,
}: PhoneSettingsSectionProps) {
  const wide = useMobileLayout() === "wide"
  const onSelect = useCallback((id: number) => openSub(String(id)), [openSub])
  const renderLayout = useCallback(
    (parts: QuickMessagesParts) =>
      wide ? (
        <SideBySide parts={parts} back={back} />
      ) : (
        <DrillDown
          parts={parts}
          sub={sub}
          back={back}
          replaceSub={replaceSub}
        />
      ),
    [wide, sub, back, replaceSub]
  )
  // The same holder at the same place in every layout: turning the screen
  // keeps what it holds. Side by side it keeps its own selection, as the
  // desktop's does.
  return (
    <QuickMessagesSettings
      selectedId={wide ? undefined : quickMessageIdOf(sub)}
      onSelect={wide ? undefined : onSelect}
      renderLayout={renderLayout}
    />
  )
}
