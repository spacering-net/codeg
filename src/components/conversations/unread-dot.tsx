import { cn } from "@/lib/utils"

/**
 * A turn ended that the user has not seen (`isUnread`). Shared by the desktop
 * sidebar and the phone's lists. Static — no ring, no motion — and its
 * meaning is in `label` (title + screen-reader text), not in the colour.
 */
export function UnreadDot({
  label,
  className,
}: {
  label: string
  className?: string
}) {
  return (
    <span
      className={cn("inline-flex shrink-0 items-center", className)}
      title={label}
      data-unread=""
    >
      <span aria-hidden className="size-1.5 rounded-full bg-primary" />
      <span className="sr-only">{label}</span>
    </span>
  )
}
