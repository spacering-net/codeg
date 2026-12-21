"use client"

import { useTranslations } from "next-intl"

import { TaskSettingsPage } from "@/components/tasks/task-settings-dialog"

import type { MobileView } from "../mobile-location"
import { useMobileNavigator } from "../mobile-navigator"
import { MobileTopBar } from "../mobile-top-bar"

type TaskSettingsView = Extract<MobileView, { v: "task-settings" }>

/**
 * The to-do tasks' settings as a pushed screen (plan §6.5, seam S5): the
 * desktop dialog's own body, on the scope the tasks page was showing.
 * Saving or cancelling goes back.
 */
export function MobileTaskSettingsScreen({ view }: { view: TaskSettingsView }) {
  const t = useTranslations("Tasks")
  const nav = useMobileNavigator()
  return (
    <>
      <MobileTopBar title={t("settingsTitle")} onBack={nav.back} />
      <div className="min-h-0 flex-1 overflow-y-auto px-4 pt-3">
        <TaskSettingsPage
          folderId={view.folderId === "global" ? null : view.folderId}
          onClose={nav.back}
        />
      </div>
    </>
  )
}
