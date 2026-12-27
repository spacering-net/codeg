"use client"

import {
  useEffect,
  useRef,
  useState,
  type ComponentType,
  type ReactNode,
} from "react"
import { useTranslations } from "next-intl"
import { Ellipsis } from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
import { AgentSources } from "@/components/settings/agents/sources"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { ScrollArea } from "@/components/ui/scroll-area"
import { Switch } from "@/components/ui/switch"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { isCustomAgentType } from "@/lib/custom-agents"

import { AgentTrustSection } from "../sections/trust"
import { AgentAdvancedSection } from "./advanced"
import { StateText } from "./agent-list"
import { AgentMenu, type AgentMenuItem } from "./agent-menu"
import type { AgentRow, AgentRowAction } from "./agent-row"
import { agentTabsFor, firstTabFor, type AgentTab } from "./agent-tabs"
import { AgentDefaults, hasDefaults } from "./defaults"
import { OWN_MODELS_ID } from "./defaults/own-models"
import { AgentInstructionsSection } from "./instructions-section"
import { AgentToolsSection } from "./tools-section"
import { useAgentPage } from "./use-agents"
import { useOtherWays } from "./ways"

export interface AgentDetailProps {
  row: AgentRow
  /** `null`: the one its state asks for. */
  tab: AgentTab | null
  onTab: (tab: AgentTab) => void
  /** The source whose details are open. */
  source: AgentInstanceId | null
  onSource: (id: AgentInstanceId | null) => void
  /** What it is on this computer: the part of that name. */
  installation: ReactNode
  menu: readonly AgentMenuItem[]
  onAct: (action: AgentRowAction) => void
  onEnable: (enabled: boolean) => void
}

/**
 * One agent's settings: what it is and how it stands, over its parts, one at a
 * time. Every switch and choice applies at once, and a text has a save of its
 * own.
 */
export function AgentDetail({
  row,
  tab,
  onTab,
  source,
  onSource,
  installation,
  menu,
  onAct,
  onEnable,
}: AgentDetailProps) {
  const t = useTranslations("AcpAgentSettings")
  const { agent, action, state, version } = row
  const { agent_type: agentType, name } = agent
  const tabs = agentTabsFor(agentType, agent)
  // Where nobody said which: the one its state asks for, as soon as that is
  // known. Never another one after that, under what is being done in it.
  const [first, setFirst] = useState<AgentTab | null>(null)
  if (first === null && state.type !== "checking") {
    setFirst(firstTabFor(state))
  }
  const wanted = tab ?? first ?? "sources"
  const shown = tabs.includes(wanted) ? wanted : tabs[0]
  // A connection and a sign-in are what the first part is about.
  const button = action === "connect" || action === "sign_in" ? null : action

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
        className="flex shrink-0 items-center gap-3 px-4 pt-3 pb-2"
      >
        <AgentIcon agentType={agentType} className="size-8 shrink-0" />
        <div className="min-w-0 flex-1">
          <div data-agent-name className="flex min-w-0 items-center gap-1.5">
            <h2 className="truncate text-base leading-6 font-semibold">
              {name}
            </h2>
            {isCustomAgentType(agentType) ? (
              <Badge variant="outline" className="shrink-0">
                {t("list.custom")}
              </Badge>
            ) : null}
          </div>
          <div className="flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground">
            <StateText state={state} busy={row.busy} />
            {version ? (
              <>
                <span aria-hidden>·</span>
                <span className="shrink-0 tabular-nums">{version}</span>
              </>
            ) : null}
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-2">
          {button ? (
            <Button
              type="button"
              size="xs"
              variant={
                button === "update" || button === "cancel_install"
                  ? "outline"
                  : "default"
              }
              disabled={row.busy && button !== "cancel_install"}
              onClick={() => onAct(button)}
            >
              {t(`list.action.${button}`)}
            </Button>
          ) : null}
          {state.type === "not_installed" ? null : (
            <Switch
              checked={row.enabled}
              onCheckedChange={onEnable}
              aria-label={t("list.enable", { name })}
            />
          )}
          <AgentMenu items={menu}>
            <Button
              type="button"
              size="icon-sm"
              variant="ghost"
              aria-label={t("list.more", { name })}
            >
              <Ellipsis aria-hidden />
            </Button>
          </AgentMenu>
        </div>
      </header>
      <Tabs
        value={shown}
        onValueChange={(value) => onTab(value as AgentTab)}
        className="min-h-0 flex-1 gap-0"
      >
        <div
          ref={tabList}
          className="shrink-0 overflow-x-auto overflow-y-hidden border-b px-1.5 pb-0.5 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
        >
          <TabsList variant="line">
            {tabs.map((one) => (
              <TabsTrigger
                key={one}
                value={one}
                data-tab={one}
                className="flex-none"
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
              ) : one === "installation" ? (
                installation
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
type OwnPart = Exclude<AgentTab, "sources" | "installation">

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
