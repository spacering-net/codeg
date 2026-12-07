// Which page the transcript's side panel popup is drawing right now, if any.
//
// The popup is one surface, mounted under whatever route is up, and it is the
// only place a page opened from a full-page route is drawn. The composer's
// hand-offs ("pick an element", the screenshot, the console) used to arm
// themselves on "some live browser tab", which on these routes could be a tab
// the file column holds off screen — the picker then waited on a page nobody
// could see. So the popup publishes what it shows here.
//
// It also carries whose page it is. A page drawn in the popup can belong to a
// box that is not a conversation — the assistant's own composer — and then the
// page's own "send to chat" toolbar has no conversation tab to address: it
// would hand the element to whichever conversation happens to be on top, which
// is the wrong box and often off screen. The box that asked for the popup says
// so here, and the toolbar addresses that box instead.

export interface ShownBrowserPage {
  /** The address the popup was opened on. */
  url: string
  /** The workspace tab record it draws (`browser:<backend id>`). */
  workspaceTabId: string
}

let shown: ShownBrowserPage | null = null
/** The composer that opened the popup, when one did (the assistant's box). */
let owner: string | null = null
const listeners = new Set<() => void>()

function notify(): void {
  for (const listener of [...listeners]) listener()
}

/** Subscribe to the popup's page and to whose it is. The page's own toolbar
 *  reads both while it renders, so it has to hear about either changing. */
export function subscribeBrowserDrawer(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/** Publish the popup's page; null when it drew nothing. */
export function setBrowserDrawerPage(page: ShownBrowserPage | null): void {
  if (
    shown?.url === page?.url &&
    shown?.workspaceTabId === page?.workspaceTabId
  ) {
    return
  }
  shown = page
  notify()
}

/** The popup's page, or null when it is closed (or its record is not up yet). */
export function browserDrawerPage(): ShownBrowserPage | null {
  return shown
}

/** Say the popup's page belongs to this composer (the assistant's box). */
export function setBrowserDrawerOwner(composerId: string | null): void {
  if (owner === composerId) return
  owner = composerId
  notify()
}

/** Give the popup back, but only if it is still this composer's. */
export function releaseBrowserDrawerOwner(composerId: string): void {
  if (owner === composerId) setBrowserDrawerOwner(null)
}

/** The composer the popup's page belongs to, when this tab is that page. */
export function browserDrawerOwnerOf(workspaceTabId: string): string | null {
  return owner && shown?.workspaceTabId === workspaceTabId ? owner : null
}
