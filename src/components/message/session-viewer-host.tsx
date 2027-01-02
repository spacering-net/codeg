"use client"

/**
 * Owns the transcript's side-panel viewers — the "查看会话" drawers and the
 * file viewer — ABOVE the virtual list.
 *
 * The rows that offer those viewers — the row of an agent this one started, the sub-agent row for a grok `spawn_subagent` —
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
import { useTranslations } from "next-intl"
import { ArrowUpRight } from "lucide-react"

import { BrowserViewerDrawer } from "@/components/browser/browser-viewer-drawer"
import { FileViewerDrawer } from "@/components/files/file-viewer-drawer"
import {
  SessionViewerHostContext,
  type SessionViewerHostValue,
  type SessionViewerRequest,
} from "@/components/message/session-viewer-host-context"
import { SubAgentSessionDialog } from "@/components/message/sub-agent-session-dialog"
import { SubagentSessionDialog } from "@/components/message/subagent-session-dialog"
import { useCollabSession } from "@/components/message/use-collab-session"
import { Button } from "@/components/ui/button"
import { useCollabSelect } from "@/hooks/use-collab-tree"
import {
  useDelegationCardModel,
  type DelegationCardSource,
} from "@/hooks/use-delegation-card-model"
import { useOpenAgentTab } from "@/hooks/use-open-agent-tab"
import { collabAgent } from "@/lib/collab"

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
  const onOpenRef = React.useRef(onOpen)
  React.useEffect(() => {
    onOpenRef.current = onOpen
  })

  const value = React.useMemo<SessionViewerHostValue>(
    () => ({
      open: (next) => {
        onOpenRef.current?.(next)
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
      {request?.kind === "collab" && (
        <CollabViewer
          key={request.conversationId}
          conversationId={request.conversationId}
          open={open}
          onOpenChange={setOpen}
        />
      )}
      {request?.kind === "delegation" && (
        <DelegationViewer
          // A different delegation is a different child conversation: remount
          // rather than re-point.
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
          conversationId={request.conversationId ?? null}
          agentType={request.agentType}
          instance={request.instance}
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
        />
      )}
    </SessionViewerHostContext.Provider>
  )
}

/** The conversation of an agent another one started. To be read here; the user
 *  writes to the agent in a tab of it. */
function CollabViewer({
  conversationId,
  open,
  onOpenChange,
}: {
  conversationId: number
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const agent = useCollabSelect(conversationId, (tree) =>
    collabAgent(tree, conversationId)
  )
  const { identity, title } = useCollabSession(agent, {
    sessionId: conversationId,
  })
  const t = useTranslations("PersonalAgent.timeline")
  const openTab = useOpenAgentTab()
  return (
    <SubAgentSessionDialog
      open={open}
      onOpenChange={onOpenChange}
      childConversationId={conversationId}
      childConnectionId={agent?.connection_id ?? null}
      identity={identity}
      title={title}
      headerActions={
        agent && !agent.deleted ? (
          <Button
            variant="ghost"
            size="sm"
            className="h-7 shrink-0 gap-1 px-2 text-xs text-muted-foreground hover:text-foreground"
            onClick={() => openTab(conversationId, () => onOpenChange(false))}
          >
            {t("openConversation")}
            <ArrowUpRight className="size-3.5 rtl:-scale-x-100" aria-hidden />
          </Button>
        ) : null
      }
    />
  )
}

/**
 * Reads who ran the task and in which conversation off the call that delegated
 * it, as its row does.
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
  const { identity, childConversationId } = useDelegationCardModel(source)

  if (childConversationId == null) return null

  return (
    <SubAgentSessionDialog
      open={open}
      onOpenChange={onOpenChange}
      childConversationId={childConversationId}
      childConnectionId={null}
      identity={identity}
    />
  )
}
