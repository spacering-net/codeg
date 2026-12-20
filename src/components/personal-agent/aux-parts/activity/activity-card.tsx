"use client"

/** One card of the activity (C1) — every kind of thing drawn the same way,
 *  one column of blocks, each answering one question:
 *  - its head — what it is, where it stands, whose: its title, and under
 *    it a line of badges, each its icon before its words — first
 *    its state's word in its tone's colour, its icon before it (a beating
 *    dot while it moves) and when after it, quiet; whose, in its assistant's colour
 *    (its face before its name); from where;
 *  - its state box, when it has more to say — one round box, the theme's
 *    muted grey (a failure's red): a phrase on where it stands, what went
 *    wrong, why it waits, what it asks; and, under a hairline, where the
 *    work lives (its branch, its pull request);
 *  - its row of buttons — what is done with it: what moves it on from the
 *    start (what it asks answered first), its round "More" at the end,
 *    which holds the rest — its details shown or hidden, what it opens,
 *    what ends it, [Ignore]. Nothing else moving it on, what it opens is
 *    its one button instead;
 *  - its details, when shown: their sections straight on the card under
 *    the row, a dashed rule over each — the row stays where it is.
 *
 *  Its lines — three numbers for all of it: the card's inset, 12px all
 *  round, as every group's bar and row in the panel — every block starts
 *  and ends there (the title, whose line, the state box, the row's first
 *  button and its "More", its details' sections); 10px between one block
 *  and the next (14px across inside the state box, clear of its round
 *  ends); 6px from an icon to its words, and from one button to the
 *  next. */

import { type ComponentProps, type ReactElement, type ReactNode } from "react"
import { useLocale } from "next-intl"
import {
  Circle,
  CircleAlert,
  CircleCheck,
  CircleDashed,
  CircleX,
  Clock3,
  GitMerge,
  GitPullRequest,
  type LucideIcon,
} from "lucide-react"

import { Badge } from "@/components/ui/badge"
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip"

import { formatDate } from "@/lib/date-format"
import { cn } from "@/lib/utils"

import { PillAsWord, type PillTone } from "../kit/status-pill"
import { RowMenu, type RowMenuProps } from "./row-menu"

/** A state box's tones: a pill's, as its state's word is one. */
export type StateTone = PillTone

/** Every box but a failure's: the theme's muted ground, solid — a quiet
 *  inset on the card; its hairline the border's. */
const PLAIN = {
  panel: "bg-muted",
  rule: "border-border",
}

/** A tone's box, its beating dot and the hairline over its facts; and
 *  the ink of its state's word and of the icon before it. */
const TONES: Record<
  StateTone,
  {
    panel: string
    dot: string
    rule: string
    ink: string
    icon: LucideIcon
  }
> = {
  sky: {
    ...PLAIN,
    dot: "bg-sky-500 dark:bg-sky-400",
    ink: "text-sky-600 dark:text-sky-400",
    icon: CircleDashed,
  },
  amber: {
    ...PLAIN,
    dot: "bg-amber-500 dark:bg-amber-400",
    ink: "text-amber-600 dark:text-amber-400",
    icon: CircleAlert,
  },
  teal: {
    ...PLAIN,
    dot: "bg-teal-500 dark:bg-teal-400",
    ink: "text-teal-600 dark:text-teal-400",
    icon: GitMerge,
  },
  violet: {
    ...PLAIN,
    dot: "bg-violet-500 dark:bg-violet-400",
    ink: "text-violet-600 dark:text-violet-400",
    icon: GitPullRequest,
  },
  green: {
    ...PLAIN,
    dot: "bg-emerald-500 dark:bg-emerald-400",
    ink: "text-emerald-600 dark:text-emerald-400",
    icon: CircleCheck,
  },
  // What went wrong: its own red box.
  red: {
    panel: "bg-red-500/10 dark:bg-red-400/12",
    dot: "bg-red-500 dark:bg-red-400",
    rule: "border-red-600/20 dark:border-red-300/20",
    ink: "text-red-600 dark:text-red-400",
    icon: CircleX,
  },
  muted: {
    ...PLAIN,
    dot: "bg-muted-foreground/60",
    ink: "text-muted-foreground",
    icon: Circle,
  },
}

/** The lines of a card's words under its head: 12px on 18px. */
const LINE = "text-xs leading-[1.125rem]"

/** A dashed rule across the card, 1px high, in the border's colour. */
function DashedRule({ className }: { className?: string }) {
  return (
    <div
      aria-hidden
      className={cn(
        "h-px shrink-0 bg-[repeating-linear-gradient(to_right,var(--border)_0_3px,transparent_3px_6px)] rtl:bg-[repeating-linear-gradient(to_left,var(--border)_0_3px,transparent_3px_6px)]",
        className
      )}
    />
  )
}

/** Where it stands: its state's word and when, as badges under its title;
 *  the rest in its state box. */
export interface CardState {
  tone: StateTone
  /** Still moving: a dot beats before its word. */
  live?: boolean
  /** Its word's own colour and icon, where they say more than its box's
   *  tone (a routine on in green, paused in red, its box still grey). */
  mark?: { tone?: StateTone; icon?: LucideIcon }
  /** Its state's word, as a badge — a `StatusPill` (its chip) drawn as its
   *  word. */
  word?: ReactNode
  /** A phrase on where it stands: the box's first line. */
  what?: ReactNode
  /** When: after its word, in its badge (its own badge with no word). */
  time?: ReactNode
  /** That moment's timestamp: in full while the pointer is on its badge
   *  — its word's, even with no time after it (a word that says for how
   *  long). */
  at?: string | null
  /** What went wrong, or why it waits: under the line. */
  say?: { text: ReactNode; error?: boolean; mono?: boolean } | null
  /** Quieter lines under it. */
  notes?: ReactNode[]
  /** What it asks (its command, its question, its plan): the buttons
   *  answering it are on the card's row. */
  answer?: ReactNode
  /** Where the work lives: its last line (`FactLine`s, one after another,
   *  onto a next line when they do not fit), under a hairline. */
  facts?: ReactNode
}

/** Whether a state has anything for its box: its word and time are
 *  badges, not in it. */
function boxed(state: CardState): boolean {
  return (
    state.what != null ||
    state.say != null ||
    (state.notes?.length ?? 0) > 0 ||
    state.answer != null ||
    state.facts != null
  )
}

function StatePanel({ state }: { state: CardState }) {
  const tone = TONES[state.tone]
  const notes = state.notes ?? []
  // A line of the box's own over its facts: a hairline between.
  const above =
    state.what != null ||
    state.say != null ||
    notes.length > 0 ||
    state.answer != null
  return (
    <div
      className={cn(
        // Round as the buttons under it: a box of one line a pill (its
        // radius half its 34px), a taller one as round at its corners;
        // its words 14px in, clear of the curve.
        "flex min-w-0 flex-col gap-1.5 rounded-[calc(var(--radius)*1.7)] px-3.5 py-2",
        LINE,
        tone.panel
      )}
      data-pa-state-box={state.tone}
    >
      {state.what != null ? (
        <div
          className="line-clamp-2 min-w-0 break-words text-foreground"
          data-pa-state-what
        >
          {state.what}
        </div>
      ) : null}
      {state.say ? (
        <div
          title={
            typeof state.say.text === "string" ? state.say.text : undefined
          }
          className={cn(
            "line-clamp-2 min-w-0 break-words",
            state.say.mono && "font-mono text-[0.71875rem]",
            state.say.error
              ? "text-red-700 dark:text-red-300"
              : "text-foreground"
          )}
          data-pa-callout={state.say.error ? "error" : "wait"}
        >
          {state.say.text}
        </div>
      ) : null}
      {notes.map((note, i) => (
        <div
          key={i}
          className="min-w-0 break-words text-foreground/70"
          data-pa-state-note
        >
          {note}
        </div>
      ))}
      {state.answer ? (
        <div className="relative z-10 flex min-w-0 flex-wrap items-center gap-1.5">
          {state.answer}
        </div>
      ) : null}
      {state.facts ? (
        <div
          className={cn(
            "flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-foreground/75",
            above && cn("mt-0.5 border-t pt-2", tone.rule)
          )}
          data-pa-state-facts
        >
          {state.facts}
        </div>
      ) : null}
    </div>
  )
}

/** A badge under a card's title: 20px, an icon before its words — its
 *  words cut short before they wrap. */
export interface CardTag {
  key: string
  /** Before its words: an icon, */
  icon?: LucideIcon
  /** or what stands for one (an assistant's face). */
  lead?: ReactNode
  label: ReactNode
  /** An assistant's colour (`BotColor`, its face's): its words in it. */
  face?: string | null
  className?: string
  /** Its own data attributes. */
  data?: Record<string, string>
}

/** One badge of a card's line under its title. */
function TagBadge({
  icon: Icon,
  iconClassName,
  lead,
  face,
  after,
  className,
  children,
  ...props
}: {
  icon?: LucideIcon
  iconClassName?: string
  lead?: ReactNode
  face?: string | null
  /** After its words, kept whole while they are cut short. */
  after?: ReactNode
} & ComponentProps<"span">) {
  return (
    <Badge
      variant="outline"
      data-pa-face={face ?? undefined}
      className={cn(
        // No box round it, no line under it: its icon and its words.
        "h-5 max-w-full min-w-0 shrink gap-1 rounded-none border-0 bg-transparent px-0 font-normal text-muted-foreground",
        // In its face's colour, drawn toward the ink (a yellow's words
        // still read).
        face &&
          "font-medium text-[color-mix(in_oklab,var(--pa-body)_70%,var(--foreground))]",
        className
      )}
      {...props}
    >
      {Icon ? (
        <Icon aria-hidden className={cn("shrink-0", iconClassName)} />
      ) : null}
      {lead != null ? (
        <span aria-hidden className="flex shrink-0" data-pa-card-badge>
          {lead}
        </span>
      ) : null}
      <span className="min-w-0 truncate">{children}</span>
      {after}
    </Badge>
  )
}

/** A card's state's word as a badge, the first under its title: its
 *  tone's icon (a beating dot while it moves) and its word in its tone's
 *  ink — and when, after it, quiet: how long it has stood so, or when it
 *  next runs. */
/** A badge with the full moment it stands for over it while the pointer
 *  is on it: `2026年12月5日 14:32`. */
function FullTime({
  at,
  children,
}: {
  at: string | null | undefined
  children: ReactElement
}) {
  const locale = useLocale()
  const date = at ? new Date(at) : null
  if (!date || Number.isNaN(date.getTime())) return children
  const full = formatDate(date, locale, {
    dateStyle: "medium",
    timeStyle: "short",
  })
  return (
    <TooltipProvider delayDuration={300}>
      <Tooltip>
        <TooltipTrigger asChild>{children}</TooltipTrigger>
        <TooltipContent data-pa-state-at>{full}</TooltipContent>
      </Tooltip>
    </TooltipProvider>
  )
}

function StateBadge({ state }: { state: CardState }) {
  const tone = TONES[state.mark?.tone ?? state.tone]
  return (
    <FullTime at={state.at}>
      <TagBadge
        icon={state.live ? undefined : (state.mark?.icon ?? tone.icon)}
        iconClassName={tone.ink}
        lead={
          state.live ? (
            <span className="relative flex size-1.5" data-pa-state-live>
              <span
                className={cn(
                  "absolute inset-0 rounded-full opacity-60 motion-safe:animate-ping",
                  tone.dot
                )}
              />
              <span
                className={cn("relative size-full rounded-full", tone.dot)}
              />
            </span>
          ) : undefined
        }
        className={cn("font-medium", tone.ink)}
        data-pa-state-badge
        after={
          state.time != null ? (
            <span
              className="shrink-0 font-normal text-muted-foreground tabular-nums"
              data-pa-state-time
            >
              <span aria-hidden className="pe-1">
                ·
              </span>
              {state.time}
            </span>
          ) : undefined
        }
      >
        <span data-pa-state-word>
          <PillAsWord value>{state.word}</PillAsWord>
        </span>
      </TagBadge>
    </FullTime>
  )
}

/** A fact on a state box's last line: its icon, 6px, what it says (more
 *  facts after it, each a `Fact`). */
export function FactLine({
  icon: Icon,
  className,
  children,
  ...props
}: { icon: LucideIcon } & ComponentProps<"div">) {
  return (
    <div
      className={cn(
        "flex max-w-full min-w-0 items-center gap-1.5 overflow-hidden",
        className
      )}
      {...props}
    >
      <Icon aria-hidden className="size-3.5 shrink-0 opacity-70" />
      <div className="flex min-w-0 items-center gap-3 overflow-hidden">
        {children}
      </div>
    </div>
  )
}

/** A fact after the first on a `FactLine`: its own icon before it. */
export function Fact({
  icon: Icon,
  mono = false,
  className,
  children,
  ...props
}: {
  icon?: LucideIcon
  /** In the code face (a branch): it gives way first when the line is
   *  narrow. */
  mono?: boolean
} & ComponentProps<"span">) {
  return (
    <span
      className={cn(
        "inline-flex min-w-0 items-center gap-1.5",
        mono ? "shrink" : "shrink-0",
        className
      )}
      {...props}
    >
      {Icon ? (
        <Icon aria-hidden className="size-3.5 shrink-0 opacity-70" />
      ) : null}
      <span
        className={cn("min-w-0 truncate", mono && "font-mono")}
        dir={mono ? "ltr" : undefined}
      >
        {children}
      </span>
    </span>
  )
}

/** A section of a card's details: a dashed rule over it, its label, what
 *  it says under it. */
export function DetailSection({
  label,
  className,
  children,
  ...props
}: {
  label: ReactNode
  children?: ReactNode
} & Omit<ComponentProps<"section">, "children">) {
  return (
    <section
      className={cn("flex min-w-0 flex-col gap-0.5", LINE, className)}
      {...props}
    >
      <DashedRule className="mb-2.5" />
      <div className="min-w-0 font-medium text-muted-foreground">{label}</div>
      {children != null && children !== false ? (
        <div className="min-w-0 break-words text-foreground">{children}</div>
      ) : null}
    </section>
  )
}

/** An error's whole text: its lines kept whole — wider than the card, it
 *  scrolls; it never breaks inside a word. */
export function DetailCode({ className, ...props }: ComponentProps<"pre">) {
  return (
    <pre
      className={cn(
        "min-w-0 overflow-x-auto font-mono text-[0.71875rem] leading-[1.125rem] whitespace-pre text-red-700 [scrollbar-width:thin] dark:text-red-300",
        className
      )}
      {...props}
    />
  )
}

export interface CardDetails {
  open: boolean
  onToggle: () => void
  /** What they are — "Work details" — the same open or not: a line of its
   *  "More", a tick after it while they show. */
  label: string
  /** Its sections (`DetailSection`), drawn while open. */
  body: ReactNode
}

export interface ActivityCardProps extends Omit<
  ComponentProps<"div">,
  "title"
> {
  title: ReactNode
  /** Under the title, before its state's word and when: whose, from
   *  where. */
  tags?: CardTag[]
  state: CardState
  details?: CardDetails | null
  /** What moves it on: its buttons, from the start of its row — what it
   *  asks answered first. */
  acts?: ReactNode
  /** Its buttons all outlined: not one waiting on the owner, whose main
   *  one is filled. */
  quietActs?: boolean
  /** Its "More" (`RowMenu`), at the row's end — its details' line put
   *  first in it. */
  menu?: Omit<RowMenuProps, "details"> | null
  /** Just brought into view: marked a moment. */
  flash?: boolean
  /** Its assistant's colour (`BotColor`, its face's): its main button
   *  filled in it (globals.css), as in its conversation. */
  face?: string | null
}

/** The buttons on a card's row: round, 24px tall as its "More", their
 *  words alone (their icons are their lines' in a "More"). */
const ROW_BUTTONS = cn(
  "[&_[data-variant]]:h-6 [&_[data-variant]]:rounded-4xl [&_[data-variant]]:px-2.5",
  // Its leading icon; a trailing chevron (a menu of times) kept.
  "[&_[data-variant]>svg:first-child]:hidden",
  // A way in or a quiet one outlined too: every button on the row a pill.
  "[&_[data-variant=ghost]]:border-border [&_[data-variant=ghost]]:bg-input/30 [&_[data-variant=ghost]]:text-foreground [&_[data-variant=ghost]:hover]:bg-input/50"
)

/** A main button drawn outlined, as the others. */
const QUIET_MAIN = cn(
  "[&_[data-variant=default]]:border-border [&_[data-variant=default]]:bg-input/30 [&_[data-variant=default]]:text-foreground [&_[data-variant=default]:hover]:bg-input/50"
)

export function ActivityCard({
  title,
  tags = [],
  state,
  details,
  acts,
  quietActs = false,
  menu,
  flash = false,
  face,
  className,
  ...props
}: ActivityCardProps) {
  const more = menu != null || details != null
  const hasActs = acts != null && acts !== false
  const word = state.word != null
  const time = state.time != null
  return (
    <div
      role="listitem"
      data-pa-shape="card"
      data-pa-state={state.tone}
      data-pa-face={face ?? undefined}
      className={cn(
        // Flat on its group's card, a hairline under each but the last;
        // a little deeper while its "More" is open.
        "relative flex min-w-0 flex-col gap-2.5 border-b border-border/50 p-3 transition-colors last:border-b-0",
        "has-[[data-pa-row-menu][aria-expanded=true]]:bg-muted/40",
        flash && "bg-primary/10",
        className
      )}
      {...props}
    >
      <div className="flex min-w-0 flex-col gap-1.5">
        <div
          className="line-clamp-2 min-w-0 text-sm leading-5 font-medium break-words text-foreground"
          data-pa-card-title
        >
          {title}
        </div>
        {tags.length > 0 || word || time ? (
          // Too many for one line, they go on to the next.
          <div
            className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1"
            data-pa-card-sub
          >
            {word ? <StateBadge state={state} /> : null}
            {tags.map((tag) => (
              <TagBadge
                key={tag.key}
                icon={tag.icon}
                lead={tag.lead}
                face={tag.face}
                className={tag.className}
                {...tag.data}
              >
                {tag.label}
              </TagBadge>
            ))}
            {time && !word ? (
              // When, with no word to go after.
              <FullTime at={state.at}>
                <TagBadge
                  icon={Clock3}
                  className="tabular-nums"
                  data-pa-state-time
                >
                  {state.time}
                </TagBadge>
              </FullTime>
            ) : null}
          </div>
        ) : null}
      </div>
      {boxed(state) ? <StatePanel state={state} /> : null}
      {hasActs || more ? (
        // Its first button's edge and its "More"'s on the card's inset;
        // too many for one line, the buttons go on to the next, the
        // "More" kept at the end of the first.
        <div className="flex min-w-0 items-start gap-1.5" data-pa-card-acts>
          {hasActs ? (
            <div
              className={cn(
                "flex min-w-0 flex-1 flex-wrap items-center gap-1.5",
                ROW_BUTTONS,
                quietActs && QUIET_MAIN
              )}
              data-pa-card-acts-lead
            >
              {acts}
            </div>
          ) : null}
          {more ? (
            <span className="ms-auto flex shrink-0">
              <RowMenu
                {...menu}
                details={
                  details
                    ? {
                        open: details.open,
                        onToggle: details.onToggle,
                        label: details.label,
                      }
                    : null
                }
              />
            </span>
          ) : null}
        </div>
      ) : null}
      {details?.open ? (
        // Under the row, which stays where it is; straight on the card, no
        // box round them.
        <div
          className="flex min-w-0 flex-col gap-2.5"
          data-pa-card-details
          data-pa-row-details
        >
          {details.body}
        </div>
      ) : null}
    </div>
  )
}
