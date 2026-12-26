"use client"

import type { ComponentType, ReactNode } from "react"
import { useTranslations } from "next-intl"
import { ChevronDown, Ellipsis } from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
import { AgentSources } from "@/components/settings/agents/sources"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Switch } from "@/components/ui/switch"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { isCustomAgentType } from "@/lib/custom-agents"
import { cn } from "@/lib/utils"

import { AgentTrustSection } from "../sections/trust"
import { AgentAdvancedSection } from "./advanced"
import { StateText } from "./agent-list"
import { AgentMenu, type AgentMenuItem } from "./agent-menu"
import type { AgentRow, AgentRowAction, AgentRowState } from "./agent-row"
import { agentTabsFor, type AgentTab } from "./agent-tabs"
import { AgentDefaults, hasDefaults } from "./defaults"
import { OWN_MODELS_ID } from "./defaults/own-models"
import { AgentInstructionsSection } from "./instructions-section"
import { AgentToolsSection } from "./tools-section"
import { useAgentPage } from "./use-agents"
import { useOtherWays } from "./ways"

export interface AgentDetailProps {
  row: AgentRow
  tab: AgentTab
  onTab: (tab: AgentTab) => void
  /** The source whose details are open. */
  source: AgentInstanceId | null
  onSource: (id: AgentInstanceId | null) => void
  /** Its status is unfolded; `null`: as its state asks for. */
  statusOpen: boolean | null
  onStatusOpen: (open: boolean) => void
  /** What unfolds under the header. */
  status: ReactNode
  menu: readonly AgentMenuItem[]
  onAct: (action: AgentRowAction) => void
  onEnable: (enabled: boolean) => void
}

/** Whether what there is to do about it is in its status. */
function isAboutTheProgram(state: AgentRowState): boolean {
  switch (state.type) {
    case "installing":
    case "removing":
    case "not_installed":
    case "too_old":
    case "broken":
      return true
    default:
      return false
  }
}

/**
 * One agent's settings: what it is on this computer over its parts, one at a
 * time. Every switch and choice applies at once, and a text has a save of
 * its own.
 */
export function AgentDetail({
  row,
  tab,
  onTab,
  source,
  onSource,
  statusOpen,
  onStatusOpen,
  status,
  menu,
  onAct,
  onEnable,
}: AgentDetailProps) {
  const t = useTranslations("AcpAgentSettings")
  const { agent, action, state, version } = row
  const { agent_type: agentType, name } = agent
  const tabs = agentTabsFor(agentType, agent)
  const shown = tabs.includes(tab) ? tab : tabs[0]
  const open = statusOpen ?? isAboutTheProgram(state)
  // A connection and a sign-in are what the first part is about.
  const button = action === "connect" || action === "sign_in" ? null : action
  return (
    <div className="flex h-full min-h-0 flex-col">
      <header
        data-agent-header
        className="flex shrink-0 items-center gap-3 px-4 pt-4 pb-2"
      >
        <AgentIcon agentType={agentType} className="size-7 shrink-0" />
        <div className="min-w-0 flex-1">
          <div data-agent-name className="flex min-w-0 items-center gap-1.5">
            <h2 className="truncate text-base font-semibold">{name}</h2>
            {isCustomAgentType(agentType) ? (
              <Badge variant="outline" className="shrink-0">
                {t("list.custom")}
              </Badge>
            ) : null}
          </div>
          <button
            type="button"
            aria-expanded={open}
            title={t("list.status", { name })}
            onClick={() => onStatusOpen(!open)}
            className="-ms-1 flex max-w-full items-center gap-1.5 rounded px-1 text-xs text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50"
          >
            {version ? (
              <span className="shrink-0 tabular-nums">{version}</span>
            ) : null}
            <StateText state={state} busy={row.busy} />
            <ChevronDown
              aria-hidden
              className={cn(
                "size-3.5 shrink-0 transition-transform",
                open && "rotate-180"
              )}
            />
          </button>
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
          {state.type === "not_installed" ? null : (
            <Switch
              checked={row.enabled}
              onCheckedChange={onEnable}
              aria-label={t("list.enable", { name })}
            />
          )}
        </div>
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto">
        {open ? (
          <section
            aria-label={t("list.status", { name })}
            className="px-4 pt-1 pb-3"
          >
            {status}
          </section>
        ) : null}
        <Tabs
          value={shown}
          onValueChange={(value) => onTab(value as AgentTab)}
          className="gap-0"
        >
          {/* On what the layout puts these on. */}
          <div className="sticky top-0 z-20 overflow-x-auto overflow-y-hidden border-b bg-(--detail-surface,var(--color-background)) px-4 pb-0.5 [scrollbar-width:none]">
            <TabsList variant="line">
              {tabs.map((one) => (
                <TabsTrigger key={one} value={one} className="flex-none">
                  {t(`sections.${one}`)}
                </TabsTrigger>
              ))}
            </TabsList>
          </div>
          {tabs.map((one) => (
            <TabsContent key={one} value={one} className="space-y-4 p-4">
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
              ) : (
                <Part tab={one} />
              )}
            </TabsContent>
          ))}
        </Tabs>
      </div>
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

const PARTS: Record<Exclude<AgentTab, "sources">, ComponentType> = {
  defaults: DefaultsPart,
  instructions: AgentInstructionsSection,
  tools: AgentToolsSection,
  trust: TrustPart,
  advanced: AgentAdvancedSection,
}

function Part({ tab }: { tab: Exclude<AgentTab, "sources"> }) {
  const Content = PARTS[tab]
  return <Content />
}
