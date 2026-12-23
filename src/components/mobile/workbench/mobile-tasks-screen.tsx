"use client"

import { useCallback, useEffect, useState, type ComponentType } from "react"
import {
  Check,
  ChevronDown,
  CircleDot,
  GitPullRequest,
  ListTodo,
} from "lucide-react"
import { useTranslations } from "next-intl"

import { ForgeChromeActions } from "@/components/forge/forge-chrome-actions"
import { ForgePage } from "@/components/forge/forge-page"
import { TasksChromeActions } from "@/components/tasks/tasks-chrome-actions"
import { TasksPage } from "@/components/tasks/tasks-page"
import { useOverlayHostHidden } from "@/components/ui/overlay-host-hidden"
import { TasksViewModePin } from "@/contexts/tasks-view-context"
import { cn } from "@/lib/utils"

import { useMobileLayout } from "../mobile-layout"
import { useMobileNavActions } from "../mobile-navigator"
import {
  MOBILE_TASKS_MODES,
  SHOW_TODO_EVENT,
  loadTasksMode,
  saveTasksMode,
  type MobileTasksMode,
} from "./mobile-tasks-mode"
import { MobileTabHeader } from "../mobile-tab-header"
import {
  MOBILE_CHROME_BUTTON,
  MOBILE_CHROME_ICON,
} from "./mobile-workbench-bar"

const MODES = MOBILE_TASKS_MODES
const MODE_ICONS: Record<
  MobileTasksMode,
  ComponentType<{ className?: string }>
> = {
  todo: ListTodo,
  prs: GitPullRequest,
  issues: CircleDot,
}

/**
 * The tasks tab. Its title is a switch — the to-do tasks, pull requests,
 * issues — and under it is the desktop's page for each, as it is: the
 * to-do list (a board's columns are wider than a phone) with its settings
 * on a screen of their own, or the repository panel fixed to one kind of
 * item, its repository picker, filters and detail drawer included. The
 * corner buttons are that page's, its "add" (a new task, a new issue) last
 * among them rather than in the page's toolbar.
 */
export function MobileTasksScreen() {
  const t = useTranslations("Mobile.tasks")
  const { push } = useMobileNavActions()
  const hidden = useOverlayHostHidden()
  const [mode, setMode] = useState<MobileTasksMode>("todo")
  const [menuOpen, setMenuOpen] = useState(false)
  useEffect(() => {
    // After mount: the static page has no storage to read.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setMode(loadTasksMode())
    const onShowTodo = () => setMode("todo")
    window.addEventListener(SHOW_TODO_EVENT, onShowTodo)
    return () => window.removeEventListener(SHOW_TODO_EVENT, onShowTodo)
  }, [])
  // A board's columns are wider than a phone: the list on a phone's screen,
  // pinned for this page only — the stored pick is the desktop's too. On a
  // tablet the page has the width and the person's own pick stands.
  const compact = useMobileLayout() === "compact"
  // Hidden behind another tab or a screen: the menu goes.
  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect
    if (hidden) setMenuOpen(false)
  }, [hidden])

  const openSettings = useCallback(
    (folderId: number | null) =>
      push({ v: "task-settings", folderId: folderId ?? "global" }),
    [push]
  )
  const pick = (next: MobileTasksMode) => {
    setMenuOpen(false)
    setMode(next)
    saveTasksMode(next)
  }

  const label = (m: MobileTasksMode) => t(`modes.${m}`)

  return (
    <TasksViewModePin mode={compact ? "list" : null}>
      <div className="relative flex min-h-0 flex-1 flex-col">
        <MobileTabHeader
          title={
            <h1 className="flex min-w-0">
              <button
                type="button"
                aria-haspopup="menu"
                aria-expanded={menuOpen}
                onClick={() => setMenuOpen((open) => !open)}
                className="-ms-1 flex max-w-full items-center gap-1 rounded-xl px-1 active:bg-muted"
              >
                <span className="truncate text-[1.75rem] leading-tight font-bold tracking-tight">
                  {label(mode)}
                </span>
                <ChevronDown
                  className="mt-1 size-5 shrink-0 stroke-[2.4] text-muted-foreground"
                  aria-hidden
                />
              </button>
            </h1>
          }
          actions={
            // A pull request's or an issue's page — the repository panel —
            // publishes its reload and settings to the same buttons the
            // pushed panel uses: only while this tab is on screen.
            hidden ? null : mode === "todo" ? (
              <TasksChromeActions
                buttonClassName={MOBILE_CHROME_BUTTON}
                iconClassName={MOBILE_CHROME_ICON}
                newTask
              />
            ) : (
              <ForgeChromeActions
                buttonClassName={MOBILE_CHROME_BUTTON}
                iconClassName={MOBILE_CHROME_ICON}
              />
            )
          }
        />
        {/* The lists scroll on under the floating tab bar and clear it
            themselves; the to-dos' board and table, on a wider screen, end
            above it. */}
        <div
          className={cn(
            "min-h-0 flex-1",
            mode === "todo" && !compact && "pb-[var(--mobile-tabbar-inset,0px)]"
          )}
        >
          {mode === "todo" ? (
            <TasksPage
              onOpenSettings={openSettings}
              newTaskInChrome
              stackedRows={compact}
            />
          ) : hidden ? null : (
            // Its own instance per kind: switching starts the other clean (no
            // picks carried over), as the panel's own switcher does.
            <ForgePage key={mode} tab={mode} newIssueInChrome />
          )}
        </div>
        {menuOpen ? (
          <>
            <button
              type="button"
              aria-label={t("closeMenu")}
              className="absolute inset-0 z-20 cursor-default"
              onClick={() => setMenuOpen(false)}
            />
            <div
              role="menu"
              aria-label={t("switchTo")}
              className="absolute start-3 top-13 z-30 w-60 rounded-2xl border border-border bg-popover p-1.5 shadow-xl"
            >
              {MODES.map((m) => {
                const ItemIcon = MODE_ICONS[m]
                return (
                  <button
                    key={m}
                    type="button"
                    role="menuitemradio"
                    aria-checked={m === mode}
                    onClick={() => pick(m)}
                    className={cn(
                      "flex h-11 w-full items-center gap-2.5 rounded-xl px-2.5 text-start text-[0.9375rem] active:bg-muted",
                      m === mode && "font-semibold"
                    )}
                  >
                    <ItemIcon
                      className="size-[1.1875rem] shrink-0 text-muted-foreground"
                      aria-hidden
                    />
                    <span className="min-w-0 flex-1 truncate">{label(m)}</span>
                    {m === mode ? (
                      <Check
                        className="size-4 shrink-0 text-primary"
                        aria-hidden
                      />
                    ) : null}
                  </button>
                )
              })}
            </div>
          </>
        ) : null}
      </div>
    </TasksViewModePin>
  )
}
