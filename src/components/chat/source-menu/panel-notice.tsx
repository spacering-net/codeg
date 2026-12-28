import type { ReactNode } from "react"

/** What keeps an agent from being used, and the ways out of it, as a part of
 *  the agent settings: they are panel enough, so it has no box of its own. */
export function PanelNotice({
  slot,
  title,
  detail,
  error,
  children,
}: {
  slot: string
  title: string
  detail?: ReactNode
  /** What went wrong with the last try. */
  error?: string | null
  /** The buttons. */
  children?: ReactNode
}) {
  return (
    <div data-slot={slot} className="px-2 pt-0.5 pb-2 text-xs/5">
      <p role="status" className="wrap-break-word">
        {title}
      </p>
      {detail ? (
        <div className="wrap-break-word text-muted-foreground">{detail}</div>
      ) : null}
      {children ? (
        <div className="mt-2 flex flex-wrap gap-2">{children}</div>
      ) : null}
      {error ? (
        <p role="alert" className="mt-2 wrap-break-word text-destructive">
          {error}
        </p>
      ) : null}
    </div>
  )
}
