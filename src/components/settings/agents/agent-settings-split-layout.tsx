"use client"

import { useCallback, type PointerEvent, type ReactNode } from "react"
import { Reorder, useDragControls } from "motion/react"
import { useTranslations } from "next-intl"
import { GripVertical, Loader2, RefreshCw } from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import type { AcpAgentInfo, AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

import type { AgentSettingsParts } from "./agent-settings-parts"

interface AgentReorderItemProps {
  agent: AcpAgentInfo
  selected: boolean
  reordering: boolean
  dragging: AgentType | null
  onDragStart: (agentType: AgentType) => void
  onDragEnd: () => void
  onSelect: (agentType: AgentType) => void
  children: (
    startDrag: (event: PointerEvent<HTMLButtonElement>) => void
  ) => ReactNode
}

function AgentReorderItem({
  agent,
  selected,
  reordering,
  dragging,
  onDragStart,
  onDragEnd,
  onSelect,
  children,
}: AgentReorderItemProps) {
  const dragControls = useDragControls()

  const startDrag = useCallback(
    (event: PointerEvent<HTMLButtonElement>) => {
      event.preventDefault()
      event.stopPropagation()
      dragControls.start(event)
    },
    [dragControls]
  )

  return (
    <Reorder.Item
      as="section"
      value={agent}
      data-agent-type={agent.agent_type}
      drag={reordering ? false : "y"}
      dragListener={false}
      dragControls={dragControls}
      dragMomentum={false}
      layout="position"
      className={cn(
        "rounded-lg border bg-card p-3 transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/40",
        selected && "border-primary/60 bg-primary/5",
        dragging === agent.agent_type && "border-primary/60 bg-primary/5"
      )}
      tabIndex={0}
      onDragStart={() => {
        onDragStart(agent.agent_type)
      }}
      onDragEnd={onDragEnd}
      onClick={() => {
        onSelect(agent.agent_type)
      }}
      onKeyDown={(event) => {
        if (event.target !== event.currentTarget) return
        if (event.key !== "Enter" && event.key !== " ") return
        event.preventDefault()
        onSelect(agent.agent_type)
      }}
    >
      {children(startDrag)}
    </Reorder.Item>
  )
}

/** The agents page's default layout (`AcpAgentSettings`' `renderLayout`):
 *  the toolbar over the agents' list, its rows dragged by their handles,
 *  beside the selected agent's details — one above the other below `lg`. */
export function renderAgentSettingsSplitLayout(
  parts: AgentSettingsParts
): ReactNode {
  return <AgentSettingsSplitLayout parts={parts} />
}

export function AgentSettingsSplitLayout({
  parts,
}: {
  parts: AgentSettingsParts
}) {
  const t = useTranslations("AcpAgentSettings")
  // Taken apart up front: the list container goes to a `ref`, and read off
  // the parts object it would make every other part read as a ref.
  const {
    loading,
    toolbar,
    error,
    listContainer,
    list,
    selected,
    select,
    recheck,
    fix,
    reorder,
    detail,
    dialogs,
  } = parts

  if (loading) {
    return (
      <div className="h-full flex items-center justify-center text-sm text-muted-foreground">
        <Loader2 className="h-4 w-4 mr-2 animate-spin" />
        {t("loadingAgents")}
      </div>
    )
  }

  return (
    <div className="h-full flex flex-col p-3 md:p-4">
      {toolbar}

      {error}

      <div className="flex-1 min-h-0 grid gap-3 lg:grid-cols-[minmax(15rem,20rem)_1fr]">
        <div className="min-h-0 min-w-0 rounded-lg border bg-card flex flex-col overflow-hidden">
          <div className="border-b px-3 py-2 text-xs font-medium text-muted-foreground">
            {t("agentList")}
          </div>
          <Reorder.Group
            as="div"
            axis="y"
            values={reorder.agents}
            onReorder={reorder.preview}
            ref={listContainer}
            className="flex-1 min-h-0 overflow-y-auto space-y-2 p-2"
          >
            {list.map((item) => {
              const { agent } = item
              return (
                <AgentReorderItem
                  key={agent.agent_type}
                  agent={agent}
                  selected={selected === agent.agent_type}
                  reordering={reorder.busy}
                  dragging={reorder.dragging}
                  onDragStart={reorder.setDragging}
                  onDragEnd={reorder.commit}
                  onSelect={select}
                >
                  {(startDrag) => (
                    <>
                      <div className="flex items-center justify-between gap-2 overflow-hidden">
                        <div className="min-w-0 flex items-center gap-2">
                          <button
                            type="button"
                            className="text-muted-foreground cursor-grab active:cursor-grabbing rounded p-0.5 hover:bg-muted"
                            title={t("actions.dragSort")}
                            aria-label={t("actions.dragSortAgent", {
                              name: agent.name,
                            })}
                            onPointerDown={startDrag}
                            onClick={(event) => {
                              event.stopPropagation()
                            }}
                            disabled={reorder.busy}
                          >
                            <GripVertical className="h-3.5 w-3.5" />
                          </button>
                          <AgentIcon
                            agentType={agent.agent_type}
                            className="h-4 w-4"
                          />
                          <span className="text-sm font-medium truncate">
                            {agent.name}
                          </span>
                          {item.enabled && (
                            <span
                              className="h-2 w-2 rounded-full bg-emerald-500 shrink-0"
                              aria-label={t("status.agentEnabledAria", {
                                name: agent.name,
                              })}
                              title={t("status.enabled")}
                            />
                          )}
                          {item.dirty && (
                            <span
                              role="img"
                              className="h-2 w-2 rounded-full bg-amber-500 shrink-0"
                              aria-label={t("saveBar.unsavedAgent", {
                                name: agent.name,
                              })}
                              title={t("saveBar.unsaved")}
                            />
                          )}
                        </div>

                        <div className="flex items-center gap-2 shrink-0">
                          <Badge
                            variant="outline"
                            className={cn(
                              "h-6 px-2 inline-flex items-center gap-1 text-xs leading-none",
                              item.toneClass
                            )}
                          >
                            <span>{item.statusLabel}</span>
                            {(item.status === "checking" || item.checking) && (
                              <Loader2 className="h-3.5 w-3.5 animate-spin shrink-0" />
                            )}
                            {!item.checking && (
                              <button
                                type="button"
                                className="inline-flex h-4 w-4 items-center justify-center rounded hover:bg-black/10 dark:hover:bg-white/10"
                                title={t("actions.refreshCheck")}
                                aria-label={t("actions.refreshCheckAgent", {
                                  name: agent.name,
                                })}
                                onClick={(event) => {
                                  event.stopPropagation()
                                  recheck(agent.agent_type)
                                }}
                              >
                                <RefreshCw className="h-3 w-3 shrink-0" />
                              </button>
                            )}
                          </Badge>
                        </div>
                      </div>
                      {item.fix && (
                        <div className="mt-2 flex justify-end">
                          <Button
                            type="button"
                            variant="outline"
                            size="xs"
                            disabled={item.fixBusy}
                            aria-label={t("readiness.fixAria", {
                              fix: item.fix.label,
                              name: agent.name,
                            })}
                            onClick={(event) => {
                              event.stopPropagation()
                              fix(agent.agent_type)
                            }}
                          >
                            {item.fixBusy && (
                              <Loader2 className="h-3 w-3 animate-spin" />
                            )}
                            {item.fix.label}
                          </Button>
                        </div>
                      )}
                    </>
                  )}
                </AgentReorderItem>
              )
            })}
          </Reorder.Group>
        </div>

        <div className="min-h-0 min-w-0 rounded-lg border bg-card">
          {detail ?? (
            <div className="h-full flex items-center justify-center text-xs text-muted-foreground">
              {t("emptyNoAgent")}
            </div>
          )}
        </div>
      </div>

      {dialogs}
    </div>
  )
}
