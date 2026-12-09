"use client"

/**
 * The launches waiting for an iframe panel in this window (`ui/launchPanel`,
 * `codeg.launchPanel`): the panel's `launch` value, under a new id, until
 * the frame of the host the launch opened takes it — the panel in that
 * placement where a launch opens it (the side panel's tab, the extension
 * page; `launchTarget`), not the same panel shown elsewhere — in
 * `frame/ready` when the frame connects after the launch, in a
 * `frame/context` when it is connected already. A launch is taken once; a
 * newer launch of the same panel and placement replaces one not taken yet.
 * Window-local, never persisted.
 */

import { useSyncExternalStore } from "react"

import type {
  FrameLaunch,
  PanelKey,
  PanelPlacement,
} from "@/lib/extensions/types.gen"

const pending = new Map<string, FrameLaunch>()
const listeners = new Set<() => void>()

function changed(): void {
  for (const listener of [...listeners]) listener()
}

function newLaunchId(): string {
  if (typeof crypto !== "undefined" && "randomUUID" in crypto) {
    return crypto.randomUUID()
  }
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`
}

function slot(key: PanelKey, placement: PanelPlacement): string {
  return `${placement} ${key}`
}

/** Leaves `data` for the frame of panel `key` opened in `placement`, under
 *  a new id. */
export function postFrameLaunch(
  key: PanelKey,
  placement: PanelPlacement,
  data: unknown
): FrameLaunch {
  const launch: FrameLaunch = { id: newLaunchId(), data }
  pending.set(slot(key, placement), launch)
  changed()
  return launch
}

/** Drops the panel's launch when it is still `launch` (the open failed). */
export function dropFrameLaunch(
  key: PanelKey,
  placement: PanelPlacement,
  launch: FrameLaunch
): void {
  if (pending.get(slot(key, placement)) !== launch) return
  pending.delete(slot(key, placement))
  changed()
}

/** Takes the launch waiting for panel `key` in `placement`, if any (it is
 *  gone afterwards). */
export function takeFrameLaunch(
  key: PanelKey,
  placement: PanelPlacement
): FrameLaunch | null {
  const launch = pending.get(slot(key, placement)) ?? null
  if (launch) {
    pending.delete(slot(key, placement))
    changed()
  }
  return launch
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/** The launch waiting for panel `key` in `placement`, kept current; none
 *  for a `null` placement (a host no launch opens). */
export function usePendingFrameLaunch(
  key: PanelKey,
  placement: PanelPlacement | null
): FrameLaunch | null {
  return useSyncExternalStore(
    subscribe,
    () => (placement ? (pending.get(slot(key, placement)) ?? null) : null),
    () => null
  )
}

/** Forgets every waiting launch (tests). */
export function resetFrameLaunches(): void {
  pending.clear()
  changed()
}
