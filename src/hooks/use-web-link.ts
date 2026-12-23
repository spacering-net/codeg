"use client"

import { useSyncExternalStore } from "react"

import { isNativeShell } from "@/lib/transport/detect"
import {
  getWebLinkServerSnapshot,
  getWebLinkSnapshot,
  subscribeWebConnection,
} from "@/lib/transport/web-connection-store"
import type { WebLink } from "@/lib/transport/web-transport"

/** The link to the server: always up on the desktop, whose pages have none. */
export function useWebLink(): WebLink {
  return useSyncExternalStore(
    subscribeWebConnection,
    getWebLinkSnapshot,
    getWebLinkServerSnapshot
  )
}

/**
 * Whether nothing can be sent right now: the link is down, or — in the
 * mobile app, which shows a page before its computer is reached — not up
 * yet.
 */
export function isWebLinkDown(link: WebLink): boolean {
  if (link.state !== "connected") return true
  return link.opening && isNativeShell()
}

function isDownNow(): boolean {
  return isWebLinkDown(getWebLinkSnapshot())
}

/** {@link isWebLinkDown} of the link right now; renders again only when that
 *  changes. */
export function useWebLinkDown(): boolean {
  return useSyncExternalStore(subscribeWebConnection, isDownNow, () => false)
}
