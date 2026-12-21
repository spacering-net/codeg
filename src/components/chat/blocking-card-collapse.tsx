"use client"

/**
 * Expand / collapse for the cards that block a turn on the person — a
 * permission, a question, a plan to approve, a set of questions — shown over
 * the composer. Collapsed, a card is its header line alone, so a long one
 * stops squeezing the conversation while it still waits, visibly, at the
 * same place. The same on the desktop and the phone, and only ever by hand.
 *
 * Two lessons from the set-of-questions card, which had this first, hold for
 * every card:
 *
 * - **A new request opens.** Its header may read exactly like the one the
 *   person folded away, and a collapsed card that looks unchanged is a
 *   request they miss — the agent then waits on them indefinitely. So the
 *   state belongs to one request (`promptKey`) and goes back to open when the
 *   key changes, reset during render so no frame shows the new one folded.
 * - **An answer on its way keeps it open.** From the click to the outcome the
 *   card is `locked`: open, its button disabled. A failure then always lands
 *   on an open card, its error and its buttons in view.
 */

import { useCallback, useId, useState } from "react"
import { ChevronDown, ChevronUp } from "lucide-react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import { cn } from "@/lib/utils"

export interface BlockingCardCollapse {
  collapsed: boolean
  toggle: () => void
  /** Open again — a failure path, or something outside asking to be seen. */
  expand: () => void
  /** The body's id, for the button's `aria-controls`. */
  bodyId: string
  locked: boolean
}

export function useBlockingCardCollapse(
  promptKey: string | null,
  { locked = false }: { locked?: boolean } = {}
): BlockingCardCollapse {
  const bodyId = useId()
  const [state, setState] = useState({ key: promptKey, collapsed: false })
  let collapsed = state.collapsed
  if (state.key !== promptKey) {
    // A new request: open, whatever the last one was.
    setState({ key: promptKey, collapsed: false })
    collapsed = false
  } else if (locked && collapsed) {
    // Sent while folded (a shortcut, say): open now, and stay open once the
    // outcome is in — a failure must not fold back out of sight.
    setState({ key: promptKey, collapsed: false })
    collapsed = false
  }
  const toggle = useCallback(
    () => setState((prev) => ({ ...prev, collapsed: !prev.collapsed })),
    []
  )
  const expand = useCallback(
    () =>
      setState((prev) =>
        prev.collapsed ? { ...prev, collapsed: false } : prev
      ),
    []
  )
  return { collapsed, toggle, expand, bodyId, locked }
}

/**
 * The header's top-right button: a small ghost icon button with the chevron
 * pointing where the card will go (up to open, down to fold).
 */
export function BlockingCardCollapseButton({
  collapse,
  expandLabel,
  collapseLabel,
  className,
}: {
  collapse: BlockingCardCollapse
  /** Defaults to the shared "Expand" / "Collapse". */
  expandLabel?: string
  collapseLabel?: string
  className?: string
}) {
  const t = useTranslations("Folder.chat.blockingCard")
  const { collapsed, toggle, bodyId, locked } = collapse
  const label = collapsed
    ? (expandLabel ?? t("expand"))
    : (collapseLabel ?? t("collapse"))
  return (
    <Button
      type="button"
      variant="ghost"
      size="icon-xs"
      className={cn("shrink-0 self-center", className)}
      aria-label={label}
      title={label}
      aria-expanded={!collapsed}
      aria-controls={bodyId}
      disabled={locked}
      onClick={toggle}
    >
      {collapsed ? (
        <ChevronUp className="size-3.5" />
      ) : (
        <ChevronDown className="size-3.5" />
      )}
    </Button>
  )
}

/** How answering a card's request went: not yet, on its way, refused. */
export type BlockingCardResponseState = "idle" | "sending" | "failed"

export interface BlockingCardResponse {
  /** For the request on the card now; `"idle"` for one not answered yet. */
  state: BlockingCardResponseState
  /**
   * Record how answering `requestId` went. A settlement that comes back once
   * another request is on the card is dropped — a stale rejection must not
   * mark the new one failed, nor a stale success release its lock.
   */
  record: (requestId: string | null, state: BlockingCardResponseState) => void
}

/**
 * The outcome of answering, kept for the request it was sent for only: like
 * the collapse above, it goes back to `"idle"` when the request id changes,
 * reset during render so no frame shows the new request sending or failed.
 */
export function useBlockingCardResponse(
  requestId: string | null
): BlockingCardResponse {
  const [response, setResponse] = useState<{
    requestId: string | null
    state: BlockingCardResponseState
  }>({ requestId, state: "idle" })
  const current = response.requestId === requestId
  if (!current) setResponse({ requestId, state: "idle" })
  const record = useCallback(
    (id: string | null, state: BlockingCardResponseState) =>
      setResponse((prev) =>
        prev.requestId === id ? { requestId: id, state } : prev
      ),
    []
  )
  return { state: current ? response.state : "idle", record }
}

/**
 * The first line of `text` with anything left once `clean` has had its say
 * (and trimmed) — what a folded card's header shows of the request. `""`
 * when there is none.
 */
export function firstNonEmptyLine(
  text: string,
  clean: (line: string) => string = (line) => line
): string {
  for (const line of text.split("\n")) {
    const cleaned = clean(line).trim()
    if (cleaned.length > 0) return cleaned
  }
  return ""
}

/** Whether a host's callback handed back a promise to wait on. A host that
 *  returns nothing keeps the card's behaviour from before: no in-flight
 *  state, no inline error. */
export function isPromiseLike(value: unknown): value is PromiseLike<unknown> {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof (value as { then?: unknown }).then === "function"
  )
}
