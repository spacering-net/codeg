"use client"

/**
 * Puts pairing approvals in front of the person, one at a time, oldest
 * first, wherever they are working: every workspace and settings window of
 * the desktop, and a browser on codeg-server's direct access. Each window
 * shows the same queue; an answer given in one resolves the request
 * everywhere (the backend announces it).
 *
 * Mounted once, in the root layout. Other routes (the pet, the computer-use
 * markers, the login page) stay out, as do remote-desktop windows and the app
 * inside the relay Shell — a paired device can never approve another.
 */

import { useState } from "react"
import { usePathname } from "next/navigation"

import {
  hasRemoteAccessUi,
  useRelayApprovals,
} from "@/lib/remote-access/use-remote-access"

import { ApprovalDialog } from "./approval-dialog"

const ROUTES = ["/workspace", "/settings"]

/** Whether a window on `pathname` takes approvals. */
export function showsApprovals(pathname: string): boolean {
  const path = pathname.replace(/\/+$/, "") || "/"
  return ROUTES.some((p) => path === p || path.startsWith(`${p}/`))
}

function ApprovalQueue() {
  const requests = useRelayApprovals()
  /** Answered here: hidden at once, before the backend's resolution
   *  arrives. */
  const [answered, setAnswered] = useState<ReadonlySet<string>>(() => new Set())
  /** Set aside while the person makes room in the device list (the dialog
   *  would block it). Back as soon as a relay has room for the device. */
  const [deferred, setDeferred] = useState<ReadonlySet<string>>(() => new Set())
  const queue = requests.filter(
    (r) => !answered.has(r.id) && !(r.noCapacity && deferred.has(r.id))
  )
  const head = queue[0]
  if (!head) return null
  return (
    <ApprovalDialog
      key={head.id}
      request={head}
      queued={queue.length - 1}
      onDecided={(id) => setAnswered((prev) => new Set(prev).add(id))}
      onManageDevices={(id) => setDeferred((prev) => new Set(prev).add(id))}
    />
  )
}

export function RemoteAccessApprovalHost() {
  const pathname = usePathname()
  const [enabled] = useState(hasRemoteAccessUi)
  if (!enabled || !showsApprovals(pathname ?? "")) return null
  return <ApprovalQueue />
}
