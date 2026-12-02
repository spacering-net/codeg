"use client"

/** A document's right-click (a long press on touch) in the output tab, as
 *  the file tree's row has it: open it here, with its default app, in the
 *  file manager or VS Code; copy its paths or the file itself; download it
 *  where it lives on another machine.
 *
 *  No "open in terminal": the terminal panel is the conversations page's,
 *  hidden on this one — a terminal opened from here would not be seen. */

import type { ReactElement } from "react"
import { useTranslations } from "next-intl"
import { FolderClosed } from "lucide-react"
import { toast } from "sonner"

import { FileTreeCopySubContent } from "@/components/layout/file-tree-copy-menu"
import { systemFileManagerLabelKey } from "@/components/message/file-reference-actions"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger,
} from "@/components/ui/context-menu"
import { VSCodeIcon } from "@/components/vscode-icon"
import {
  downloadWorkspaceFile,
  isWorkspaceFileApiAvailable,
  openInCode,
  WORKSPACE_DOWNLOAD_CANCELLED,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { joinFsPath } from "@/lib/path-utils"
import {
  isLocalDesktop,
  isRemoteDesktopWindow,
  openLocalFile,
  revealItemInDir,
} from "@/lib/platform"

import { baseName } from "./outcome"

/** `children` — one element, taking the trigger's handlers and ref. `path`
 *  is relative to `workdir`, `/`-separated; without `workdir` it can only
 *  be opened here. */
export function DocMenu({
  path,
  workdir,
  onOpen,
  children,
}: {
  path: string
  workdir: string | null
  onOpen: () => void
  children: ReactElement
}) {
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>{children}</ContextMenuTrigger>
      <ContextMenuContent data-pa-output-doc-menu={path}>
        <DocMenuItems path={path} workdir={workdir} onOpen={onOpen} />
      </ContextMenuContent>
    </ContextMenu>
  )
}

/** The menu's body: mounted only while it is open, so a row pays for no
 *  translator until then. */
function DocMenuItems({
  path,
  workdir,
  onOpen,
}: {
  path: string
  workdir: string | null
  onOpen: () => void
}) {
  const t = useTranslations("Folder.fileTreeTab")
  const tCommon = useTranslations("Folder.common")
  const tFile = useTranslations("Folder.chat.fileActions")
  const name = baseName(path)
  const absolute = workdir ? joinFsPath(workdir, path) : null
  // The file is on this machine: the system's own apps can reach it.
  const local = isLocalDesktop()

  const attempt = (work: () => Promise<unknown>, failed: string) => {
    void work().catch((error) =>
      toast.error(failed, { description: toErrorMessage(error) })
    )
  }

  const download = () => {
    if (!workdir) return
    attempt(
      async () => {
        const result = await downloadWorkspaceFile(workdir, path, name)
        // The browser's download manager shows its own progress; only the
        // remote-desktop save dialog has an outcome to tell.
        if (result.status === "started") return
        if (result.status === WORKSPACE_DOWNLOAD_CANCELLED) return
        if (result.savedPath) {
          toast.success(tFile("downloadSaved", { name }), {
            description: result.savedPath,
          })
        }
      },
      tFile("downloadFailed", { name })
    )
  }

  return (
    <>
      <ContextMenuItem onSelect={onOpen}>{tCommon("openFile")}</ContextMenuItem>
      {absolute ? (
        <>
          {local ? (
            <ContextMenuItem
              onSelect={() =>
                attempt(() => openLocalFile(absolute), tFile("openFailed"))
              }
            >
              {tFile("openWithDefaultApp")}
            </ContextMenuItem>
          ) : null}
          <ContextMenuSub>
            <ContextMenuSubTrigger>{t("openIn")}</ContextMenuSubTrigger>
            <ContextMenuSubContent className="w-max min-w-0">
              <ContextMenuItem
                className="gap-1.5 px-3"
                disabled={!local}
                onSelect={() =>
                  attempt(
                    () => revealItemInDir(absolute),
                    t("toasts.openDirectoryFailed")
                  )
                }
              >
                <FolderClosed />
                {t(systemFileManagerLabelKey())}
              </ContextMenuItem>
              {/* Run on the host that owns the path: from a remote-desktop
                  window it would open on the far machine. */}
              <ContextMenuItem
                className="gap-1.5 px-3"
                disabled={isRemoteDesktopWindow()}
                onSelect={() =>
                  attempt(
                    () => openInCode(absolute),
                    t("toasts.openInCodeFailed")
                  )
                }
              >
                <VSCodeIcon />
                {t("openInCode")}
              </ContextMenuItem>
            </ContextMenuSubContent>
          </ContextMenuSub>
          <ContextMenuSub>
            <ContextMenuSubTrigger>{t("copy")}</ContextMenuSubTrigger>
            <FileTreeCopySubContent
              name={name}
              relativePath={path}
              absolutePath={absolute}
              kind="file"
              remote={!local}
            />
          </ContextMenuSub>
          {isWorkspaceFileApiAvailable() ? (
            <ContextMenuItem onSelect={download}>
              {t("download")}
            </ContextMenuItem>
          ) : null}
        </>
      ) : null}
    </>
  )
}
