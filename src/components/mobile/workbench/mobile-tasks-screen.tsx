"use client"

import { useCallback, useEffect } from "react"

import { TasksChromeActions } from "@/components/tasks/tasks-chrome-actions"
import { TasksPage, TasksPageTitle } from "@/components/tasks/tasks-page"
import { useTasksView } from "@/contexts/tasks-view-context"

import { useMobileNavigator } from "../mobile-navigator"
import {
  MOBILE_CHROME_BUTTON,
  MOBILE_CHROME_ICON,
  MobileWorkbenchBar,
} from "./mobile-workbench-bar"

/**
 * The fourth tab (plan §6.5): the to-do tasks page as it is, opening on the
 * list — a board's columns are wider than a phone — with the view switch and
 * the settings entry the desktop keeps in the window's corner. The settings
 * open as a screen of their own, on the scope the page shows.
 */
export function MobileTasksScreen() {
  const { setViewMode } = useTasksView()
  const { push } = useMobileNavigator()
  const openSettings = useCallback(
    (folderId: number | null) =>
      push({ v: "task-settings", folderId: folderId ?? "global" }),
    [push]
  )
  useEffect(() => {
    setViewMode("list")
  }, [setViewMode])
  return (
    <>
      <MobileWorkbenchBar
        title={<TasksPageTitle />}
        actions={
          <TasksChromeActions
            buttonClassName={MOBILE_CHROME_BUTTON}
            iconClassName={MOBILE_CHROME_ICON}
          />
        }
      />
      <div className="min-h-0 flex-1">
        <TasksPage onOpenSettings={openSettings} />
      </div>
    </>
  )
}
