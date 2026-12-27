import type { ReactNode } from "react"
import { CircleAlert, Loader2 } from "lucide-react"

/** One line over the composer: what is wrong, and the way out at its end. */
export function NoticeLine({
  slot,
  moving = false,
  text,
  error,
  children,
}: {
  slot: string
  moving?: boolean
  text: string
  error?: string | null
  children?: ReactNode
}) {
  return (
    <div
      data-slot={slot}
      data-decor-part="notice"
      className="mb-1.5 rounded-2xl border bg-card px-3 py-1.5 text-xs"
    >
      <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
        {moving ? (
          <Loader2
            className="size-3.5 shrink-0 animate-spin text-muted-foreground"
            aria-hidden
          />
        ) : (
          <CircleAlert
            className="size-3.5 shrink-0 text-amber-500"
            aria-hidden
          />
        )}
        <p
          role="status"
          aria-live="polite"
          aria-atomic="true"
          className="min-w-0 flex-1 basis-40 break-words"
        >
          {text}
        </p>
        <div className="ms-auto flex shrink-0 flex-wrap items-center gap-1">
          {children}
        </div>
      </div>
      {error ? (
        <p role="alert" className="mt-1 break-words text-destructive">
          {error}
        </p>
      ) : null}
    </div>
  )
}
