"use client"

import {
  useEffect,
  useRef,
  useState,
  type ComponentType,
  type ReactNode,
} from "react"
import { useTranslations } from "next-intl"

import { AgentIcon } from "@/components/agent-icon"
import { AgentSources } from "@/components/settings/agents/sources"
import { Badge } from "@/components/ui/badge"
import { ScrollArea } from "@/components/ui/scroll-area"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { isCustomAgentType } from "@/lib/custom-agents"

import { AgentTrustSection } from "../sections/trust"
import { AgentAdvancedSection } from "./advanced"
import type { AgentRow } from "./agent-row"
import { agentTabsFor, firstTabFor, type AgentTab } from "./agent-tabs"
import { AgentDefaults, hasDefaults } from "./defaults"
import { OWN_MODELS_ID } from "./defaults/own-models"
import { AgentInstructionsSection } from "./instructions-section"
import { AgentToolsSection } from "./tools-section"
import { useAgentPage } from "./use-agents"
import { useOtherWays } from "./ways"

export interface AgentDetailProps {
  row: AgentRow
  /** `null`: the one with something to do in it, else its connections. */
  tab: AgentTab | null
  onTab: (tab: AgentTab) => void
  /** The source whose details are open. */
  source: AgentInstanceId | null
  onSource: (id: AgentInstanceId | null) => void
  /** What it is on this computer: the part of that name. */
  version: ReactNode
}

/**
 * One agent's settings, a part at a time. Every switch and choice applies at
 * once, and a text has a save of its own.
 */
export function AgentDetail({
  row,
  tab,
  onTab,
  source,
  onSource,
  version,
}: AgentDetailProps) {
  const t = useTranslations("AcpAgentSettings")
  const { agent, program } = row
  const { agent_type: agentType, name } = agent
  const tabs = agentTabsFor(agentType, agent)
  // Where nobody said which, as soon as that can be told. Never another one
  // after that, under what is being done in it.
  const [first, setFirst] = useState<AgentTab | null>(null)
  if (first === null && program?.type !== "checking") {
    setFirst(firstTabFor(row) ?? "sources")
  }
  const wanted = tab ?? first ?? "sources"
  const shown = tabs.includes(wanted) ? wanted : tabs[0]

  // More tabs than there is room for: the shown one is in view.
  const tabList = useRef<HTMLDivElement>(null)
  useEffect(() => {
    tabList.current
      ?.querySelector(`[data-tab="${shown}"]`)
      ?.scrollIntoView?.({ block: "nearest", inline: "nearest" })
  }, [shown])

  return (
    <div className="flex h-full min-h-0 flex-col">
      <header
        data-agent-header
        className="flex h-14 shrink-0 items-center gap-2.5 px-4 pt-2"
      >
        <AgentIcon agentType={agentType} className="size-6 shrink-0" />
        <h2 className="truncate text-base font-semibold">{name}</h2>
        {isCustomAgentType(agentType) ? (
          <Badge variant="outline" className="shrink-0">
            {t("list.custom")}
          </Badge>
        ) : null}
      </header>
      <Tabs
        value={shown}
        onValueChange={(value) => onTab(value as AgentTab)}
        className="min-h-0 flex-1 gap-0"
      >
        {/* The names start where everything else in here does, and the shown
            one's line lies on the one under them all: that is drawn inside,
            where scrolling doesn't cut it off. */}
        <div
          ref={tabList}
          className="shrink-0 overflow-x-auto overflow-y-hidden shadow-[inset_0_-1px_0_var(--border)] [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
        >
          <TabsList
            variant="line"
            className="gap-5 px-4 py-0 group-data-horizontal/tabs:h-10"
          >
            {tabs.map((one) => (
              <TabsTrigger
                key={one}
                value={one}
                data-tab={one}
                className="h-7 flex-none rounded-sm px-0 group-data-horizontal/tabs:after:-bottom-1.5"
              >
                {t(`sections.${one}`)}
              </TabsTrigger>
            ))}
          </TabsList>
        </div>
        {/* Each part starts at its top. */}
        <ScrollArea key={shown} defer={false} className="min-h-0 flex-1">
          {tabs.map((one) => (
            <TabsContent key={one} value={one} className="space-y-5 p-4">
              {one === "sources" ? (
                <SourcesTab
                  source={source}
                  onSource={onSource}
                  onShowModels={() => {
                    onTab("defaults")
                    // Once that part is there.
                    requestAnimationFrame(() => {
                      const models = document.getElementById(OWN_MODELS_ID)
                      models?.scrollIntoView({ block: "start" })
                      models?.focus({ preventScroll: true })
                    })
                  }}
                />
              ) : one === "version" ? (
                version
              ) : (
                <Part tab={one} />
              )}
            </TabsContent>
          ))}
        </ScrollArea>
      </Tabs>
    </div>
  )
}

function SourcesTab({
  source,
  onSource,
  onShowModels,
}: {
  source: AgentInstanceId | null
  onSource: (id: AgentInstanceId | null) => void
  onShowModels: () => void
}) {
  const { agent } = useAgentPage()
  const { ways, editor } = useOtherWays()
  const { agent_type: agentType } = agent
  return (
    <>
      <AgentSources
        kind={agentType}
        focusSource={source}
        onFocusSource={onSource}
        onOpenOther={ways}
        onOpenOwnModels={hasDefaults(agentType) ? onShowModels : undefined}
      />
      {editor}
    </>
  )
}

function DefaultsPart() {
  const { agent } = useAgentPage()
  return <AgentDefaults agentType={agent.agent_type} />
}

function TrustPart() {
  const { agent } = useAgentPage()
  return <AgentTrustSection kind={agent.agent_type} />
}

/** The parts that need nothing but the agent. */
type OwnPart = Exclude<AgentTab, "sources" | "version">

const PARTS: Record<OwnPart, ComponentType> = {
  defaults: DefaultsPart,
  instructions: AgentInstructionsSection,
  tools: AgentToolsSection,
  trust: TrustPart,
  advanced: AgentAdvancedSection,
}

function Part({ tab }: { tab: OwnPart }) {
  const Content = PARTS[tab]
  return <Content />
}
