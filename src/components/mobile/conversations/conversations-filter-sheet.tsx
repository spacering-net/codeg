"use client"

import type { ReactNode } from "react"
import {
  Check,
  CircleCheckBig,
  Folder,
  Layers,
  MessageCircle,
  Tag,
} from "lucide-react"
import { useTranslations } from "next-intl"

import { Drawer, DrawerContent, DrawerTitle } from "@/components/ui/drawer"
import { Switch } from "@/components/ui/switch"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import type { FolderDetail } from "@/lib/types"
import { cn } from "@/lib/utils"
import { useConversationTagsStore } from "@/stores/conversation-tags-store"

import { ProjectIcon, useProjectGroups } from "../rows/project-list"

import type {
  ConversationsFilter,
  ConversationsScope,
} from "./conversations-model"

function sameScope(a: ConversationsScope, b: ConversationsScope): boolean {
  if (a.kind !== b.kind) return false
  return a.kind !== "folder" || a.folderId === (b as typeof a).folderId
}

function ScopeRow({
  icon,
  label,
  hint,
  selected,
  onSelect,
}: {
  icon: ReactNode
  label: string
  hint: string
  selected: boolean
  onSelect: () => void
}) {
  return (
    <li>
      <button
        type="button"
        aria-pressed={selected}
        onClick={onSelect}
        className="flex min-h-[3.25rem] w-full items-center gap-3 px-4 text-start active:bg-muted"
      >
        {icon}
        <span className="min-w-0 flex-1">
          <span className="block truncate text-[0.9375rem] font-semibold">
            {label}
          </span>
          <span className="block truncate text-xs text-muted-foreground">
            {hint}
          </span>
        </span>
        {selected ? (
          <Check className="size-5 shrink-0 text-primary" aria-hidden />
        ) : null}
      </button>
    </li>
  )
}

/**
 * The conversations tab's filter, from the bottom: tags, then whether the
 * completed ones are listed, then the scope — every conversation, the
 * folderless chats, or one project, the projects in the groups the sidebar
 * has them in. A choice applies at once; the sheet stays for the next one. A
 * back closes it (it holds a history entry while open), rather than leaving
 * the phone UI.
 */
export function ConversationsFilterSheet({
  open,
  onOpenChange,
  filter,
  onChange,
  countOf,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  filter: ConversationsFilter
  onChange: (filter: ConversationsFilter) => void
  /** How many conversations a scope would list. */
  countOf: (scope: ConversationsScope) => number
}) {
  useHistoryBackDismiss(open, () => onOpenChange(false))
  const t = useTranslations("Mobile.filter")
  const tContext = useTranslations("Folder.conversationContextBar")
  const tSidebar = useTranslations("Folder.sidebar")
  const tCard = useTranslations("Folder.conversationCard")
  const { groups, worktreesOf } = useProjectGroups()
  const tags = useConversationTagsStore((s) => s.tags)
  const scopeFolderId =
    filter.scope.kind === "folder" ? filter.scope.folderId : null
  const shownTags = tags.filter((tag) =>
    filter.scope.kind === "all"
      ? true
      : tag.folder_id === null || tag.folder_id === scopeFolderId
  )

  const select = (scope: ConversationsScope) => onChange({ ...filter, scope })
  const toggleTag = (id: number) =>
    onChange({
      ...filter,
      tagIds: filter.tagIds.includes(id)
        ? filter.tagIds.filter((x) => x !== id)
        : [...filter.tagIds, id],
    })

  const folderRow = (folder: FolderDetail) => {
    const scope: ConversationsScope = { kind: "folder", folderId: folder.id }
    const worktrees = worktreesOf(folder.id)
    const hint = [
      folder.git_branch
        ? worktrees > 0
          ? t("branchWithWorktrees", {
              branch: folder.git_branch,
              count: worktrees,
            })
          : folder.git_branch
        : null,
      t("count", { count: countOf(scope) }),
    ]
      .filter(Boolean)
      .join(" · ")
    return (
      <ScopeRow
        key={folder.id}
        icon={
          <ProjectIcon color={folder.color}>
            <Folder className="size-4" aria-hidden />
          </ProjectIcon>
        }
        label={folder.alias?.trim() || folder.name}
        hint={hint}
        selected={sameScope(filter.scope, scope)}
        onSelect={() => select(scope)}
      />
    )
  }

  const sectionTitle = (children: ReactNode, key?: string) => (
    <h3
      key={key}
      className="flex items-center gap-1.5 px-4 pt-3.5 pb-1 text-[0.78125rem] font-semibold text-muted-foreground"
    >
      {children}
    </h3>
  )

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
          {shownTags.length > 0 ? (
            <>
              {sectionTitle(
                <>
                  <Tag className="size-3.5" aria-hidden />
                  {t("tags")}
                </>
              )}
              <div className="flex flex-wrap gap-2 px-4 pt-1 pb-2">
                {shownTags.map((tag) => {
                  const on = filter.tagIds.includes(tag.id)
                  return (
                    <button
                      key={tag.id}
                      type="button"
                      aria-pressed={on}
                      onClick={() => toggleTag(tag.id)}
                      className={cn(
                        "h-8 max-w-full truncate rounded-4xl border px-3 text-[0.84375rem]",
                        on
                          ? "border-foreground bg-foreground text-background"
                          : "border-border text-muted-foreground"
                      )}
                    >
                      #{tag.name}
                    </button>
                  )
                })}
              </div>
            </>
          ) : null}
          {sectionTitle(tCard("status"))}
          <label className="flex min-h-[3.25rem] items-center gap-3 px-4 active:bg-muted">
            <ProjectIcon color={null}>
              <CircleCheckBig className="size-4" aria-hidden />
            </ProjectIcon>
            <span className="min-w-0 flex-1 text-[0.9375rem] font-semibold">
              {tSidebar("showCompleted")}
            </span>
            <Switch
              checked={filter.showCompleted}
              onCheckedChange={(showCompleted) =>
                onChange({ ...filter, showCompleted })
              }
            />
          </label>
          {sectionTitle(t("scope"))}
          <ul>
            <ScopeRow
              icon={
                <ProjectIcon color={null}>
                  <Layers className="size-4" aria-hidden />
                </ProjectIcon>
              }
              label={t("all")}
              hint={t("count", { count: countOf({ kind: "all" }) })}
              selected={filter.scope.kind === "all"}
              onSelect={() => select({ kind: "all" })}
            />
            <ScopeRow
              icon={
                <ProjectIcon color={null}>
                  <MessageCircle className="size-4" aria-hidden />
                </ProjectIcon>
              }
              label={tContext("chatModeLabel")}
              hint={`${t("chatHint")} · ${t("count", {
                count: countOf({ kind: "chat" }),
              })}`}
              selected={filter.scope.kind === "chat"}
              onSelect={() => select({ kind: "chat" })}
            />
          </ul>
          {groups.map(({ group, members }) => (
            <section key={group?.id ?? "ungrouped"}>
              {/* A group by its name alone, as "Ungrouped" under it. */}
              {group
                ? sectionTitle(<span className="truncate">{group.name}</span>)
                : groups.length > 1
                  ? sectionTitle(t("ungrouped"))
                  : null}
              <ul>{members.map(folderRow)}</ul>
            </section>
          ))}
        </div>
      </DrawerContent>
    </Drawer>
  )
}
