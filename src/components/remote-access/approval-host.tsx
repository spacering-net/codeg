"use client"

/**
 * Puts pairing approvals in front of the person, one at a time, oldest
 * first, wherever they are working: every workspace and settings window of
 * the desktop, and a browser on codeg-server's direct access (the phone UI,
 * `/mobile`, included). Each window
 * shows the same queue; an answer given in one resolves the request
 * everywhere (the backend announces it).
 *
 * While the "Add device" dialog is open in this window, it answers requests
 * itself (it registers as an inline surface, see `approval-queue.ts`): those
 * of devices that scanned the direct-access code always, a relay device's
 * while it shows the relay tab. This dialog leaves those to it.
 *
 * Mounted once, in the root layout. Other routes (the pet, the computer-use
 * markers, the login page) stay out, as do remote-desktop windows and the app
 * inside the relay Shell — a paired device can never approve another.
 */

import { useState } from "react"
import { usePathname } from "next/navigation"

import { isMobileUiPath } from "@/lib/mobile-ui-path"
import { hasRemoteAccessUi } from "@/lib/remote-access/use-remote-access"

import { ApprovalDialog } from "./approval-dialog"
import {
  useApprovalQueue,
  useInlineApprovalSurfaceOpen,
} from "./approval-queue"

const ROUTES = ["/workspace", "/settings"]

/** Whether a window on `pathname` takes approvals. */
export function showsApprovals(pathname: string): boolean {
  if (isMobileUiPath(pathname)) return true
  const path = pathname.replace(/\/+$/, "") || "/"
  return ROUTES.some((p) => path === p || path.startsWith(`${p}/`))
}

function ApprovalQueue() {
  const { queue, markAnswered, setAside } = useApprovalQueue()
  const relayInline = useInlineApprovalSurfaceOpen("relay")
  const directInline = useInlineApprovalSurfaceOpen("direct")
  const shown = queue.filter((r) =>
    r.kind === "relay" ? !relayInline : !directInline
  )
  const head = shown[0]
  if (!head) return null
  return (
    <ApprovalDialog
      key={head.id}
      request={head}
      queued={shown.length - 1}
      onDecided={markAnswered}
      onManageDevices={setAside}
    />
  )
}

export function RemoteAccessApprovalHost() {
  const pathname = usePathname()
  const [enabled] = useState(hasRemoteAccessUi)
  if (!enabled || !showsApprovals(pathname ?? "")) return null
  return <ApprovalQueue />
}
