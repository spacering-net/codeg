"use client"

import { useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

import { parseMobileLocation } from "./mobile-location"
import { useMobileNavigator } from "./mobile-navigator"

/**
 * The phone's side of `DeepLinkBootstrap`: `?folderId=X&conversationId=Y`
 * (a notification's link, `codeg://session/…` forwarded to a browser, an
 * address carried over from the workspace) opens that conversation as the
 * pushed screen. Runs once, when the lists the link is checked against are in
 * — by then every bridge that reads its own parameter off the address on
 * mount (`pa`, `harness`) has done so, so taking the address over here loses
 * nothing.
 */
export function MobileDeepLink() {
  const t = useTranslations("Mobile")
  const { push, replace } = useMobileNavigator()
  const foldersHydrated = useAppWorkspaceStore((s) => s.foldersHydrated)
  const conversationsLoading = useAppWorkspaceStore(
    (s) => s.conversationsLoading
  )
  // The link, read as the page arrives: switching tabs before the lists are
  // in rewrites the address without it.
  const [link] = useState(() => {
    if (typeof window === "undefined") return null
    const params = new URLSearchParams(window.location.search)
    const rawConversationId = params.get("conversationId")
    if (rawConversationId == null) return null
    if (params.get("v") != null) return null // a phone address already
    return { rawFolderId: params.get("folderId"), rawConversationId }
  })
  const ranRef = useRef(false)

  useEffect(() => {
    if (ranRef.current || link === null) return
    if (!foldersHydrated || conversationsLoading) return
    ranRef.current = true
    const { rawFolderId, rawConversationId } = link
    // A screen opened while the lists loaded stays: the link opens above it,
    // and a link that leads nowhere leaves it be. On a tab root, the link's
    // parameters still in the address go with the outcome.
    const screenOpen = () =>
      parseMobileLocation(window.location.search).view !== null
    const giveUp = () => {
      if (!screenOpen()) replace(null)
    }

    void (async () => {
      const folderId = rawFolderId ? Number(rawFolderId) : null
      const conversationId = Number(rawConversationId)
      if (!Number.isSafeInteger(conversationId) || conversationId <= 0) {
        giveUp()
        return
      }
      const store = useAppWorkspaceStore.getState()
      if (
        folderId != null &&
        Number.isSafeInteger(folderId) &&
        !store.folders.some((f) => f.id === folderId)
      ) {
        try {
          await store.addFolderToWorkspaceById(folderId)
        } catch (err) {
          console.error("[MobileDeepLink] open folder failed:", err)
        }
      }
      const found = useAppWorkspaceStore
        .getState()
        .conversations.some((c) => c.id === conversationId)
      if (!found) {
        toast.error(t("linkNotFound"))
        giveUp()
        return
      }
      const view = { v: "conv", id: conversationId } as const
      if (screenOpen()) push(view)
      else replace(view)
    })()
  }, [link, foldersHydrated, conversationsLoading, push, replace, t])

  return null
}
