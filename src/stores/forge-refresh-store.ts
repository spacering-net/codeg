import { create } from "zustand"

/**
 * The forge page's reload button sits in the WINDOW CHROME — the top-right
 * cluster, immediately left of the settings gear (see
 * `WORKBENCH_ROUTE_CHROME_ACTIONS`) — while the fetch it triggers lives in the
 * page. Those are two different branches of the tree with no shared provider
 * between them, so the page publishes its handler here on mount and withdraws
 * it on unmount, and the button reads it.
 *
 * A store rather than a window event because the button needs BOTH directions.
 * An event carries "reload now" downwards perfectly well, but nothing comes
 * back — and without "there is nothing to reload yet" and "a reload is already
 * running" the button would enable itself over a folder with no remote and
 * never spin while it worked.
 *
 * The phone's header carries "new issue" the same way (`newIssueInChrome`):
 * the page knows whether there is a repository to file it in, the header
 * shows the button only then.
 */
interface ForgeRefreshState {
  /** Non-null only while a mounted forge page has a repository to reload. */
  refresh: (() => void) | null
  /** A fetch is in flight: the button is spinning and must not stack another. */
  busy: boolean
  /** Non-null only while a page that hands "new issue" to the chrome has a
   *  repository to file it in. */
  newIssue: (() => void) | null
  publish: (next: {
    refresh: (() => void) | null
    busy: boolean
    newIssue?: (() => void) | null
  }) => void
  withdraw: () => void
}

export const useForgeRefreshStore = create<ForgeRefreshState>((set) => ({
  refresh: null,
  busy: false,
  newIssue: null,
  publish: ({ refresh, busy, newIssue = null }) =>
    set((s) =>
      s.refresh === refresh && s.busy === busy && s.newIssue === newIssue
        ? s
        : { refresh, busy, newIssue }
    ),
  withdraw: () =>
    set((s) =>
      s.refresh == null && !s.busy && s.newIssue == null
        ? s
        : { refresh: null, busy: false, newIssue: null }
    ),
}))
