"use client"

import { useCallback, useEffect, useMemo, useState } from "react"

import { AcpAgentSettings } from "@/components/settings/agents/page/agent-settings-page"
import type { AgentSettingsParts } from "@/components/settings/agents/agent-settings-parts"
import {
  AgentSourcesLayoutProvider,
  type AgentSourcesLayoutOptions,
  type AgentSourcesParts,
} from "@/components/settings/agents/sources"
import type { AgentInstanceId } from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"

import { useMobileLayout } from "../../mobile-layout"
import type { PhoneSettingsSectionProps } from "../mobile-settings-sections"
import { agentLevelsOf, sourceSub } from "./agent-levels"
import { MobileAgentDetail } from "./mobile-agent-detail"
import {
  MobileAgentList,
  MobileAgentRows,
  MobileAgentsBar,
} from "./mobile-agent-list"
import { MobileAgentSources } from "./mobile-agent-sources"

/**
 * Settings → Agents on the phone: the desktop's page (`AcpAgentSettings`),
 * one instance for as long as the screen is up, laid out a level at a time —
 * the agents, then one agent's settings (`sub`, its type), then one of its
 * sources (`sub=<kind>/<source>`), each a history entry of its own so back
 * leads out of it. The page keeps what was typed and what was checked, so
 * leaving the settings and coming back loses nothing.
 *
 * On a wide screen (an iPad across) the settings are beside the agents, like
 * the desktop's; choosing another agent there, or opening a source under its
 * row, swaps the entry's `sub` rather than adding one.
 */
export default function MobileSettingsAgents({
  sub,
  openSub,
  replaceSub,
  back,
}: PhoneSettingsSectionProps) {
  const wide = useMobileLayout() === "wide"
  const { kind, source } = agentLevelsOf(sub)
  // Where the agent's settings have a source's screen drawn.
  const [sourceScreen, setSourceScreen] = useState<HTMLElement | null>(null)

  const onSelectAgent = useCallback(
    (agentType: AgentType | null) => {
      // `null`: closed on a wide screen, or the agent shown went away (a
      // custom one deleted): the agents in its place. Not a step back:
      // settings opened straight from a link have no entry under them, and
      // back would leave the page.
      if (agentType === null) replaceSub(null)
      else if (agentType === kind) return
      else if (wide && kind !== null) replaceSub(agentType)
      else openSub(agentType)
    },
    [kind, openSub, replaceSub, wide]
  )

  // Out of a source in place: it went away, or there is none of that name.
  const closeSource = useCallback(() => replaceSub(kind), [kind, replaceSub])
  const onSelectSource = useCallback(
    (id: AgentInstanceId | null) => {
      if (id === null || kind === null) closeSource()
      else if (wide) replaceSub(sourceSub(kind, id))
      else openSub(sourceSub(kind, id))
    },
    [closeSource, kind, openSub, replaceSub, wide]
  )

  const sources = useMemo<AgentSourcesLayoutOptions>(
    () => ({
      renderLayout: (parts: AgentSourcesParts) => (
        <MobileAgentSources
          parts={parts}
          wide={wide}
          screen={sourceScreen}
          onBack={back}
          onUnknown={closeSource}
        />
      ),
    }),
    [back, closeSource, sourceScreen, wide]
  )

  const renderLayout = useCallback(
    (parts: AgentSettingsParts) => (
      <MobileAgentsLayout
        parts={parts}
        kind={kind}
        sourceOpen={source !== null}
        sourceScreen={setSourceScreen}
        wide={wide}
        back={back}
        replaceSub={replaceSub}
      />
    ),
    [back, kind, replaceSub, source, wide]
  )

  return (
    <AgentSourcesLayoutProvider value={sources}>
      <AcpAgentSettings
        selectedAgentType={kind}
        onSelectAgent={onSelectAgent}
        selectedSource={source}
        onSelectSource={onSelectSource}
        renderLayout={renderLayout}
      />
    </AgentSourcesLayoutProvider>
  )
}

function MobileAgentsLayout({
  parts,
  kind,
  sourceOpen,
  sourceScreen,
  wide,
  back,
  replaceSub,
}: {
  parts: AgentSettingsParts
  kind: AgentType | null
  sourceOpen: boolean
  sourceScreen: (element: HTMLElement | null) => void
  wide: boolean
  back: () => void
  replaceSub: (sub: string | null) => void
}) {
  // `sub` comes from the address unchecked: once the agents are in, one
  // that is not among them falls back to the list, in place. (A source that
  // is not among the agent's falls back to the agent, by the section.)
  const unknown =
    kind !== null &&
    !parts.loading &&
    !parts.agents.some(({ agentType }) => agentType === kind)
  useEffect(() => {
    if (unknown) replaceSub(null)
  }, [replaceSub, unknown])

  if (wide) return <MobileAgentsSplit parts={parts} back={back} />
  if (kind !== null && !unknown) {
    return (
      <MobileAgentDetail
        parts={parts}
        onBack={back}
        sourceOpen={sourceOpen}
        sourceScreen={sourceScreen}
      />
    )
  }
  return <MobileAgentList parts={parts} onBack={back} />
}

/** The agents over the whole width, and beside the settings of the one that
 *  is open. */
function MobileAgentsSplit({
  parts,
  back,
}: {
  parts: AgentSettingsParts
  back: () => void
}) {
  const open = !parts.loading && parts.selected !== null
  return (
    <>
      <MobileAgentsBar parts={parts} onBack={back} />
      <div className="flex min-h-0 flex-1">
        <div className={open ? "w-72 shrink-0 border-e" : "min-w-0 flex-1"}>
          <MobileAgentRows parts={parts} />
        </div>
        {open ? (
          <div className="min-w-0 flex-1">{parts.detail?.content}</div>
        ) : null}
      </div>
      {parts.dialogs}
    </>
  )
}
