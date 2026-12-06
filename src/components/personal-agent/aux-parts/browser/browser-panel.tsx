"use client"

/**
 * A web page in the assistant page's own side panel.
 *
 * The page's panel is a column of the page, not the transcript's floating side
 * panel (`browser-viewer-drawer.tsx`): a link here — or the composer's
 * "Open browser tab" — puts the page in the column the activity and the work
 * are in, beside the conversation it belongs to. Nothing has to be promoted
 * to the workspace afterwards, which is the whole point of it being here.
 *
 * Underneath it is still the workspace's browser tab record (`openBrowserTab`
 * with `activate: false`, re-used by address), so a page opened here is the
 * same page everywhere: its history, its profile, its session.
 */

import { useTranslations } from "next-intl"
import { Globe, X } from "lucide-react"

import { NativeSurfaceBesideRoute } from "@/components/browser/browser-surface-host"
import { BrowserTabView } from "@/components/browser/browser-tab-view"
import { useBrowserPageTab } from "@/components/browser/use-browser-page-tab"
import { usePersonalAgentUi } from "@/stores/personal-agent-ui-store"

export function PersonalAgentBrowserPanel({ url }: { url: string }) {
  const t = useTranslations("Browser.panel")
  const close = usePersonalAgentUi((s) => s.closeBrowserPage)
  // Keyed by the address the caller was given: another page is another body,
  // so the record resolved for the old one never shows under the new header.
  const { tab } = useBrowserPageTab(url, false)

  return (
    <div data-pa-browser className="flex h-full min-h-0 flex-col">
      <div className="flex h-9 shrink-0 items-center gap-2 border-b border-border/60 px-2 text-xs text-muted-foreground">
        <Globe aria-hidden className="size-3.5 shrink-0" />
        <span className="min-w-0 flex-1 truncate">{url}</span>
        <button
          type="button"
          aria-label={t("close")}
          title={t("close")}
          data-pa-browser-close
          onClick={close}
          className="inline-flex size-6 shrink-0 items-center justify-center rounded-md text-muted-foreground hover:bg-primary/8 hover:text-foreground"
        >
          <X aria-hidden className="size-3.5" />
        </button>
      </div>
      <div className="min-h-0 flex-1">
        {tab ? (
          // Over the page's own layout rather than the file column it would
          // otherwise live in — the same host the drawer hands it.
          <NativeSurfaceBesideRoute.Provider value={true}>
            <BrowserTabView key={tab.id} tab={tab} />
          </NativeSurfaceBesideRoute.Provider>
        ) : null}
      </div>
    </div>
  )
}
