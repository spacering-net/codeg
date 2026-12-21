import type { ReactNode } from "react"

import type { QuickMessage } from "@/lib/types"

/**
 * What the quick messages page (`QuickMessagesSettings`, the one state
 * holder) hands the layout that draws it: the desktop's resizable list and
 * editor side by side (`quick-messages-split-layout.tsx`, the default), or
 * the phone's list, then the editor drilled into
 * (`components/mobile/settings/quick-messages/`). A layout only places these;
 * the state, the requests and their toasts stay in the page.
 */
export interface QuickMessagesParts {
  /** The list is on its way; nothing below is meaningful yet. */
  loading: boolean
  /** The page's title and what it is for. */
  header: ReactNode
  /** Why the list could not be loaded, when it could not. */
  error: ReactNode | null
  /** Every message, in its order. */
  messages: QuickMessage[]
  /** The messages the search lets through, in their order. */
  filtered: QuickMessage[]
  search: { query: string; setQuery: (query: string) => void }
  selectedId: number | null
  /** The message `selectedId` names, `null` when it names none. */
  selected: QuickMessage | null
  select: (id: number) => void
  /** A new empty message, then selected (its editor shown). */
  create: () => void
  creating: boolean
  reorder: {
    /** The order while a row is being dragged: shown, not yet saved. */
    preview: (next: QuickMessage[]) => void
    /** Save the order last previewed, if any (a drag let go). */
    commit: () => void
    /** An order is being saved. */
    busy: boolean
  }
  /** The selected message's editor — its fields over delete and save — at
   *  the full height it is given; `null` with nothing selected. */
  editor: ReactNode | null
  /** The delete confirmation: rendered by every layout. */
  dialogs: ReactNode
}

/** Lays the parts out with `render`. A component of its own, so that what
 *  `render` returns sits under the page as one element. */
export function QuickMessagesLayout({
  parts,
  render,
}: {
  parts: QuickMessagesParts
  render: (parts: QuickMessagesParts) => ReactNode
}): ReactNode {
  return render(parts)
}
