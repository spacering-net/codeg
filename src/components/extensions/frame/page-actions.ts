"use client"

/**
 * The live side of a page's header actions (API 1.3,
 * `contributes.panels[].actions`): the iframe shown as the extension page
 * while its port is open, and the state it gave its actions with
 * `ui/setPageAction`. The window's top-right chrome (`../page-actions`)
 * reads it to draw the buttons and sends `frame/action` through it.
 *
 * Kept per panel key (extension instance and panel) and only while the
 * page's frame is connected: connecting starts every action from the
 * default, and the frame being rebuilt, revoked or closed forgets it.
 * Window-local, never persisted.
 */

import { useSyncExternalStore } from "react"

import type { PanelKey } from "@/lib/extensions/types.gen"

/** One action's state, as `ui/setPageAction` left it. */
export interface PageActionState {
  /** The count on the button; `null`: none. */
  badge: number | null
  disabled: boolean
  /** A spinner in place of the icon, not clickable. */
  busy: boolean
}

/** Where every action starts. */
export const DEFAULT_PAGE_ACTION_STATE: PageActionState = {
  badge: null,
  disabled: false,
  busy: false,
}

/** What `ui/setPageAction` changes; a field left out keeps its value. */
export type PageActionPatch = Partial<PageActionState>

/** The page's connected frame. */
export interface PageFrame {
  /** The connected iframe's id. */
  frameId: string
  /** Sends `frame/action {id}` on its port. */
  send: (id: string) => void
  /** The actions it set, by id; absent ones are at the default. */
  states: ReadonlyMap<string, PageActionState>
}

const frames = new Map<PanelKey, PageFrame>()
const listeners = new Set<() => void>()

function changed(): void {
  for (const listener of [...listeners]) listener()
}

/** The page frame `frameId` of panel `key` is connected: its actions start
 *  from the default (a frame connected before it is forgotten). */
export function connectPageFrame(
  key: PanelKey,
  frameId: string,
  send: (id: string) => void
): void {
  frames.set(key, { frameId, send, states: new Map() })
  changed()
}

/** The page frame `frameId` of panel `key` is gone (rebuilt, revoked,
 *  closed): its actions' state goes with it. A newer frame is left alone. */
export function disconnectPageFrame(key: PanelKey, frameId: string): void {
  if (frames.get(key)?.frameId !== frameId) return
  frames.delete(key)
  changed()
}

/**
 * Applies `patch` to action `id` of panel `key`'s page frame `frameId`. A
 * badge of 0 is no badge. `false` when that frame is not the connected one.
 */
export function setPageActionState(
  key: PanelKey,
  frameId: string,
  id: string,
  patch: PageActionPatch
): boolean {
  const frame = frames.get(key)
  if (!frame || frame.frameId !== frameId) return false
  const current = frame.states.get(id) ?? DEFAULT_PAGE_ACTION_STATE
  const next: PageActionState = {
    badge:
      patch.badge === undefined
        ? current.badge
        : patch.badge === null || patch.badge === 0
          ? null
          : patch.badge,
    disabled: patch.disabled ?? current.disabled,
    busy: patch.busy ?? current.busy,
  }
  const states = new Map(frame.states)
  states.set(id, next)
  frames.set(key, { ...frame, states })
  changed()
  return true
}

/** Sends `frame/action {id}` to panel `key`'s page frame; `false` when it
 *  has none connected. */
export function sendPageAction(key: PanelKey, id: string): boolean {
  const frame = frames.get(key)
  if (!frame) return false
  frame.send(id)
  return true
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/** Panel `key`'s connected page frame, kept current; `null` while none is
 *  (or for a `null` key). */
export function usePageFrame(key: PanelKey | null): PageFrame | null {
  return useSyncExternalStore(
    subscribe,
    () => (key === null ? null : (frames.get(key) ?? null)),
    () => null
  )
}

/** Forgets every page frame (tests). */
export function resetPageFrames(): void {
  frames.clear()
  changed()
}
