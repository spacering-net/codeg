"use client"

/** A row's "More" (C1): the rest of what is done with it, in a bubble off
 *  one round button at the end of its card's row of buttons (or where the
 *  row was right clicked) — what moves it on is on that row itself. Each a
 *  line of icon and words, in four parts one under another, a hairline
 *  between two that hold anything: its details shown or hidden (a tick
 *  while shown), where it leads (what it opens, its pull request, its
 *  other ways in), what ends it (in red), and [Ignore]. The buttons are
 *  the row's own, drawn as the bubble's lines, and kept drawn while it is
 *  closed; pressing one closes it, but for one that opens a menu of its
 *  own (a snooze's times). */

import { useImperativeHandle, useState, type ReactNode, type Ref } from "react"
import { createPortal } from "react-dom"
import { useTranslations } from "next-intl"
import {
  ArrowUpRight,
  Bot,
  Check,
  ListChevronsDownUp,
  ListChevronsUpDown,
  MessageSquare,
  MessageSquareText,
  MoreHorizontal,
  SquareKanban,
  SquarePen,
  SquareTerminal,
  type LucideIcon,
} from "lucide-react"

import { Button } from "@/components/ui/button"
import {
  Popover,
  PopoverAnchor,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { cn } from "@/lib/utils"

import type { OpenWhat } from "../../today-section"

/** What a row opens, by kind: the icon of its line. */
const OPEN_ICONS: Record<OpenWhat, LucideIcon> = {
  task: SquareKanban,
  session: MessageSquare,
  work: SquareTerminal,
  message: MessageSquareText,
  assistant: Bot,
  routine: SquarePen,
}

/** What a row opens, as a button: its icon and what it is ("Open the
 *  board task") — a line of its "More", or, when nothing else moves the
 *  row on, its card's one button. */
export function OpenButton({
  open,
  openWhat,
  openLabel,
  onRow = false,
}: {
  open: () => void
  openWhat?: OpenWhat
  openLabel?: string
  /** Its card's one button: outlined, as any on the row. */
  onRow?: boolean
}) {
  const t = useTranslations("PersonalAgent.feed")
  const tt = useTranslations("PersonalAgent.today")
  const OpenIcon = openWhat ? OPEN_ICONS[openWhat] : ArrowUpRight
  return (
    <Button
      size="xs"
      variant={onRow ? "outline" : "ghost"}
      onClick={open}
      data-pa-row-menu-open={openWhat ?? ""}
    >
      <OpenIcon
        aria-hidden
        className={openWhat ? undefined : "rtl:-scale-x-100"}
      />
      {openWhat
        ? t(`openWhat.${openWhat}` as "openWhat.task")
        : (openLabel ?? tt("open"))}
    </Button>
  )
}

/** A card's details, shown or hidden from its "More". */
export interface MenuDetails {
  open: boolean
  onToggle: () => void
  /** What they are ("Work details"): the same shown or not — a tick after
   *  it while they are. */
  label: string
}

/** Opens a row's "More" from outside its button: where it was right
 *  clicked. */
export interface RowMenuHandle {
  openAt: (x: number, y: number) => void
}

/** The row's buttons as the bubble's lines: full width, words at the
 *  start, no surface but when hovered; its main one a weight up, what ends
 *  it red (`data-pa-danger`). */
const LINES = cn(
  "flex min-w-0 flex-col items-stretch",
  "[&_[data-variant]]:ms-0 [&_[data-variant]]:h-8 [&_[data-variant]]:w-full [&_[data-variant]]:justify-start [&_[data-variant]]:gap-2.5 [&_[data-variant]]:rounded-lg [&_[data-variant]]:border-transparent [&_[data-variant]]:bg-transparent [&_[data-variant]]:px-2 [&_[data-variant]]:text-sm [&_[data-variant]]:font-normal [&_[data-variant]]:text-foreground [&_[data-variant]_svg:not([class*='size-'])]:size-4",
  "[&_[data-variant]:hover]:bg-muted [&_[data-variant][data-state=open]]:bg-muted",
  "[&_[data-variant]_svg]:text-muted-foreground",
  "[&_[data-variant][data-pa-danger]]:text-red-600 dark:[&_[data-variant][data-pa-danger]]:text-red-400 [&_[data-variant][data-pa-danger]_svg]:text-current"
)

/** One part of the bubble: not drawn when it holds nothing; a hairline
 *  over it when a part before it holds something (`globals.css`). */
function Part({ name, children }: { name: string; children: ReactNode }) {
  return (
    <div
      className="flex min-w-0 flex-col gap-0.5 empty:hidden"
      data-pa-menu-part={name}
    >
      {children}
    </div>
  )
}

export interface RowMenuProps {
  ref?: Ref<RowMenuHandle>
  /** Its card's details, first. */
  details?: MenuDetails | null
  /** What it opens — its session, its task, its card. */
  open?: (() => void) | null
  /** What that is: its line says so ("Open the board task"). */
  openWhat?: OpenWhat
  openLabel?: string
  /** Its other ways in, after what it opens: its pull request, its
   *  reminder's card, its check's session. */
  views?: ReactNode
  /** What ends it: [Stop], [Stop following], [Delete] — red. */
  ends?: ReactNode
  /** Its [Ignore], last, apart. */
  dismiss?: ReactNode
  /** Its button's name ("More actions"). */
  label?: string
  /** Its button off (an act on the row under way). */
  disabled?: boolean
}

export function RowMenu({
  ref,
  details,
  open: openThing,
  openWhat,
  openLabel,
  views,
  ends,
  dismiss,
  label,
  disabled = false,
}: RowMenuProps) {
  const t = useTranslations("PersonalAgent.feed")
  const [shown, setShown] = useState(false)
  // Opened by a right click: the point it opens at, else its button.
  const [point, setPoint] = useState<{ x: number; y: number } | null>(null)
  useImperativeHandle(
    ref,
    () => ({
      openAt: (x, y) => {
        setPoint({ x, y })
        setShown(true)
      },
    }),
    []
  )
  const onOpenChange = (open: boolean) => {
    setShown(open)
    if (!open) setPoint(null)
  }
  // Its lines drawn all the time, into a node of its own that the bubble
  // takes in while open: a press still under way when it closes (a [Stop]
  // waiting on its answer) keeps its button off when it opens again.
  const [host] = useState(() =>
    typeof document === "undefined" ? null : document.createElement("div")
  )
  const lines = (
    <div
      className={LINES}
      onClick={(e) => {
        // Done with: closed. A button that opens a menu of its own keeps
        // it open under that menu; a line of that menu closes it; one that
        // is off does nothing.
        const hit = (e.target as Element).closest("button, [role=menuitem]")
        if (
          hit &&
          !hit.hasAttribute("aria-haspopup") &&
          !hit.matches(":disabled, [aria-disabled=true]")
        )
          onOpenChange(false)
      }}
    >
      <Part name="details">
        {details ? (
          <Button
            size="xs"
            variant="ghost"
            aria-pressed={details.open}
            onClick={details.onToggle}
            data-pa-unfold
          >
            {details.open ? (
              <ListChevronsDownUp aria-hidden />
            ) : (
              <ListChevronsUpDown aria-hidden />
            )}
            <span className="min-w-0 truncate">{details.label}</span>
            {details.open ? (
              <Check aria-hidden className="ms-auto text-foreground" />
            ) : null}
          </Button>
        ) : null}
      </Part>
      <Part name="views">
        {openThing ? (
          <OpenButton
            open={openThing}
            openWhat={openWhat}
            openLabel={openLabel}
          />
        ) : null}
        {views}
      </Part>
      <Part name="ends">{ends}</Part>
      <Part name="dismiss">{dismiss}</Part>
    </div>
  )
  return (
    <Popover open={shown} onOpenChange={onOpenChange}>
      {point && typeof document !== "undefined"
        ? createPortal(
            <PopoverAnchor asChild>
              <span
                aria-hidden
                className="pointer-events-none fixed size-0"
                style={{ left: point.x, top: point.y }}
              />
            </PopoverAnchor>,
            document.body
          )
        : null}
      <PopoverTrigger asChild>
        <Button
          size="icon-xs"
          variant="outline"
          // Round, as the buttons before it on the card's row, and as tall;
          // its ring alone until hovered or open.
          className="size-6 rounded-full bg-transparent text-muted-foreground hover:bg-muted hover:text-foreground aria-expanded:bg-muted aria-expanded:text-foreground dark:bg-transparent dark:hover:bg-muted"
          disabled={disabled}
          aria-label={label ?? t("more")}
          title={label ?? t("more")}
          data-pa-row-menu
        >
          <MoreHorizontal aria-hidden className="size-3.5" />
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align={point ? "start" : "end"}
        className="w-auto max-w-72 min-w-48 gap-0 rounded-xl p-1"
        data-pa-row-menu-items
        onInteractOutside={(e) => {
          // A menu one of its lines opened (a snooze's times) is drawn
          // apart from it: going into it is not leaving it.
          if (host?.querySelector("[aria-haspopup][aria-expanded=true]"))
            e.preventDefault()
        }}
      >
        {host ? (
          <div
            ref={(el) => {
              if (el && host.parentNode !== el) el.appendChild(host)
            }}
          />
        ) : (
          lines
        )}
      </PopoverContent>
      {host ? createPortal(lines, host) : null}
    </Popover>
  )
}
