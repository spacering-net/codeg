"use client"

import { useMemo, type ReactNode } from "react"
import { Check, Folder, Layers } from "lucide-react"
import { useTranslations } from "next-intl"

import { AgentIcon } from "@/components/agent-icon"
import { Drawer, DrawerContent, DrawerTitle } from "@/components/ui/drawer"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import { getAgentLabel } from "@/lib/custom-agents"
import { compareAgentType, type AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

import { ProjectIcon, useProjectGroups } from "../rows/project-list"

/** Where the search looks: `null` for every project, and for every agent. */
export interface SearchFilter {
  folderId: number | null
  agentType: AgentType | null
}

export const EMPTY_SEARCH_FILTER: SearchFilter = {
  folderId: null,
  agentType: null,
}

/**
 * The search's filter, from the bottom, as the conversations' own is
 * (`ConversationsFilterSheet`): the agent, then every conversation or one
 * project's. A choice applies at once; the sheet stays for the next one. A
 * back closes it (it holds a history entry while open).
 */
export function SearchFilterSheet({
  open,
  onOpenChange,
  filter,
  onChange,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  filter: SearchFilter
  onChange: (filter: SearchFilter) => void
}) {
  useHistoryBackDismiss(open, () => onOpenChange(false))
  const t = useTranslations("Mobile.filter")
  return (
    <Drawer
      open={open}
      onOpenChange={onOpenChange}
      swipeDirection="down"
      modal
      disablePointerDismissal={false}
    >
      <DrawerContent
        showCloseButton={false}
        className="max-h-[85vh] p-0 pb-[var(--safe-bottom)] md:mx-auto md:max-w-lg"
      >
        <div className="px-4 pt-4 pb-1">
          <DrawerTitle className="text-base font-semibold">
            {t("title")}
          </DrawerTitle>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain pb-3">
          {/* Mounted with the sheet: closed, it follows no list. */}
          <FilterChoices filter={filter} onChange={onChange} />
        </div>
      </DrawerContent>
    </Drawer>
  )
}

function SectionTitle({ children }: { children: ReactNode }) {
  return (
    <h3 className="truncate px-4 pt-3.5 pb-1 text-[0.78125rem] font-semibold text-muted-foreground">
      {children}
    </h3>
  )
}

function FilterChoices({
  filter,
  onChange,
}: {
  filter: SearchFilter
  onChange: (filter: SearchFilter) => void
}) {
  const t = useTranslations("Mobile.filter")
  const tSearch = useTranslations("ConversationSearch.phone")
  const { groups } = useProjectGroups()
  const conversations = useAppWorkspaceStore((s) => s.conversations)
  // The agents there are conversations of, and the one chosen whatever has
  // become of its own.
  const agents = useMemo(() => {
    const types = new Set(conversations.map((c) => c.agent_type))
    if (filter.agentType !== null) types.add(filter.agentType)
    return [...types].sort(compareAgentType)
  }, [conversations, filter.agentType])

  const folderRow = (
    folderId: number | null,
    icon: ReactNode,
    label: string
  ) => {
    const selected = filter.folderId === folderId
    return (
      <li key={folderId ?? "all"}>
        <button
          type="button"
          aria-pressed={selected}
          onClick={() => onChange({ ...filter, folderId })}
          className="flex min-h-[3.25rem] w-full items-center gap-3 px-4 text-start active:bg-muted"
        >
          {icon}
          <span className="min-w-0 flex-1 truncate text-[0.9375rem] font-semibold">
            {label}
          </span>
          {selected ? (
            <Check className="size-5 shrink-0 text-primary" aria-hidden />
          ) : null}
        </button>
      </li>
    )
  }
  const agentChip = (
    agentType: AgentType | null,
    icon: ReactNode,
    label: string
  ) => {
    const selected = filter.agentType === agentType
    return (
      <button
        key={agentType ?? "all"}
        type="button"
        aria-pressed={selected}
        onClick={() => onChange({ ...filter, agentType })}
        className={cn(
          "flex h-10 max-w-full items-center gap-1.5 rounded-4xl border px-3.5 text-[0.84375rem]",
          selected
            ? "border-primary bg-primary/10 font-semibold text-foreground"
            : "border-border text-muted-foreground"
        )}
      >
        {icon}
        <span className="truncate">{label}</span>
      </button>
    )
  }

  return (
    <>
      {agents.length > 1 || filter.agentType !== null ? (
        <>
          <SectionTitle>{tSearch("agent")}</SectionTitle>
          <div className="flex flex-wrap gap-2 px-4 pt-1 pb-2">
            {agentChip(null, null, tSearch("allAgents"))}
            {agents.map((agentType) =>
              agentChip(
                agentType,
                <AgentIcon agentType={agentType} className="size-4 shrink-0" />,
                getAgentLabel(agentType)
              )
            )}
          </div>
        </>
      ) : null}
      <SectionTitle>{t("scope")}</SectionTitle>
      <ul>
        {folderRow(
          null,
          <ProjectIcon color={null}>
            <Layers className="size-4" aria-hidden />
          </ProjectIcon>,
          t("all")
        )}
      </ul>
      {groups.map(({ group, members }) => (
        <section key={group?.id ?? "ungrouped"}>
          {group ? (
            <SectionTitle>{group.name}</SectionTitle>
          ) : groups.length > 1 ? (
            <SectionTitle>{t("ungrouped")}</SectionTitle>
          ) : null}
          <ul>
            {members.map((folder) =>
              folderRow(
                folder.id,
                <ProjectIcon color={folder.color}>
                  <Folder className="size-4" aria-hidden />
                </ProjectIcon>,
                folder.alias?.trim() || folder.name
              )
            )}
          </ul>
        </section>
      ))}
    </>
  )
}
