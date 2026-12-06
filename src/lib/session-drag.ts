"use client"

/**
 * Pointer gesture that carries a sidebar conversation onto a session composer.
 *
 * Not HTML5 drag-and-drop. On the Tauri desktop the OS drop is consumed by the
 * native webview before WebKit dispatches a target-side `dragover`/`drop`, so
 * file-tree drag already has to commit from a native event plus coordinates
 * (see `aux-panel-file-tree-tab.tsx`). A pointer gesture resolves its target the
 * same way in every runtime — `elementFromPoint` — through one code path, and it
 * gets the per-frame target updates a live drop hint needs.
 *
 * The receiving composer is addressed *by element*, not by tab id: each mounted
 * `MessageInput` publishes an attribute on its root and registers its own insert
 * callback. `attachmentTabId` cannot serve as that identity — it is `null` for
 * the selection-ask composer and a context key for the canvas surface.
 */

import {
  acquireDragSelectionGuard,
  releaseDragSelectionGuard,
} from "@/lib/drag-selection-guard"
import { onActiveTransportChange } from "@/lib/transport"
import type { DbConversationSummary } from "@/lib/types"

/** Marks a composer root that accepts a dropped conversation. */
export const SESSION_DROP_COMPOSER_ATTR = "data-session-drop-composer"

/**
 * Movement before a press becomes a drag. Small enough to feel immediate, large
 * enough that a click and a double-click still resolve as clicks.
 */
const DRAG_THRESHOLD_PX = 6

export type SessionDropPoint = {
  clientX: number
  clientY: number
  element: Element
}

type DropReceiver = {
  insert: (conversation: DbConversationSummary, point: SessionDropPoint) => void
  canAccept?: () => boolean
}

/** The press that starts the gesture — a structural subset of a DOM/React event. */
export interface SessionDragPress {
  readonly button: number
  readonly pointerId: number
  readonly clientX: number
  readonly clientY: number
  readonly currentTarget?: Element | null
  /** `"mouse"` / `"pen"` / `"touch"`; absent in jsdom, treated as a mouse. */
  readonly pointerType?: string
  preventDefault?(): void
}

const receivers = new Map<Element, DropReceiver>()

/**
 * Called by a composer on mount; returns the unregister function.
 *
 * Element-keyed rather than tab-keyed so two composers on one tab (a split
 * pane, a canvas tile, a selection popover) each answer for their own box.
 */
export function registerSessionDropComposer(
  element: Element,
  receiver: DropReceiver
): () => void {
  receivers.set(element, receiver)
  return () => {
    if (receivers.get(element) !== receiver) return
    receivers.delete(element)
    if (hoveredComposer === element) activeDrag?.cancel()
  }
}

// -- hovered-target store -----------------------------------------------------
//
// The drop hint is per instance: only the composer under the pointer shows it.
// A window event would either wake every composer on each frame or need a tab
// id to filter by, and the tab id is exactly what this module does not have.
// A one-value store keeps it to a single comparison per composer.

let hoveredComposer: Element | null = null
const targetListeners = new Set<() => void>()

function setHoveredComposer(next: Element | null): void {
  if (hoveredComposer === next) return
  hoveredComposer = next
  for (const listener of targetListeners) listener()
}

export function subscribeSessionDropTarget(listener: () => void): () => void {
  targetListeners.add(listener)
  return () => {
    targetListeners.delete(listener)
  }
}

/** The composer element currently under a session drag, if any. */
export function getSessionDropTarget(): Element | null {
  return hoveredComposer
}

function getReceiver(element: Element | null): DropReceiver | undefined {
  if (!element?.isConnected) return
  const receiver = receivers.get(element)
  return receiver?.canAccept?.() === false ? undefined : receiver
}

// -- floating preview ---------------------------------------------------------

let previewEl: HTMLElement | null = null

function ensurePreview(label: string): HTMLElement {
  if (previewEl?.isConnected) {
    previewEl.textContent = label
    return previewEl
  }
  const el = document.createElement("div")
  el.setAttribute("aria-hidden", "true")
  // The source row is 2rem tall and stays put, so the cursor needs its own
  // feedback while it travels to a composer that may sit in another pane.
  el.className = [
    "pointer-events-none fixed z-[100] max-w-[16rem] truncate",
    "rounded-full border border-border bg-popover px-2.5 py-1",
    "text-[0.75rem] text-popover-foreground shadow-md",
    "-translate-y-1/2 translate-x-3 opacity-90",
  ].join(" ")
  el.textContent = label
  document.body.appendChild(el)
  previewEl = el
  return el
}

function movePreview(clientX: number, clientY: number): void {
  if (!previewEl) return
  previewEl.style.left = `${clientX}px`
  previewEl.style.top = `${clientY}px`
}

function removePreview(): void {
  previewEl?.remove()
  previewEl = null
}

// -- click suppression --------------------------------------------------------

let clearPendingClick: (() => void) | null = null

// Escape can end the drag long before the user lets go. Keep protection for
// that pointer's release until it clicks, is cancelled, or starts a new press.
function suppressReleaseClick(pointerId: number): void {
  clearPendingClick?.()
  const listeners = new AbortController()
  const options = { capture: true, signal: listeners.signal }
  let released = false
  let doubleClickTarget: EventTarget | null = null
  const clear = () => {
    listeners.abort()
    clearPendingClick = null
  }
  clearPendingClick = clear
  window.addEventListener(
    "pointerup",
    (event) => {
      if (event.pointerId === pointerId) released = true
    },
    options
  )
  window.addEventListener(
    "pointerdown",
    (event) => {
      if (released || event.pointerId === pointerId) clear()
    },
    options
  )
  window.addEventListener(
    "pointercancel",
    (event) => {
      if (event.pointerId === pointerId) clear()
    },
    options
  )
  window.addEventListener(
    "click",
    (event) => {
      // Keyboard activation has detail=0. Safari can send a MouseEvent here.
      if (!released || event.detail === 0) return
      if ("pointerId" in event && event.pointerId !== pointerId) return
      event.preventDefault()
      event.stopPropagation()
      // Browsers dispatch dblclick separately even if click was prevented.
      if (event.detail === 2) doubleClickTarget = event.target
      else clear()
    },
    options
  )
  window.addEventListener(
    "dblclick",
    (event) => {
      if (!doubleClickTarget || event.target !== doubleClickTarget) return
      event.preventDefault()
      event.stopPropagation()
      clear()
    },
    options
  )
}

// -- the gesture --------------------------------------------------------------

let activeDrag: {
  conversationId: number
  source: Element | null
  cancel: () => void
} | null = null

/** Cancel as soon as a delete arrives, before React removes the source row. */
export function cancelSessionDragForConversation(conversationId: number): void {
  if (activeDrag?.conversationId === conversationId) activeDrag.cancel()
}

/** React ref cleanup runs immediately when the virtual list removes this row. */
export function sessionDragSourceRef(source: Element | null) {
  if (!source) return
  return () => {
    if (activeDrag?.source === source) activeDrag.cancel()
  }
}

export interface SessionDragOptions {
  conversation: DbConversationSummary
  /** The pointer press that starts the gesture. */
  press: SessionDragPress
  /** Floating-preview text, already localized/derived by the caller. */
  label: string
  /** Reports the outcome after tearing down the gesture. */
  onSettled?: (outcome: "dropped" | "cancelled") => void
}

/**
 * Starts a session drag from a pointer press on a conversation row.
 *
 * Returns immediately; listeners live on `window` until release, cancel, or
 * Escape. Every exit path tears them down, including a pointer that is never
 * released.
 */
export function beginSessionDrag({
  conversation,
  press,
  label,
  onSettled,
}: SessionDragOptions): void {
  if (typeof window === "undefined" || activeDrag) return
  if (press.button !== 0 || press.pointerType === "touch") return
  if (!Number.isSafeInteger(conversation.id) || conversation.id <= 0) return

  const source = press.currentTarget ?? null
  const sourceId = source?.getAttribute("data-session-drag-source")
  const sourceIsLive = () =>
    !source ||
    (source.isConnected &&
      source.getAttribute("data-session-drag-source") === sourceId)
  if (!sourceIsLive()) return
  // Keep the editor's focus and selection while the button is held. Canceling
  // pointerdown's default action still allows the row's click and double-click.
  press.preventDefault?.()
  const pointerId = press.pointerId
  const startX = press.clientX
  const startY = press.clientY
  let started = false
  const listeners = new AbortController()
  const options = { capture: true, signal: listeners.signal }
  const drag = {
    conversationId: conversation.id,
    source,
    cancel: () => finish("cancelled"),
  }
  activeDrag = drag
  const unsubscribe = onActiveTransportChange(drag.cancel)

  function finish(outcome?: "dropped" | "cancelled") {
    if (activeDrag !== drag) return
    activeDrag = null
    listeners.abort()
    unsubscribe()
    setHoveredComposer(null)
    removePreview()
    if (started) {
      releaseDragSelectionGuard({ preserveSelection: true })
    }
    if (outcome) onSettled?.(outcome)
  }

  function targetWasLost(): boolean {
    return (
      hoveredComposer !== null &&
      (!getReceiver(hoveredComposer) ||
        getComputedStyle(hoveredComposer).visibility === "hidden")
    )
  }

  window.addEventListener(
    "pointermove",
    (event) => {
      if (event.pointerId !== pointerId) return
      if (event.buttons === 0 || !sourceIsLive() || targetWasLost()) {
        drag.cancel()
        return
      }
      const { clientX, clientY } = event
      if (!started) {
        if (Math.hypot(clientX - startX, clientY - startY) < DRAG_THRESHOLD_PX)
          return
        started = true
        suppressReleaseClick(pointerId)
        acquireDragSelectionGuard()
        ensurePreview(label)
      }
      movePreview(clientX, clientY)
      const hit = document.elementFromPoint(clientX, clientY)
      const target = hit?.closest(`[${SESSION_DROP_COMPOSER_ATTR}]`) ?? null
      setHoveredComposer(getReceiver(target) ? target : null)
    },
    options
  )

  window.addEventListener(
    "pointerup",
    (event) => {
      if (event.pointerId !== pointerId) return
      if (!started) return finish()
      if (!sourceIsLive() || targetWasLost()) return drag.cancel()

      const { clientX, clientY } = event
      const element = document.elementFromPoint(clientX, clientY)
      if (!element) return drag.cancel()
      const receiver = getReceiver(
        element.closest(`[${SESSION_DROP_COMPOSER_ATTR}]`)
      )
      if (!receiver) return drag.cancel()
      // A receiver can change focus, unmount a pane, or throw. Clear the gesture
      // before handing it the drop, while preserving the editor's selection.
      finish("dropped")
      receiver.insert(conversation, { clientX, clientY, element })
    },
    options
  )

  window.addEventListener(
    "pointercancel",
    (event) => {
      if (event.pointerId === pointerId) drag.cancel()
    },
    options
  )
  window.addEventListener(
    "keydown",
    (event) => {
      if (event.key !== "Escape") return
      if (started) {
        event.preventDefault()
        event.stopPropagation()
      }
      drag.cancel()
    },
    options
  )
  window.addEventListener("blur", drag.cancel, { signal: listeners.signal })
}

/** Test seam: forget an in-flight gesture and any registered receivers. */
export function resetSessionDragForTests(): void {
  activeDrag?.cancel()
  clearPendingClick?.()
  hoveredComposer = null
  receivers.clear()
  targetListeners.clear()
  removePreview()
}
