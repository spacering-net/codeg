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
import { useTasksView } from "@/contexts/tasks-view-context"
import { cn } from "@/lib/utils"

import { useMobileNavigator } from "../mobile-navigator"
import { MobileTabHeader } from "../mobile-tab-header"
import {
  MOBILE_CHROME_BUTTON,
  MOBILE_CHROME_ICON,
} from "./mobile-workbench-bar"

/** What the tasks tab shows: the to-do tasks, or the repository's pull
 *  requests or issues. */
export type MobileTasksMode = "todo" | "prs" | "issues"
const MODES: readonly MobileTasksMode[] = ["todo", "prs", "issues"]
const MODE_ICONS: Record<
  MobileTasksMode,
  ComponentType<{ className?: string }>
> = {
  todo: ListTodo,
  prs: GitPullRequest,
  issues: CircleDot,
}

const STORAGE_KEY = "codeg:mobile-tasks-mode"

function loadMode(): MobileTasksMode {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY)
    return MODES.includes(raw as MobileTasksMode)
      ? (raw as MobileTasksMode)
      : "todo"
  } catch {
    return "todo"
  }
}

function saveMode(mode: MobileTasksMode): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, mode)
  } catch {
    // Not remembered: the tab opens on the to-do tasks next time.
  }
}

/**
 * The tasks tab. Its title is a switch — the to-do tasks, pull requests,
 * issues — and under it is the desktop's page for each, as it is: the
 * to-do list (a board's columns are wider than a phone) with its settings
 * on a screen of their own, or the repository panel fixed to one kind of
 * item, its repository picker, filters and detail drawer included. The
 * corner buttons are that page's.
 */
export function MobileTasksScreen() {
  const t = useTranslations("Mobile.tasks")
  const { setViewMode } = useTasksView()
  const { push } = useMobileNavigator()
  const hidden = useOverlayHostHidden()
  const [mode, setMode] = useState<MobileTasksMode>("todo")
  const [menuOpen, setMenuOpen] = useState(false)
  useEffect(() => {
    // After mount: the static page has no storage to read.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setMode(loadMode())
  }, [])
  useEffect(() => {
    setViewMode("list")
  }, [setViewMode])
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
    saveMode(next)
  }

  const label = (m: MobileTasksMode) => t(`modes.${m}`)

  return (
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
            />
          ) : (
            <ForgeChromeActions
              buttonClassName={MOBILE_CHROME_BUTTON}
              iconClassName={MOBILE_CHROME_ICON}
            />
          )
        }
      />
      <div className="min-h-0 flex-1 pb-[var(--mobile-tabbar-inset,0px)]">
        {mode === "todo" ? (
          <TasksPage onOpenSettings={openSettings} />
        ) : hidden ? null : (
          // Its own instance per kind: switching starts the other clean (no
          // picks carried over), as the panel's own switcher does.
          <ForgePage key={mode} tab={mode} />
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
  )
}
