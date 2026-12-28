"use client"

import type { LucideIcon } from "lucide-react"

import { Label } from "@/components/ui/label"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { cn } from "@/lib/utils"

/**
 * Bordered surface that groups related settings rows. Rows stacked inside one
 * card get a hairline between them, which is what makes options that belong
 * together (merge strategy + what happens to the worktree afterwards) read as
 * one decision instead of two unrelated lines.
 *
 * `bg-muted/40` rather than `bg-card`: in the light theme `--card` is the same
 * white as `--background`, so a card would only be an outline; muted gives a
 * faint fill in light mode and a slight lift over the dialog in dark mode.
 *
 * Lives in `shared/` because it is the house style for a settings surface, not
 * a task-board component: the task settings dialog was simply the first to use
 * it, and the custom-agent panel in Settings now shares it.
 */
export function SettingCard({
  className,
  ...props
}: React.ComponentProps<"div">) {
  return (
    <div
      className={cn(
        "divide-y divide-border/60 overflow-hidden rounded-xl border border-border/70 bg-muted/40",
        className
      )}
      {...props}
    />
  )
}

/**
 * An explanatory block on the same surface as the cards around it — for the
 * context a row's own description can't carry (what a whole tab is for, how
 * the values there are used). Kept card-shaped so a tab never drops back to
 * bare paragraphs floating between cards.
 */
export function SettingNote({
  icon: Icon,
  children,
  className,
}: {
  icon?: LucideIcon
  children: React.ReactNode
  className?: string
}) {
  return (
    <div
      className={cn(
        "flex gap-2.5 rounded-xl border border-border/70 bg-muted/40 p-3",
        className
      )}
    >
      {/* The wrapper is one text line tall (`leading-5`), so the glyph centers
          on the first line whatever its own size — a margin nudge would drift
          the moment either the icon or the type scale changes. */}
      {Icon ? (
        <span className="flex h-5 shrink-0 items-center">
          <Icon className="size-3.5 text-muted-foreground" aria-hidden="true" />
        </span>
      ) : null}
      <p className="text-xs leading-5 text-muted-foreground">{children}</p>
    </div>
  )
}

/**
 * A group of settings without a box of its own: what it is, what it is for,
 * then its cards or fields. For a surface that is a panel already (a drawer),
 * where a `SettingsSection` would put boxes in a box. Without a title — the
 * panel already says what this is — the explanation has the first line.
 */
export function SettingGroup({
  title,
  description,
  control,
  className,
  children,
  ...props
}: Omit<React.ComponentProps<"section">, "title"> & {
  title?: React.ReactNode
  description?: React.ReactNode
  /** Compact control at the end of the first line. */
  control?: React.ReactNode
}) {
  const explanation = description ? (
    <p className="min-w-0 text-xs leading-5 text-muted-foreground">
      {description}
    </p>
  ) : null
  return (
    <section className={cn("space-y-2", className)} {...props}>
      <div className="space-y-0.5 px-1">
        <div className="flex min-h-6 items-center justify-between gap-3">
          {title ? (
            <h3 className="min-w-0 text-sm font-medium">{title}</h3>
          ) : (
            explanation
          )}
          {control ? <div className="ms-auto shrink-0">{control}</div> : null}
        </div>
        {title ? explanation : null}
      </div>
      {children}
    </section>
  )
}

interface SettingRowProps {
  /** Small glyph in front of the title; purely decorative. */
  icon?: LucideIcon
  title: React.ReactNode
  /** One line explaining the setting, under the title. */
  description?: React.ReactNode
  /** Puts the explanation under the title and the control, over the row's
   *  whole width: beside a wide control it would be a narrow column. */
  descriptionBelow?: boolean
  /** Ties the title to the control it labels (`Switch`, `Input`, …). */
  htmlFor?: string
  /** Compact control pinned to the right of the title — switch, select, stepper. */
  control?: React.ReactNode
  /** Full-width control (input, textarea, agent picker) placed under the text. */
  children?: React.ReactNode
  className?: string
}

/**
 * One setting inside a {@link SettingCard}: label and explanation on the left,
 * a compact control on the right, and optionally a full-width control below.
 * Every option in the task settings dialog is rendered through this so the
 * rhythm (type sizes, paddings, where the control sits) can't drift row to row.
 */
export function SettingRow({
  icon: Icon,
  title,
  description,
  descriptionBelow = false,
  htmlFor,
  control,
  children,
  className,
}: SettingRowProps) {
  const phone = useMobileUi()
  // The phone has the control under the text already.
  const below = descriptionBelow && !phone && Boolean(control)
  const beside = below ? null : description
  return (
    <div className={cn("flex flex-col gap-2 p-3", className)}>
      {/* With an explanation under the title the control aligns to the title
          line; without one there is only that line, so the two center on each
          other instead of hanging off a taller control's top edge. */}
      <div
        className={cn(
          "flex justify-between gap-3",
          phone && SETTING_CONTROL_STACK_ROW,
          beside ? "items-start" : "items-center"
        )}
      >
        <div
          className={cn(
            "flex min-w-0 flex-col gap-1",
            phone && SETTING_CONTROL_STACK_TEXT
          )}
        >
          <Label htmlFor={htmlFor} className="gap-1.5 text-sm">
            {Icon ? (
              <Icon
                className="size-3.5 shrink-0 text-muted-foreground"
                aria-hidden="true"
              />
            ) : null}
            {title}
          </Label>
          {beside ? (
            <span className="text-xs leading-5 text-muted-foreground">
              {beside}
            </span>
          ) : null}
        </div>
        {control ? (
          <div
            className={cn("shrink-0", phone && SETTING_CONTROL_STACK_CONTROL)}
          >
            {control}
          </div>
        ) : null}
      </div>
      {below && description ? (
        <p className="-mt-1 text-xs leading-5 text-muted-foreground">
          {description}
        </p>
      ) : null}
      {children}
    </div>
  )
}

/**
 * How a row's control sits in the phone UI (`useMobileUi()`), shared by
 * {@link SettingRow} and `SettingsSection`. A phone is too narrow for a title
 * beside a `w-52` select — the title would be squeezed to a few words a line —
 * so a field (a select, an input, a text area; `data-field` marks anything
 * else that is one) goes under the text and fills the row's width. Anything
 * else (a switch, a button, a status badge) stays on the title's line, at its
 * end, where a phone's settings put it; one too wide to leave the title
 * `10rem` wraps under it, still at the end.
 *
 * All three are only added under the phone UI; the desktop's row is untouched.
 */
export const SETTING_CONTROL_STACK_ROW = "flex-wrap gap-y-2"
export const SETTING_CONTROL_STACK_TEXT = "flex-[1_1_10rem]"
export const SETTING_CONTROL_STACK_CONTROL = [
  "ms-auto max-w-full",
  "has-[>[role=combobox]]:basis-full [&>[role=combobox]]:w-full",
  // Not a hidden one: a switch inside a form keeps an aria-hidden input
  // beside it for the form's sake, and is still a switch.
  "has-[>input:not([aria-hidden])]:basis-full [&>input:not([aria-hidden])]:w-full",
  "has-[>textarea]:basis-full [&>textarea]:w-full",
  "has-[>[data-field]]:basis-full [&>[data-field]]:w-full",
].join(" ")
