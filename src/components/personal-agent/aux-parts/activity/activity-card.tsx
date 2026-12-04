"use client"

/** One card of the activity (C1) — every kind of thing drawn the same way,
 *  one column of blocks, each answering one question:
 *  - its head — what it is and whose: its title, and under it whose (the
 *    assistant's face before its name) and from where;
 *  - its state box — where it stands, and whether it waits on the owner:
 *    one round box, a fixed light grey (a failure's red) — its state's
 *    word and a phrase after it, when at its end (a beating dot
 *    before it while it moves); what went wrong, why it waits, what it
 *    asks; and, under a hairline, where the work lives (its branch, its
 *    pull request);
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

import { type ComponentProps, type ReactNode } from "react"
import { type LucideIcon } from "lucide-react"

import { cn } from "@/lib/utils"

import { PillAsWord, type PillTone } from "../kit/status-pill"
import { RowMenu, type RowMenuProps } from "./row-menu"

/** A state box's tones: a pill's, as its state's word is one. */
export type StateTone = PillTone

/** Every box but a failure's: the theme's muted ground, solid — a quiet
 *  inset on the card; its hairline the border's. Its word in the card's
 *  own ink; only a beating dot says it moves. */
const PLAIN = {
  panel: "bg-muted",
  rule: "border-border",
  word: "text-foreground",
}

/** A tone's box, its beating dot, its word and the hairline over its
 *  facts. */
const TONES: Record<
  StateTone,
  { panel: string; dot: string; word: string; rule: string }
> = {
  sky: { ...PLAIN, dot: "bg-sky-500 dark:bg-sky-400" },
  amber: { ...PLAIN, dot: "bg-amber-500 dark:bg-amber-400" },
  teal: { ...PLAIN, dot: "bg-teal-500 dark:bg-teal-400" },
  violet: { ...PLAIN, dot: "bg-violet-500 dark:bg-violet-400" },
  green: { ...PLAIN, dot: "bg-emerald-500 dark:bg-emerald-400" },
  // What went wrong: its own red box, its word red.
  red: {
    panel: "bg-red-500/10 dark:bg-red-400/12",
    dot: "bg-red-500 dark:bg-red-400",
    word: "text-red-700 dark:text-red-300",
    rule: "border-red-600/20 dark:border-red-300/20",
  },
  muted: { ...PLAIN, dot: "bg-muted-foreground/60" },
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

/** Where it stands, as its state box says it. */
export interface CardState {
  tone: StateTone
  /** Still moving: a dot beats before its time. */
  live?: boolean
  /** Its state's word: a `StatusPill` (its chip) is drawn as its word. */
  word?: ReactNode
  /** A phrase after the word. */
  what?: ReactNode
  /** When, at the line's end. */
  time?: ReactNode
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

function StatePanel({ state }: { state: CardState }) {
  const tone = TONES[state.tone]
  const notes = state.notes ?? []
  const right = state.time != null || state.live
  return (
    <div
      className={cn(
        // Round as the buttons under it: a box of one line a pill (its
        // radius half its 34px), a taller one as round at its corners;
        // its words 14px in, clear of the curve.
        "flex min-w-0 flex-col gap-1.5 rounded-[1.0625rem] px-3.5 py-2",
        LINE,
        tone.panel
      )}
      data-pa-state={state.tone}
    >
      <div className="flex min-w-0 items-center gap-1.5" data-pa-state-line>
        {state.word != null ? (
          <span
            className={cn(
              "flex min-w-0 shrink items-center font-semibold whitespace-nowrap",
              tone.word
            )}
            data-pa-state-word
          >
            <PillAsWord value>{state.word}</PillAsWord>
          </span>
        ) : null}
        {state.what != null ? (
          <span
            className={cn(
              "min-w-0 shrink-[3] truncate",
              // No word before it: it is what the line says.
              state.word != null ? "text-foreground/70" : "text-foreground"
            )}
            data-pa-state-what
          >
            {state.what}
          </span>
        ) : null}
        {right ? (
          <span
            className="ms-auto flex shrink-0 items-center gap-1.5 ps-1.5 whitespace-nowrap text-muted-foreground tabular-nums"
            data-pa-state-time
          >
            {state.live ? (
              <span
                aria-hidden
                className="relative flex size-1.5"
                data-pa-state-live
              >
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
            ) : null}
            {state.time}
          </span>
        ) : null}
      </div>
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
            "mt-0.5 flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 border-t pt-2 text-foreground/75",
            tone.rule
          )}
          data-pa-state-facts
        >
          {state.facts}
        </div>
      ) : null}
    </div>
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
  /** Before whose line: the assistant's face. */
  badge?: ReactNode
  title: ReactNode
  /** Under the title: whose, from where. */
  sub?: ReactNode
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
}

/** The buttons on a card's row: round, 28px tall as its "More", their
 *  words alone (their icons are their lines' in a "More"). */
const ROW_BUTTONS = cn(
  "[&_[data-variant]]:h-7 [&_[data-variant]]:rounded-full [&_[data-variant]]:px-3",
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
  badge,
  title,
  sub,
  state,
  details,
  acts,
  quietActs = false,
  menu,
  flash = false,
  className,
  ...props
}: ActivityCardProps) {
  const more = menu != null || details != null
  const hasActs = acts != null && acts !== false
  return (
    <div
      role="listitem"
      data-pa-shape="card"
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
      <div className="flex min-w-0 flex-col gap-1">
        <div
          className="line-clamp-2 min-w-0 text-sm leading-5 font-medium break-words text-foreground"
          data-pa-card-title
        >
          {title}
        </div>
        {sub != null || badge ? (
          <div
            className="flex min-w-0 items-center gap-1.5 text-xs leading-4 text-muted-foreground"
            data-pa-card-sub
          >
            {badge ? (
              <span className="flex shrink-0" data-pa-card-badge>
                {badge}
              </span>
            ) : null}
            {sub != null ? (
              <span className="min-w-0 truncate">{sub}</span>
            ) : null}
          </div>
        ) : null}
      </div>
      <StatePanel state={state} />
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
