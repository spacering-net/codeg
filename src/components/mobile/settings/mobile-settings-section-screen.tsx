"use client"

import { Suspense, useCallback } from "react"
import { useTranslations } from "next-intl"

import { catalogEntry } from "@/components/settings/settings-catalog"

import type { MobileView } from "../mobile-location"
import { useMobileNavActions } from "../mobile-navigator"
import { MobileSettingsBar } from "./mobile-settings-bar"
import {
  PHONE_SECTION_RENDERERS,
  type PhoneSettingsRenderer,
} from "./mobile-settings-sections"

type SettingsView = Extract<MobileView, { v: "settings" }>

/**
 * A Settings page pushed on the phone, from the Settings tab or from any
 * "open Settings" (`openSettingsWindow`): the desktop's page itself, under
 * ← back and its name, in a host of bounded height — the page's own root
 * scrolls (`ScrollArea h-full`), so nothing here scrolls too. The shell's
 * layer keeps clear of the home indicator, and `/mobile` is inside
 * `MobileUiProvider` already.
 *
 * A page with a drill-down (`ownsChrome`: the agents, the quick messages)
 * draws its header and host itself, as they change with `sub`.
 *
 * The page stays one instance while only `sub` changes — what it holds
 * (an agent's draft, a check under way) must outlive drilling in and out —
 * so nothing here is keyed by `sub` or by the address.
 */
export function MobileSettingsSectionScreen({ view }: { view: SettingsView }) {
  const t = useTranslations("SettingsShell")
  const { push, replace, back } = useMobileNavActions()
  const { section, sub } = view
  const openSub = useCallback(
    (next: string | null) => push({ v: "settings", section, sub: next }),
    [push, section]
  )
  const replaceSub = useCallback(
    (next: string | null) => replace({ v: "settings", section, sub: next }),
    [replace, section]
  )

  const renderer: PhoneSettingsRenderer = PHONE_SECTION_RENDERERS[section]
  const Section = renderer.component
  const titleKey = `nav.${catalogEntry(section).labelKey}` as const
  const bar = <MobileSettingsBar title={t(titleKey)} onBack={back} />
  const page = (
    <Section sub={sub} openSub={openSub} replaceSub={replaceSub} back={back} />
  )

  if (renderer.ownsChrome) {
    return (
      <Suspense
        fallback={
          <>
            {bar}
            <div className="min-h-0 flex-1" />
          </>
        }
      >
        {page}
      </Suspense>
    )
  }
  return (
    <>
      {bar}
      <div className="min-h-0 flex-1">
        <Suspense fallback={null}>{page}</Suspense>
      </div>
    </>
  )
}
