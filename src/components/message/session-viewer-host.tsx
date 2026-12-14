"use client"

/**
 * Owns the transcript's side-panel viewers — the "查看会话" drawers and the
 * file viewer — ABOVE the virtual list.
 *
 * The rows that offer those viewers — the delegation row for a
 * `delegate_to_agent` call, the sub-agent row for a grok `spawn_subagent` —
 * render inside `VirtualizedMessageThread`'s rows. Holding the viewer's open
 * state and rendering the drawer there would mean scrolling the row out of
 * virtua's buffer unmounts it and takes the open drawer down with it. Hoisting
 * the state and the drawer to `MessageListView` (which renders the
 * virtualizer, not a row inside it) is what decouples the two.
 *
 * Nesting is unaffected: the viewer's own transcript renders another
 * `MessageListView`, which provides its own host, so a grandchild viewer still
 * mounts inside the parent drawer's React tree and Base UI still stacks it.
 *
 * ONE request slot, not one per kind. Two viewers open at the same level would
 * be same-width siblings with no stacking relationship between them — one
 * flatly covering the other, which reads as a glitch. Opening a second viewer
 * therefore replaces the first. That is also why the FILE viewer lives here
 * rather than in a host of its own: a file opened from a transcript is one
 * more thing this transcript is showing off to the side, and it has to stack
 * over (or replace) whatever else the transcript already put there.
 */

import * as React from "react"
import { Globe, X } from "lucide-react"
import { useTranslations } from "next-intl"

import { BrowserViewerDrawer } from "@/components/browser/browser-viewer-drawer"
import { FileViewerDrawer } from "@/components/files/file-viewer-drawer"
import {
  SessionViewerHostContext,
  type SessionViewerHostValue,
  type SessionViewerRequest,
} from "@/components/message/session-viewer-host-context"
import { SubAgentSessionDialog } from "@/components/message/sub-agent-session-dialog"
import { SubagentSessionDialog } from "@/components/message/subagent-session-dialog"
import {
  useDelegationCardModel,
  type DelegationCardSource,
} from "@/hooks/use-delegation-card-model"

// The request shapes and `useSessionViewerHost` live in the leaf module beside
// this one; re-exported here so the cards that already import them from this
// path keep working.
export {
  useSessionViewerHost,
  type SessionViewerRequest,
} from "@/components/message/session-viewer-host-context"

export function SessionViewerHost({
  children,
  onOpen,
}: {
  children: React.ReactNode
  /**
   * Told each time a viewer opens. For a page that keeps side panels of its
   * own beside this host's (the assistants page's session and work drawers):
   * they are siblings, not ancestors, so the new viewer neither stacks over
   * them nor lifts what they hold over a native browser page — the page
   * closes them, the same one-slot rule as above.
   */
  onOpen?: (request: SessionViewerRequest) => void
}) {
  const [request, setRequest] = React.useState<SessionViewerRequest | null>(
    null
  )
  const [open, setOpen] = React.useState(false)
  // A browser drawer the person collapsed to the restore chip. Closing the
  // drawer with its own X is still a dismissal; minimizing is the way to keep
  // it without the panel taking the side of the page.
  const [minimized, setMinimized] = React.useState(false)
  const onOpenRef = React.useRef(onOpen)
  React.useEffect(() => {
    onOpenRef.current = onOpen
  })

  const value = React.useMemo<SessionViewerHostValue>(
    () => ({
      open: (next) => {
        onOpenRef.current?.(next)
        setMinimized(false)
        setRequest(next)
        setOpen(true)
      },
    }),
    []
  )

  // Closing only lowers the flag; the request stays so the drawer has content
  // to draw through its exit transition. Harmless afterwards — both viewers
  // gate their body (and their fetches) on `open`.
  return (
    <SessionViewerHostContext.Provider value={value}>
      {children}
      {request?.kind === "delegation" && (
        <DelegationViewer
          // A different delegation is a different child conversation, and the
          // viewer's whole live bridge is keyed to that. Remount rather than
          // re-point.
          key={request.source.parentToolUseId}
          source={request.source}
          open={open}
          onOpenChange={setOpen}
        />
      )}
      {request?.kind === "agentSession" && (
        <SubagentSessionDialog
          key={request.sessionId}
          open={open}
          onOpenChange={setOpen}
          sessionId={request.sessionId}
          agentType={request.agentType}
          subagentType={request.subagentType}
          description={request.description}
          live={request.live}
        />
      )}
      {request?.kind === "file" && (
        <FileViewerDrawer
          request={request}
          open={open}
          onOpenChange={setOpen}
        />
      )}
      {request?.kind === "browser" && (
        <BrowserViewerDrawer
          key={`${request.remote ? "remote:" : ""}${request.url}`}
          url={request.url}
          remote={request.remote === true}
          open={open}
          onOpenChange={setOpen}
          onMinimize={() => {
            setMinimized(true)
            setOpen(false)
          }}
        />
      )}
      {request?.kind === "browser" && minimized && !open ? (
        <BrowserRestoreChip
          url={request.url}
          onOpen={() => {
            setMinimized(false)
            setOpen(true)
          }}
          onDismiss={() => {
            setMinimized(false)
            setRequest(null)
          }}
        />
      ) : null}
    </SessionViewerHostContext.Provider>
  )
}

/** What the drawer leaves behind when it is minimized: the page stays loaded
 *  in its workspace tab, and this puts it back without going through the
 *  transcript link again. */
function BrowserRestoreChip({
  url,
  onOpen,
  onDismiss,
}: {
  url: string
  onOpen: () => void
  onDismiss: () => void
}) {
  const t = useTranslations("Browser.drawer")
  let host = url
  try {
    host = new URL(url).host || url
  } catch {
    // Not a parseable absolute URL: the raw address is still the best label.
  }
  return (
    <div className="fixed end-4 bottom-12 z-50 flex items-center gap-0.5 rounded-full border border-border bg-background/95 p-1 shadow-lg backdrop-blur">
      <button
        type="button"
        onClick={onOpen}
        title={t("reopen")}
        className="flex min-w-0 items-center gap-1.5 rounded-full px-2.5 py-1.5 text-xs font-medium transition-colors hover:bg-muted"
      >
        <Globe className="h-3.5 w-3.5 shrink-0" />
        <span className="max-w-40 truncate">{host || t("minimized")}</span>
      </button>
      <button
        type="button"
        onClick={onDismiss}
        title={t("closeMinimized")}
        aria-label={t("closeMinimized")}
        className="flex h-7 w-7 shrink-0 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
      >
        <X className="h-3.5 w-3.5" />
      </button>
    </div>
  )
}

/**
 * Re-derives the delegation's live model here rather than taking the card's
 * word for it.
 *
 * `DelegationCardSource` is nothing but the tool call's own serializable
 * fields, and `useDelegationCardModel` turns those plus the live connection /
 * binding stores into the agent type, status and child ids. Running it here
 * means the viewer keeps tracking the child — a late binding, a reconnect that
 * moves `childConnectionId` — long after the card that opened it was scrolled
 * away and unmounted. A snapshot of the resolved ids would have frozen at
 * whatever was known at click time.
 */
function DelegationViewer({
  source,
  open,
  onOpenChange,
}: {
  source: DelegationCardSource
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const { identity, task, childConversationId, childConnectionId } =
    useDelegationCardModel(source)

  if (childConversationId == null) return null

  return (
    <SubAgentSessionDialog
      open={open}
      onOpenChange={onOpenChange}
      childConversationId={childConversationId}
      childConnectionId={childConnectionId}
      identity={identity}
      kickoffTask={task}
    />
  )
}
