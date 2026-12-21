import { MessageSquareDot } from "lucide-react"

/**
 * A turn ended that the user has not seen (`isUnread`). It takes the right
 * slot of a sidebar row in place of the time, in the same 0.875rem box as
 * the waiting / running / cancelled icons, so all of them line up on one x.
 * Static — no ring, no motion — and its meaning is in `label` (title +
 * screen-reader text), not in the colour.
 */
export function UnreadIcon({ label }: { label: string }) {
  return (
    <span
      className="relative inline-flex shrink-0 items-center justify-center"
      title={label}
      data-unread=""
    >
      <MessageSquareDot
        className="h-3.5 w-3.5 text-blue-600 dark:text-blue-400"
        aria-hidden
      />
      <span className="sr-only">{label}</span>
    </span>
  )
}
