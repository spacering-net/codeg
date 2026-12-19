"use client"

import { Fragment, type ComponentType } from "react"

import {
  Drawer,
  DrawerContent,
  DrawerDescription,
  DrawerTitle,
} from "@/components/ui/drawer"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import { cn } from "@/lib/utils"

export interface MobileAction {
  key: string
  label: string
  icon?: ComponentType<{ className?: string }>
  destructive?: boolean
  /** The group it is listed in: actions next to each other with the same
   *  one go together, set off from the rest by a rule. None: the plain
   *  group. */
  group?: string
  /** The group's name, over it — on any of its actions. */
  groupTitle?: string
  onSelect: () => void
}

interface ActionGroup {
  key: string
  title: string | undefined
  actions: MobileAction[]
}

/** The actions in runs of one group each, in their order. */
function groupActions(actions: readonly MobileAction[]): ActionGroup[] {
  const groups: ActionGroup[] = []
  for (const action of actions) {
    const key = action.group ?? ""
    const last = groups[groups.length - 1]
    if (last && last.key === key) {
      last.actions.push(action)
      last.title ??= action.groupTitle
    } else {
      groups.push({ key, title: action.groupTitle, actions: [action] })
    }
  }
  return groups
}

/**
 * A phone's list of actions on one thing, from the bottom of the screen:
 * the thing's name, then one full-width row per action, in groups set off by
 * a rule (and named, where they have a name). Choosing one closes
 * the sheet first, so an action that opens a dialog or pushes a screen never
 * finds the sheet still in the way. Swipe down, Escape, a press outside or a
 * back (it holds a history entry while open, so Android's back closes it
 * rather than leaving the phone UI) close it without acting. Every sheet —
 * the row menu's too — holds its entry here, and only here.
 */
export function MobileActionSheet({
  open,
  onOpenChange,
  title,
  description,
  actions,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  description?: string
  actions: readonly MobileAction[]
}) {
  useHistoryBackDismiss(open, () => onOpenChange(false))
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
        className="max-h-[80vh] p-0 pb-[env(safe-area-inset-bottom)] md:mx-auto md:max-w-lg"
      >
        <div className="shrink-0 border-b border-border/60 px-4 pt-4 pb-3">
          <DrawerTitle className="truncate text-base font-semibold">
            {title}
          </DrawerTitle>
          {description ? (
            <DrawerDescription className="mt-0.5 line-clamp-2 text-xs text-muted-foreground">
              {description}
            </DrawerDescription>
          ) : null}
        </div>
        {/* Scrolls when the groups outgrow the sheet (a short screen): the
            last of them — delete — never cut off. */}
        <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain py-1">
          {groupActions(actions).map((group, index) => (
            <Fragment key={`${index}:${group.key}`}>
              {index > 0 ? (
                <div aria-hidden className="mx-4 my-1 h-px bg-border/60" />
              ) : null}
              <ActionList
                title={group.title}
                actions={group.actions}
                onDone={() => onOpenChange(false)}
              />
            </Fragment>
          ))}
        </div>
      </DrawerContent>
    </Drawer>
  )
}

function ActionList({
  title,
  actions,
  onDone,
}: {
  title: string | undefined
  actions: readonly MobileAction[]
  onDone: () => void
}) {
  const list = (
    <ul aria-label={title}>
      {actions.map((action) => {
        const Icon = action.icon
        return (
          <li key={action.key}>
            <button
              type="button"
              onClick={() => {
                onDone()
                action.onSelect()
              }}
              className={cn(
                "flex h-12 w-full items-center gap-3 px-4 text-start text-sm active:bg-muted",
                action.destructive && "text-destructive"
              )}
            >
              {Icon ? (
                <Icon className="size-[1.125rem] shrink-0" aria-hidden />
              ) : null}
              <span className="min-w-0 flex-1 truncate">{action.label}</span>
            </button>
          </li>
        )
      })}
    </ul>
  )
  if (!title) return list
  return (
    <>
      {/* A small name over the group's rows, on their gutter. */}
      <p
        aria-hidden
        className="px-4 pt-2 pb-1 text-xs font-medium text-muted-foreground"
      >
        {title}
      </p>
      {list}
    </>
  )
}
