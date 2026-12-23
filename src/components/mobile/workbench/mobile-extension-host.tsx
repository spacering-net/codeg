"use client"

import { useEffect } from "react"

import {
  ExtensionPages,
  useExtensionPages,
} from "@/components/extensions/extension-page"
import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import { WorkbenchRoutePage } from "@/components/workbench/workbench-content"
import { cn } from "@/lib/utils"
import { useExtensionsStore } from "@/stores/extensions-store"

import type { MobileView } from "../mobile-location"
import { MobileWorkbenchPageBar } from "./mobile-workbench-screen"

/**
 * The extensions' pages on the phone: the screen a page view of the
 * `extension` route shows, mounted for as long as the phone UI is — so a
 * page whose extension keeps it alive (`keepPagesAlive`) is still there,
 * hidden, after ←. With no page open or kept it draws nothing.
 *
 * On screen by the address, not by the route (as `MobileWorkbenchScreen`).
 * The page comes back from the address too (a reload, the browser's
 * forward): until the store's target is the address's, nothing is shown
 * rather than the page left last.
 */
export function MobileExtensionHost({
  view,
  className,
}: {
  view: MobileView | null
  className?: string
}) {
  const shown = view?.v === "page" && view.route === "extension"
  const ext = shown ? view.ext : null
  useEffect(() => {
    if (ext === null) return
    if (useExtensionsStore.getState().pageTarget !== ext) {
      useExtensionsStore.getState().openPage(ext)
    }
  }, [ext])
  const onTarget = useExtensionsStore(
    (state) => ext === null || state.pageTarget === ext
  )
  const extensionPages = useExtensionPages(shown && onTarget)
  if (!shown && extensionPages.pages.length === 0) return null
  return (
    // `invisible`, not `hidden`: a kept page keeps its size.
    <section
      className={cn(
        "absolute inset-0 flex flex-col",
        !shown && "invisible",
        className
      )}
      inert={!shown || undefined}
    >
      <OverlayHostHiddenProvider hidden={!shown}>
        <MobileWorkbenchPageBar route="extension" />
        <div className="relative min-h-0 flex-1">
          {shown && onTarget ? (
            <WorkbenchRoutePage routeId="extension" />
          ) : null}
          <ExtensionPages {...extensionPages} />
        </div>
      </OverlayHostHiddenProvider>
    </section>
  )
}
