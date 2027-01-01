"use client"

import { createContext, useCallback, useContext, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { Island } from "@/components/layout/island"
import {
  ResizableHandle,
  ResizablePanel,
  ResizablePanelGroup,
} from "@/components/ui/resizable"
import type {
  CollabRequest,
  DelegationRequest,
} from "@/components/message/session-viewer-host-context"
import { cn } from "@/lib/utils"

// On a touch screen with a mouse, disabling the panels during a drag
// sends a mouse pointerleave that the splitter mistakes for touch-up.
// Inherit hit testing so a modal can still block the whole group.
export const ASK_TOUCH_RESIZE_CLASS =
  "any-pointer-coarse:[&>[data-panel]]:[pointer-events:inherit]!"

/**
 * The editor and rail scale with the interface. At 100% zoom the rail
 * uses ~42px of a 320px column. Leaving the total at 320px at 125% zoom
 * would give the text field about one character.
 *
 * Measure the space with both gaps reserved, before deciding whether to
 * show the right column. Otherwise removing its gap could bring it back.
 */
export function resolveAskColumns({
  width,
  sidebarMin,
  gap,
  zoom,
  auxMin,
  auxMax,
  centerMin,
}: {
  width: number
  sidebarMin: number
  gap: number
  zoom: number
  auxMin: number
  auxMax: number
  centerMin: number
}) {
  const ask = Math.max(auxMin, (320 * zoom) / 100)
  const main = Math.max(centerMin, ask)
  const minimum = (sidebarMin > 0 ? sidebarMin + gap : 0) + main + gap + ask
  if (ask > auxMax || (width > 0 && width < minimum)) return null
  return { main, ask }
}

export const AskPanelContext = createContext<{
  container: HTMLElement
  onBack?: () => void
} | null>(null)

/** A check opened from inside an ask belongs in the same side panel. */
export const AskSourceContext = createContext<number | undefined>(undefined)

/** Only the message navigator opts into the dock. Transcript rows keep
 * their own viewer host, including for the agents of an agent. */
export type NavSubAgent = CollabRequest | DelegationRequest

export const OpenNavSubAgentContext = createContext<
  ((agent: NavSubAgent) => void) | null
>(null)

export function AskPanelSlot() {
  const container = useContext(AskPanelContext)?.container
  // A stable ref keeps resize renders from moving a focused editor. Detach
  // on collapse so a kept conversation doesn't retain the old layout tree.
  const attach = useCallback(
    (slot: HTMLDivElement | null) => {
      if (!slot || !container) return
      slot.appendChild(container)
      return () => {
        if (container.parentNode === slot) container.remove()
      }
    },
    [container]
  )
  if (!container) return null
  return <div className="h-full min-h-0 min-w-0 overflow-hidden" ref={attach} />
}

/** Where two columns would be too narrow, give the question a row in
 * the page so both editors remain reachable.
 * The main panel keeps its identity when the second row comes and goes. */
export function StackedAskPanel({
  open,
  island = false,
  children,
}: {
  open: boolean
  island?: boolean
  children: ReactNode
}) {
  const t = useTranslations("Folder.askConversations")
  const panel = useContext(AskPanelContext)
  const shown = open && panel != null
  return (
    <ResizablePanelGroup
      direction="vertical"
      autoSaveId="workspace:stacked-ask"
      className={cn(
        "min-h-0 min-w-0 flex-1",
        shown && "stacked-ask",
        shown && ASK_TOUCH_RESIZE_CLASS
      )}
    >
      <ResizablePanel
        id="ask-main"
        order={1}
        minSize={30}
        defaultSize={shown ? 52 : 100}
      >
        {children}
      </ResizablePanel>
      {shown && (
        <>
          <ResizableHandle
            aria-label={t("resize")}
            title={t("resize")}
            variant={island ? "gap" : "line"}
            className={
              island
                ? "before:bg-muted-foreground/35"
                : "data-[panel-group-direction=vertical]:h-2"
            }
          >
            {!island && (
              <span className="z-10 h-1 w-8 rounded-full bg-muted-foreground/50" />
            )}
          </ResizableHandle>
          <ResizablePanel
            id="ask-linked"
            order={2}
            defaultSize={48}
            minSize={30}
          >
            {island ? (
              <Island className="h-full">
                <AskPanelSlot />
              </Island>
            ) : (
              <AskPanelSlot />
            )}
          </ResizablePanel>
        </>
      )}
    </ResizablePanelGroup>
  )
}
