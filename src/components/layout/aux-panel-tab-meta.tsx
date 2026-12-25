"use client"

import { useCallback, type ReactNode } from "react"
import {
  CircleDot,
  Folder,
  FolderPen,
  GitCommit,
  GitPullRequestArrow,
  ListTodo,
  Puzzle,
  ReceiptText,
  Zap,
  type LucideIcon,
} from "lucide-react"
import { useTranslations } from "next-intl"
import type { AuxPanelTab, AuxTabKey } from "@/contexts/aux-panel-context"
import { useActiveProjectFolderId } from "@/hooks/use-active-project-folder"
import { isAuxPanelTab } from "@/lib/aux-panel-tab-order"
import { useFolderForgeProvider } from "@/lib/forge-provider-cache"
import type { ExtensionAuxTab } from "@/components/extensions/aux-tabs"
import { ExtensionIcon } from "@/components/extensions/extension-icon"

// Icon for every aux tab. The desktop rail and the mobile tab row both map the
// stored order (see `aux-panel-tab-order.ts`) over these, so the two surfaces
// can never drift.
// The work tabs wear the left sidebar's own glyphs for the same pages
// (automations, to-dos) and the repository panel's state glyphs for an open
// issue and an open pull request.
const TAB_ICONS: Record<AuxPanelTab, LucideIcon> = {
  session_details: ReceiptText,
  file_tree: Folder,
  changes: FolderPen,
  git_log: GitCommit,
  automations: Zap,
  tasks: ListTodo,
  issues: CircleDot,
  pull_requests: GitPullRequestArrow,
}
// The three folder-content tabs share one label namespace (Folder.auxPanel.tabs);
// session details resolves from its own (Folder.sessionDetails.menuLabel), and
// the work tabs are named exactly as the pages they mirror. The value type is
// the literal key union so next-intl's typed `t()` accepts it.
const FOLDER_TAB_LABEL_KEY: Record<
  "file_tree" | "changes" | "git_log",
  "files" | "changes" | "commits"
> = {
  file_tree: "files",
  changes: "changes",
  git_log: "commits",
}

export function useAuxTabMetadata(
  showForge: boolean,
  extensionTabByKey: ReadonlyMap<AuxTabKey, ExtensionAuxTab>
) {
  const t = useTranslations("Folder.auxPanel.tabs")
  const tDetails = useTranslations("Folder.sessionDetails")
  const tAutomations = useTranslations("Automations")
  const tTasks = useTranslations("Tasks")
  const tForge = useTranslations("Forge")
  const projectFolderId = useActiveProjectFolderId()
  const forgeProvider = useFolderForgeProvider(
    showForge ? projectFolderId : null
  )

  const tabLabel = useCallback(
    (tab: AuxTabKey) => {
      if (!isAuxPanelTab(tab)) return extensionTabByKey.get(tab)?.label ?? ""
      switch (tab) {
        case "session_details":
          return tDetails("menuLabel")
        case "automations":
          return tAutomations("title")
        case "tasks":
          return tTasks("title")
        case "issues":
          return tForge("tabIssues")
        case "pull_requests":
          return tForge(
            forgeProvider === "gitlab" || forgeProvider === "cnb"
              ? "tabMrs"
              : "tabPrs"
          )
        default:
          return t(FOLDER_TAB_LABEL_KEY[tab])
      }
    },
    [
      t,
      tDetails,
      tAutomations,
      tTasks,
      tForge,
      forgeProvider,
      extensionTabByKey,
    ]
  )

  // The built-in tabs' glyphs, or the image / lucide name an extension's
  // panel declares.
  const tabIcon = useCallback(
    (tab: AuxTabKey, className: string): ReactNode => {
      if (isAuxPanelTab(tab)) {
        const Icon = TAB_ICONS[tab]
        return <Icon className={className} />
      }
      const extensionTab = extensionTabByKey.get(tab)
      if (!extensionTab) return <Puzzle className={className} />
      return (
        <ExtensionIcon
          icon={extensionTab.icon}
          extension={extensionTab.extension}
          fallback={Puzzle}
          className={className}
        />
      )
    },
    [extensionTabByKey]
  )

  return { tabLabel, tabIcon }
}
