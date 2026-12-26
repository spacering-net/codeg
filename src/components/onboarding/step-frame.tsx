"use client"

import { useEffect, useId, useRef, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { Loader2 } from "lucide-react"

import { Button } from "@/components/ui/button"
import { ScrollArea } from "@/components/ui/scroll-area"
import { cn } from "@/lib/utils"

/** The one column the step indicator, the steps and the footer line up on. */
export const STEP_COLUMN = "mx-auto w-full max-w-2xl px-4 sm:px-6"

/** What every step gets from the page. */
export interface StepNav {
  /** The user came here from another step, not by opening the page: the
   *  heading takes the focus and the step fades in. */
  moved: boolean
  /** Onboarding is over and only this was asked for ("Set up agents"): the
   *  step ends the visit instead of leading to the next one. */
  task: boolean
  /** Something is under way that nothing here may interrupt. */
  busy: boolean
  /** The step before; none on the first one. */
  onBack?: () => void
  /** The next step, or out of a task. */
  onNext: () => void
  /** The quiet way out. */
  leave?: FooterAction
}

export interface FooterAction {
  label: string
  onClick: () => void
  disabled?: boolean
  /** Under way: a spinner, and it can't be pressed again. */
  busy?: boolean
  /** Not what the step is for: leaving an optional one out. */
  quiet?: boolean
}

interface StepFrameProps {
  nav: StepNav
  title: ReactNode
  description?: ReactNode
  /** Beside the heading: the step's own buttons. */
  aside?: ReactNode
  /** A picture over the heading: everything is centered under it. */
  hero?: ReactNode
  /** The content fills the room and scrolls by itself. */
  fill?: boolean
  /** The one thing to press next, always in the same place. */
  primary: FooterAction
  /** The quiet button before it; the way out unless the step has its own. */
  secondary?: FooterAction
  children?: ReactNode
}

/** One step: its heading and content, scrolling between the step indicator
 *  and the footer, and the footer's buttons. */
export function StepFrame({
  nav,
  title,
  description,
  aside,
  hero,
  fill = false,
  primary,
  secondary = nav.leave,
  children,
}: StepFrameProps) {
  const t = useTranslations("Onboarding")
  const headingId = useId()
  const heading = useRef<HTMLHeadingElement>(null)
  const { moved } = nav

  useEffect(() => {
    if (moved) heading.current?.focus({ preventScroll: true })
  }, [moved])

  const content = (
    <div
      className={cn(
        STEP_COLUMN,
        "flex flex-col",
        hero
          ? "min-h-full items-center justify-center gap-6 py-8 text-center"
          : fill
            ? "h-full gap-2 pt-6"
            : "gap-4 py-6",
        moved && "duration-200 motion-safe:animate-in motion-safe:fade-in-0"
      )}
    >
      {hero ? <div aria-hidden>{hero}</div> : null}
      <div className="space-y-1">
        <div className="flex min-h-8 items-center justify-between gap-3">
          <h1
            ref={heading}
            id={headingId}
            tabIndex={-1}
            className="min-w-0 flex-1 text-xl font-semibold tracking-tight outline-none"
          >
            {title}
          </h1>
          {aside ? (
            <div className="flex shrink-0 items-center gap-1">{aside}</div>
          ) : null}
        </div>
        {description ? (
          <p className="text-sm text-muted-foreground">{description}</p>
        ) : null}
      </div>
      {children}
    </div>
  )

  return (
    <>
      <main aria-labelledby={headingId} className="min-h-0 flex-1">
        {fill ? (
          content
        ) : (
          <ScrollArea className="h-full" defer={false}>
            {content}
          </ScrollArea>
        )}
      </main>
      <footer className="shrink-0 border-t">
        <div
          className={cn(
            STEP_COLUMN,
            "flex min-h-14 flex-wrap items-center gap-2 py-2.5"
          )}
        >
          {nav.onBack ? (
            <Button
              type="button"
              variant="ghost"
              // Its label, not its padding, starts where the column does.
              className="-ms-3"
              disabled={nav.busy}
              onClick={nav.onBack}
            >
              {t("back")}
            </Button>
          ) : nav.task ? null : (
            <p className="min-w-0 flex-1 text-xs text-muted-foreground max-sm:hidden">
              {t("footerHint")}
            </p>
          )}
          <div className="ms-auto flex items-center gap-2">
            {secondary ? (
              <Button
                type="button"
                variant="ghost"
                disabled={nav.busy || secondary.disabled}
                onClick={secondary.onClick}
              >
                {secondary.label}
              </Button>
            ) : null}
            <Button
              type="button"
              variant={primary.quiet ? "outline" : "default"}
              className="min-w-24"
              disabled={nav.busy || primary.busy || primary.disabled}
              onClick={primary.onClick}
            >
              {primary.busy ? (
                <Loader2 className="animate-spin" aria-hidden />
              ) : null}
              {primary.label}
            </Button>
          </div>
        </div>
      </footer>
    </>
  )
}
