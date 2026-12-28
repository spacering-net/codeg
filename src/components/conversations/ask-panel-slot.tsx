"use client"

import { createContext, useCallback, useContext, type ReactNode } from "react"
import { MessageCircleQuestionMark } from "lucide-react"
import { useTranslations } from "next-intl"
import { Island } from "@/components/layout/island"
import {
  ResizableHandle,
  ResizablePanel,
  ResizablePanelGroup,
} from "@/components/ui/resizable"
import type { LinkedConversationKind } from "@/hooks/use-ask-conversations"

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
  kind: LinkedConversationKind
  parentId: number | null
  visible: boolean
  toggle: () => void
} | null>(null)

/** Reopen the same question even before its first message has a row. */
export function AskPanelToggle({
  conversationId,
  className,
}: {
  conversationId: number | null
  className: string
}) {
  const panel = useContext(AskPanelContext)
  const t = useTranslations("Folder")
  if (!panel || panel.parentId !== conversationId) return null
  const label =
    panel.kind === "check"
      ? t("checkConversations.title")
      : t("askConversations.title")
  return (
    <button
      type="button"
      title={label}
      aria-label={label}
      aria-pressed={panel.visible}
      className={className}
      onClick={panel.toggle}
    >
      <MessageCircleQuestionMark className="size-4" aria-hidden />
    </button>
  )
}

/** A check opened from inside an ask belongs in the same side panel. */
export const AskSourceContext = createContext<number | undefined>(undefined)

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
      className="min-h-0 flex-1"
    >
      <ResizablePanel id="ask-main" order={1} minSize={30}>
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
            className="stacked-ask"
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
