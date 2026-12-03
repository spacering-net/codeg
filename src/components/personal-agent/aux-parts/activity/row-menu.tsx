"use client"

/** A row's "More" (C1): what is done with it — what it opens, its details
 *  shown or hidden, its own buttons, [Stop], [Ignore] — in a bubble off one
 *  button at its end (or where the row was right clicked), each a line of
 *  it, each with its icon. The buttons are the row's own,
 *  drawn as the bubble's lines, and kept drawn while it is closed;
 *  pressing one closes it, but for one that opens a menu of its own (a
 *  snooze's times). */

import { useImperativeHandle, useState, type ReactNode, type Ref } from "react"
import { createPortal } from "react-dom"
import { useTranslations } from "next-intl"
import {
  ArrowUpRight,
  Bot,
  ListChevronsDownUp,
  ListChevronsUpDown,
  MessageSquare,
  MessageSquareText,
  MoreHorizontal,
  Repeat,
  SquareKanban,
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
  routine: Repeat,
}

/** Opens a row's "More" from outside its button: where it was right
 *  clicked. */
export interface RowMenuHandle {
  openAt: (x: number, y: number) => void
}

/** The row's buttons as the bubble's lines: full width, words at the
 *  start, no surface but when hovered; its main one in the accent's
 *  colour, a stop red. */
const LINES = cn(
  "flex min-w-0 flex-col items-stretch gap-0.5",
  "[&_[data-variant]]:ms-0 [&_[data-variant]]:h-8 [&_[data-variant]]:w-full [&_[data-variant]]:justify-start [&_[data-variant]]:gap-2 [&_[data-variant]]:rounded-lg [&_[data-variant]]:border-transparent [&_[data-variant]]:bg-transparent [&_[data-variant]]:px-2 [&_[data-variant]]:text-sm [&_[data-variant]]:font-normal [&_[data-variant]]:text-foreground",
  "[&_[data-variant]:hover]:bg-muted [&_[data-variant][data-state=open]]:bg-muted",
  "[&_[data-variant]_svg]:text-muted-foreground",
  "[&_[data-variant][data-variant=default]]:font-medium [&_[data-variant][data-variant=default]]:text-primary",
  "[&_[data-variant][data-pa-row-stop]]:text-red-600 [&_[data-variant][data-pa-task-act=stop]]:text-red-600 dark:[&_[data-variant][data-pa-row-stop]]:text-red-400 dark:[&_[data-variant][data-pa-task-act=stop]]:text-red-400"
)

export function RowMenu({
  ref,
  open: openThing,
  openWhat,
  openLabel,
  toggle,
  toggleLabel,
  expanded,
  dismiss,
  children,
}: {
  ref?: Ref<RowMenuHandle>
  /** What it opens — its session, its task, its card. */
  open?: (() => void) | null
  /** What that is: its line says so ("Open the board task"). */
  openWhat?: OpenWhat
  openLabel?: string
  /** Shows or hides its details in place. */
  toggle?: (() => void) | null
  toggleLabel?: string
  expanded?: boolean
  /** Its [Ignore], last, apart. */
  dismiss?: ReactNode
  /** Its own buttons. */
  children?: ReactNode
}) {
  const t = useTranslations("PersonalAgent.feed")
  const tt = useTranslations("PersonalAgent.today")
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
  const OpenIcon = openWhat ? OPEN_ICONS[openWhat] : ArrowUpRight
  // Its lines drawn all the time, into a node of its own that the bubble
  // takes in while open: a press still under way when it closes (a [Stop]
  // waiting on its answer) keeps its button off when it opens again.
  const [host] = useState(() =>
    typeof document === "undefined" ? null : document.createElement("div")
  )
  const rest = children != null && children !== false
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
      {openThing ? (
        <Button
          size="xs"
          variant="ghost"
          onClick={openThing}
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
      ) : null}
      {toggle ? (
        <Button
          size="xs"
          variant="ghost"
          onClick={toggle}
          aria-expanded={expanded}
          data-pa-row-menu-toggle
        >
          {expanded ? (
            <ListChevronsDownUp aria-hidden />
          ) : (
            <ListChevronsUpDown aria-hidden />
          )}
          {toggleLabel}
        </Button>
      ) : null}
      {children}
      {dismiss ? (
        <>
          {openThing || toggle || rest ? (
            <div role="separator" className="mx-1 my-1 h-px bg-border" />
          ) : null}
          {dismiss}
        </>
      ) : null}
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
          variant="ghost"
          className="text-muted-foreground hover:text-foreground"
          aria-label={t("more")}
          title={t("more")}
          data-pa-row-menu
        >
          <MoreHorizontal aria-hidden className="size-4" />
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align={point ? "start" : "end"}
        className="w-auto max-w-72 min-w-40 gap-0 p-1"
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
