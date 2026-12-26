"use client"

import { useEffect } from "react"
import { createPortal } from "react-dom"

import {
  AgentSourcesDesktopLayout,
  SourcePage,
  SourcesOverview,
  type AgentSourcesParts,
} from "@/components/settings/agents/sources"

import { MobileSettingsBar } from "../mobile-settings-bar"

/**
 * What an agent runs on, in the touch UI: on a phone the list in the agent's
 * settings, each source opening a screen of its own (`sub`'s second level);
 * on a wide screen the desktop's, a source's details under its row.
 *
 * The section holds the sources' state and is part of the agent's settings,
 * so a source's screen is drawn from here, into the `screen` those keep for
 * it (`MobileAgentDetail`): both stay the one instance, and the settings are
 * where they were on the way back.
 */
export function MobileAgentSources({
  parts,
  wide,
  screen,
  onBack,
  onUnknown,
}: {
  parts: AgentSourcesParts
  wide: boolean
  screen: HTMLElement | null
  onBack: () => void
  /** The address names none of the agent's sources. */
  onUnknown: () => void
}) {
  // While they can't be read it may be one of them all the same.
  const unknown =
    parts.current !== null &&
    parts.selectedId !== null &&
    parts.selected === null
  useEffect(() => {
    if (unknown) onUnknown()
  }, [onUnknown, unknown])

  if (wide) return <AgentSourcesDesktopLayout parts={parts} />
  return (
    <>
      <SourcesOverview parts={parts} detailElsewhere />
      {parts.dialogs}
      {parts.selectedId !== null && screen
        ? createPortal(
            <>
              <MobileSettingsBar
                title={parts.selected?.name ?? parts.agent}
                onBack={onBack}
                nested
              />
              <div className="min-h-0 flex-1 overflow-y-auto">
                <SourcePage parts={parts} />
              </div>
            </>,
            screen
          )
        : null}
    </>
  )
}
