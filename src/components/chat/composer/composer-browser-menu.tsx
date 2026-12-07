"use client"

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import type { CSSProperties } from "react"
import { Bug, Camera, Globe, SquareDashedMousePointer, X } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
} from "@/components/ui/dropdown-menu"
import {
  deliverPageHandoff,
  reportPageHandoffFailure,
  type HandoffStrings,
} from "@/components/browser/browser-page-handoff"
import {
  useBrowserSurface,
  type BrowserSurfacePlacement,
} from "@/hooks/use-browser-surface"
import {
  browserPageCapture,
  browserPageConsole,
  browserPickCancel,
  browserPickElement,
} from "@/lib/browser/browser-api"
import type { PageHandoff } from "@/lib/browser/types"
import {
  releaseBrowserDrawerOwner,
  setBrowserDrawerOwner,
} from "@/lib/browser/browser-drawer-page"

/**
 * The composer's own "Browser" section: the same hand-offs the browser tab's
 * toolbar offers, reachable from the box the person is typing in — open a page,
 * point at an element, take a screenshot, send what the page printed.
 *
 * The page always lands back in the composer that asked for it, including the
 * assistant's, which is not a conversation tab and so is named by a key of its
 * own (`assistantComposerHandoffId`). A pick needs a live, visible page, which
 * is what `useBrowserSurface().withLivePage` arranges: it opens one on this
 * surface when there is none and hands back the backend tab id to act on.
 */

/** Where a hand-off goes: the composer's own address, plus the conversation
 *  tab to name when it has one (the assistant's box has none). */
export interface ComposerBrowserTarget {
  /** The composer this section delivers to — its tab id, or its own key. */
  id: string
  /** The conversation tab, when the composer is a conversation's. */
  tabId?: string
  /**
   * Where this box's pages live, when the box is not a conversation's: the
   * assistant's page has no file column of its own — the workspace's column sits
   * under it, off screen — so its pages go to the transcript's side panel, and
   * both the open row and an armed pick must ask for that panel rather than let
   * the route decide on a column nobody can see.
   */
  placement?: Exclude<BrowserSurfacePlacement, null>
}

/**
 * The hand-off address of an assistant's box. It outlives the box (the page
 * keys the composer by the assistant), so a page picked while the box is
 * replaced still lands in the one that is there — and in no other assistant's.
 */
export function assistantComposerHandoffId(agent: {
  uid?: string | null
  id: number | string
}): string {
  return `personal-agent:${agent.uid ?? agent.id}`
}

export interface ComposerBrowserHandoff {
  /** The built-in browser can run here right now. */
  available: boolean
  /** Where a page would go from here — null when it would go nowhere. */
  placement: BrowserSurfacePlacement
  /** A pick is armed on the page; the box is waiting for it. */
  picking: boolean
  openTab: () => void
  pick: () => void
  stopPicking: () => void
  screenshot: () => void
  sendConsole: () => void
}

/**
 * The actions and the "armed pick" bookkeeping, in one place for both boxes.
 *
 * Every path ends in a word: "sent", "gone" (no composer took it), or
 * "failed" (the page could not be reached) — a section that silently did
 * nothing would be worse than no section at all.
 */
export function useComposerBrowserHandoff(
  target: ComposerBrowserTarget | null
): ComposerBrowserHandoff {
  const surface = useBrowserSurface()
  const t = useTranslations("Browser.handoff")
  // What this box's pages go to, when it says so itself (the assistant's panel);
  // otherwise the route answers, as before.
  const prefer = target?.placement
  const [picking, setPicking] = useState(false)
  // The backend tab a pick is armed on — what Escape, the menu's own "stop"
  // and this hook going away all take the picker down with.
  const armed = useRef<string | null>(null)

  // The page this box asks for is drawn in the popup, and the popup's own
  // toolbar has to know whose page it is: with no conversation tab to address,
  // its "pick an element" would hand the element to whichever chat is on top —
  // the workspace's, not this box. Said here, where the box exists, and taken
  // back when it goes.
  const targetId = target?.id
  useEffect(() => {
    if (prefer !== "drawer" || !targetId) return
    setBrowserDrawerOwner(targetId)
    return () => releaseBrowserDrawerOwner(targetId)
  }, [prefer, targetId])

  const strings = useMemo<HandoffStrings>(
    () => ({ sent: t("sent"), gone: t("gone"), failed: t("failed") }),
    [t]
  )

  const deliver = useCallback(
    (handoff: PageHandoff, label: string, fileName: string) => {
      if (!target) return
      deliverPageHandoff(
        handoff,
        { label, fileName, tabId: target.tabId, targetTabId: target.id },
        strings
      )
    },
    [strings, target]
  )

  /** Act on a page this surface has (opening one if it must), saying so when
   *  there is nothing to act on. */
  const run = useCallback(
    async (
      action: (backendTabId: string) => unknown | Promise<unknown>
    ): Promise<void> => {
      try {
        const acted = await surface.withLivePage(
          action,
          prefer ? { prefer } : undefined
        )
        if (!acted) toast.error(strings.failed)
      } catch (error) {
        reportPageHandoffFailure(error, strings)
      }
    },
    [prefer, strings, surface]
  )

  const openTab = useCallback(() => {
    if (!target) return
    // `placement` null means the page would open nowhere at all; the drawer
    // itself answers null from `openPage` and is a perfectly good place.
    if (!prefer && !surface.placement) {
      toast.error(strings.failed)
      return
    }
    surface.openPage(undefined, prefer ? { prefer } : undefined)
  }, [prefer, strings.failed, surface, target])

  const pick = useCallback(() => {
    if (!target || picking) return
    setPicking(true)
    void (async () => {
      try {
        await run(async (backendTabId) => {
          armed.current = backendTabId
          try {
            const handoff = await browserPickElement(backendTabId)
            deliver(handoff, t("chipElement"), "element")
          } finally {
            armed.current = null
          }
        })
      } finally {
        setPicking(false)
      }
    })()
  }, [deliver, picking, run, t, target])

  const stopPicking = useCallback(() => {
    const backendTabId = armed.current
    if (!backendTabId) return
    // The pick resolves as cancelled through its own promise; this only asks
    // the page to take the highlight down.
    void browserPickCancel(backendTabId).catch(() => {
      /* the page may have gone already */
    })
  }, [])

  // Escape ends an armed pick even while the composer holds the focus: the
  // page's own key handler only sees keys the page was given, and the person
  // pressed it here, over the box that armed it.
  useEffect(() => {
    if (!picking) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return
      stopPicking()
    }
    window.addEventListener("keydown", onKeyDown, true)
    return () => window.removeEventListener("keydown", onKeyDown, true)
  }, [picking, stopPicking])

  // A pick outlives the menu — the person opened it, chose "pick", and the menu
  // closed — and the way out went with it. So an armed pick ends when this hook
  // does: the box unmounted, the conversation closed, another route took over.
  // Whoever holds this hook must stay mounted for as long as the box does.
  useEffect(() => {
    return () => {
      const backendTabId = armed.current
      if (!backendTabId) return
      void browserPickCancel(backendTabId).catch(() => {
        /* the tab may be going away with it */
      })
    }
  }, [])

  const screenshot = useCallback(() => {
    if (!target) return
    void run(async (backendTabId) => {
      const handoff = await browserPageCapture(backendTabId)
      deliver(handoff, t("chipScreenshot"), "screenshot")
    })
  }, [deliver, run, t, target])

  const sendConsole = useCallback(() => {
    if (!target) return
    void run(async (backendTabId) => {
      const handoff = await browserPageConsole(backendTabId, true)
      if (handoff.count === 0) {
        toast.info(t("noConsoleErrors"))
        return
      }
      deliver(handoff, t("chipConsole", { count: handoff.count }), "console")
    })
  }, [deliver, run, t, target])

  return {
    available: target !== null && surface.available,
    placement: surface.placement,
    picking,
    openTab,
    pick,
    stopPicking,
    screenshot,
    sendConsole,
  }
}

/**
 * The submenu itself. Rendered by `ComposerAddMenu` only where the built-in
 * browser can run and the box can take a page — and given the menu's own
 * hand-off, so the armed pick outlives this menu closing on the click that
 * armed it (the "+" keeps saying so until the page answers).
 */
export function ComposerBrowserSection({
  browser,
  submenuStyle,
}: {
  browser: ComposerBrowserHandoff
  submenuStyle?: CSSProperties
}) {
  const t = useTranslations("Browser.handoff")
  const tFiles = useTranslations("Folder.fileWorkspace")

  if (!browser.available) return null

  return (
    <DropdownMenuSub>
      <DropdownMenuSubTrigger>
        <Globe className="size-4" />
        {tFiles("newBrowserTab")}
      </DropdownMenuSubTrigger>
      <DropdownMenuSubContent
        className="min-w-52 overflow-y-auto"
        style={submenuStyle}
      >
        {browser.picking ? (
          <>
            <DropdownMenuLabel className="text-xs font-normal text-muted-foreground">
              {t("picking")}
            </DropdownMenuLabel>
            <DropdownMenuItem
              onSelect={() => browser.stopPicking()}
              title={t("pickingHint")}
            >
              <X className="size-4" />
              {t("pickingCancel")}
            </DropdownMenuItem>
          </>
        ) : (
          <>
            {/* "Open browser tab" is a top-level row in the menu now — one
                click, where people look for the browser by name. This submenu
                keeps what acts on a page that is already there. */}
            <DropdownMenuItem onSelect={() => browser.pick()}>
              <SquareDashedMousePointer className="size-4" />
              {t("pickElement")}
            </DropdownMenuItem>
            <DropdownMenuItem onSelect={() => browser.screenshot()}>
              <Camera className="size-4" />
              {t("screenshot")}
            </DropdownMenuItem>
            <DropdownMenuItem onSelect={() => browser.sendConsole()}>
              <Bug className="size-4" />
              {t("consoleErrors")}
            </DropdownMenuItem>
          </>
        )}
      </DropdownMenuSubContent>
    </DropdownMenuSub>
  )
}
