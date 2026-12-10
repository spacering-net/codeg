"use client"

/**
 * The window context an extension panel sends with its requests
 * (`PanelContext`): the workspace folder and the conversation this window
 * shows, as strings, both from the tab store's state at once
 * (`windowPlaceOf`): the folder `useActiveFolder` reports a commit later,
 * and the active tab's conversation. A switch to a tab of another folder
 * and conversation is one change, never a step with only one of them. A
 * draft tab without a folder (its folder id is the `0` placeholder) has no
 * folder here, and neither has chat mode (`useIsActiveChatMode`: a
 * conversation of a hidden chat folder, or a chat draft), whose folder
 * chrome is hidden: its conversation is still given. While the active
 * tab's folder is not among the folder details yet (a restore), there is
 * no context at all (`null`) rather than a guess. A declarative panel
 * also holds it at `/codeg/context` (`./declarative-panel/renderer`); an
 * iframe panel gets it in its `FrameContext`.
 */

import { createContext, createElement, useContext, useMemo } from "react"
import type { ReactNode } from "react"

import { useShallow } from "zustand/react/shallow"

import type { PanelContext } from "@/lib/extensions/types.gen"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useFolderTabsStore } from "@/stores/folder-tabs-store"
import { useTabStore, windowPlaceOf } from "@/stores/tab-store"

/** An id as the context carries it: only a real (positive) one. A draft
 *  tab without a folder marks it with `0`, which is no folder. */
function contextId(id: number | null | undefined): string | null {
  return id != null && Number.isFinite(id) && id > 0 ? String(id) : null
}

/** The context for an active folder and conversation id. */
export function panelContextOf(
  activeFolderId: number | null | undefined,
  conversationId: number | null | undefined
): PanelContext {
  return {
    folderId: contextId(activeFolderId),
    conversationId: contextId(conversationId),
  }
}

export interface ExtensionWindowPlace {
  /** The window's context; `null` while it is not known yet: the active
   *  tab's folder is not among the folder details yet (they load after the
   *  tabs are restored), so whether it is a chat folder is not known. */
  context: PanelContext | null
  /** Chat mode, from the same state as `context`. */
  chatMode: boolean
}

/** The window's context and whether it is in chat mode, at once. */
export function useExtensionWindowPlace(): ExtensionWindowPlace {
  // `windowPlaceOf` reads the folder-tabs mode: its changes render here too.
  useFolderTabsStore((state) => state.enabled)
  useFolderTabsStore((state) => state.scope)
  const place = useTabStore(useShallow(windowPlaceOf))
  const folderKind = useAppWorkspaceStore((state) => {
    if (place.folderId == null || place.folderId <= 0) return "none"
    const folder = state.allFolders.find((f) => f.id === place.folderId)
    if (folder) return folder.kind
    // Once the details are in, a folder not among them (one created since)
    // counts as a workspace folder.
    return state.foldersHydrated ? "unlisted" : "pending"
  })
  const chatMode = folderKind === "chat" || place.isChat
  const pending = folderKind === "pending" && !chatMode
  const context = useMemo(
    () =>
      pending
        ? null
        : panelContextOf(
            chatMode ? null : place.folderId,
            place.conversationId
          ),
    [pending, chatMode, place.folderId, place.conversationId]
  )
  return useMemo(() => ({ context, chatMode }), [context, chatMode])
}

/** The window's context (`ExtensionWindowPlace.context`). */
export function useExtensionPanelContext(): PanelContext | null {
  return useExtensionWindowPlace().context
}

const PanelShownContext = createContext<boolean | null>(null)

/**
 * Whether the extension panels below are on screen, for a mount point that
 * knows better than the declarative panel's own rule (a `page` panel
 * always, a `workspace` one while the aux tab of its key is the active
 * one): an aux tab's body says whether it is the tab shown, a sidebar view
 * that it shows. A declarative panel runs its actions, and takes a new
 * window context at `/codeg/context`, only while it is on screen.
 */
export function ExtensionPanelShownProvider({
  shown,
  children,
}: {
  shown: boolean
  children: ReactNode
}) {
  return createElement(PanelShownContext.Provider, { value: shown }, children)
}

/** See {@link ExtensionPanelShownProvider}; `null` without one. */
export function useExtensionPanelShown(): boolean | null {
  return useContext(PanelShownContext)
}
