"use client"

/**
 * Viewer for a sub-agent's full conversation.
 *
 * Opens from its row's "Open conversation". The whole read-only
 * streaming surface — the shared `MessageListView`, the live bridge into the
 * runtime session, and the child's blocking prompts (permission /
 * ask_user_question / plan approval, answered through the CHILD connection
 * id) — lives in `LiveTranscriptView`; this file only owns the Drawer chrome
 * and header. No attach lifecycle here: the agents of a conversation are
 * attached while they are at work (`AgentConnections`), whether or not this
 * drawer is open.
 *
 * A side drawer rather than a modal dialog, for two reasons:
 *
 *  - It is consulted WHILE working in the conversation that spawned the child.
 *    The wrapper's non-modal default keeps the thread behind it readable and
 *    clickable, and its `disablePointerDismissal` default keeps that from
 *    costing the drawer its life on the first click.
 *  - It nests into itself. The transcript it renders contains that child's own
 *    agents' rows, each with its own "Open conversation" — so a grandchild
 *    viewer mounts INSIDE this one's React tree and Base UI stacks it (parent
 *    scales back, its content fades, Escape unwinds one layer at a time).
 *    A modal dialog has no such stack: the second one simply buried the first.
 */

import type { ReactNode } from "react"
import { useTranslations } from "next-intl"

import {
  DelegationIdentityAvatar,
  DelegationIdentityName,
} from "@/components/message/delegation-identity"
import { LiveTranscriptView } from "@/components/message/live-transcript-view"
import {
  Drawer,
  DrawerContent,
  DrawerDescription,
  DrawerTitle,
  SIDE_PANEL_CONTENT_CLASS,
} from "@/components/ui/drawer"
import type { DelegationIdentity } from "@/hooks/use-delegation-card-model"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import { cn } from "@/lib/utils"

interface Props {
  open: boolean
  onOpenChange: (open: boolean) => void
  childConversationId: number
  childConnectionId: string | null
  /** Who ran the task — titles the drawer; its agent drives the transcript. */
  identity: DelegationIdentity
  /** What its conversation is called. */
  title?: string
  /** Drawn at the header's end, before the close button (a way out of the
   *  drawer, such as opening the conversation as a tab). */
  headerActions?: ReactNode
}

export function SubAgentSessionDialog({
  open,
  onOpenChange,
  childConversationId,
  childConnectionId,
  identity,
  title,
  headerActions,
}: Props) {
  const t = useTranslations("Folder.chat.delegation")
  // The drawer is a state toggle, not a route: without a history entry behind
  // it, the back gesture unloads the whole page instead of closing the panel.
  useHistoryBackDismiss(open, () => onOpenChange(false))

  return (
    <Drawer open={open} onOpenChange={onOpenChange} swipeDirection="right">
      {/* An x-axis drawer is already `inset-y-0`, so the old dialog's explicit
          height goes away; the width comes from the shared side-panel shape so
          this stacks flush with whatever it opened over. */}
      <DrawerContent
        closeButtonClassName="top-2.5 right-3"
        className={SIDE_PANEL_CONTENT_CLASS}
      >
        <DrawerTitle className="sr-only">{t("detailTitle")}</DrawerTitle>
        <DrawerDescription className="sr-only">
          {t("detailDescription")}
        </DrawerDescription>
        {open ? (
          <div className="flex h-full min-h-0 flex-col">
            {/* `px-4` and not `px-5`: the transcript below insets its rows by
                16px, so anything else here leaves the header's icon hanging off
                the column it titles. `pr-12` clears the close button. */}
            <div className="flex items-center gap-3 border-b border-border px-4 py-2.5 pr-12">
              <DelegationIdentityAvatar identity={identity} size="header" />
              <span className="flex min-w-0 flex-1 items-baseline gap-2">
                {title ? (
                  <span
                    dir="auto"
                    className="min-w-0 truncate text-sm font-semibold text-foreground"
                  >
                    {title}
                  </span>
                ) : null}
                <DelegationIdentityName
                  identity={identity}
                  className={cn(
                    "truncate text-sm",
                    title
                      ? "shrink-0 text-muted-foreground"
                      : "min-w-0 font-semibold text-foreground"
                  )}
                />
              </span>
              {headerActions}
            </div>
            <LiveTranscriptView
              conversationId={childConversationId}
              connectionId={childConnectionId}
              agentType={identity.agentType}
            />
          </div>
        ) : null}
      </DrawerContent>
    </Drawer>
  )
}
