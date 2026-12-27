import type { ReactNode } from "react"
import { Loader2 } from "lucide-react"

import { Button } from "@/components/ui/button"
import { cn } from "@/lib/utils"

/**
 * What keeps a conversation from going on, and the ways out of it: a card with
 * a coloured edge, over the composer. `inline` puts the ways beside the words,
 * for one line and a button or two.
 */
export function AttentionCard({
  slot,
  title,
  detail,
  error,
  calm = false,
  busy = false,
  inline = false,
  dismiss,
  actions,
  children,
}: {
  slot: string
  title: string
  detail?: ReactNode
  /** What went wrong with the last try. */
  error?: string | null
  /** Nothing is asked: it goes on by itself. */
  calm?: boolean
  /** Something is on its way. */
  busy?: boolean
  inline?: boolean
  actions?: ReactNode
  /** Ends it instead; in words after the actions, since it does more than
   *  hide the card. */
  dismiss?: { label: string; onClick: () => void }
  /** Under the actions. */
  children?: ReactNode
}) {
  return (
    <section
      data-slot={slot}
      data-decor-part="notice"
      aria-label={title}
      className={cn(
        "ws-msg-card mb-2 rounded-xl border border-s-[3px] bg-card px-4 py-3 text-sm",
        calm || busy ? "border-s-border" : "border-s-tone-warning"
      )}
    >
      <div
        className={cn(
          inline && "flex flex-wrap items-center gap-x-3 gap-y-2.5"
        )}
      >
        <div className={cn("min-w-0", inline && "flex-1 basis-52")}>
          <p
            role="status"
            className="flex items-start gap-2 font-semibold wrap-break-word"
          >
            {busy ? (
              <Loader2
                className="mt-0.5 size-4 shrink-0 animate-spin text-muted-foreground"
                aria-hidden
              />
            ) : null}
            <span className="min-w-0">{title}</span>
          </p>
          {detail ? (
            <div className="mt-0.5 text-xs/5 wrap-break-word text-muted-foreground">
              {detail}
            </div>
          ) : null}
        </div>
        {actions || dismiss ? (
          <div
            className={cn(
              "flex min-w-0 flex-wrap items-center gap-2",
              !inline && "mt-3"
            )}
          >
            {actions}
            {dismiss ? (
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className={cn(ACTION_CLASS, "text-muted-foreground")}
                onClick={dismiss.onClick}
              >
                {dismiss.label}
              </Button>
            ) : null}
          </div>
        ) : null}
      </div>
      {children}
      {error ? (
        <p
          role="alert"
          className="mt-2 text-xs wrap-break-word text-destructive"
        >
          {error}
        </p>
      ) : null}
    </section>
  )
}

/** The look of the cards' buttons: a long name wraps instead of running out
 *  of a narrow one. */
export const ACTION_CLASS =
  "h-auto min-h-8 max-w-full whitespace-normal text-start"
