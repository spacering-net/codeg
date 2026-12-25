"use client"

import type { ReactNode } from "react"
import { Lock } from "lucide-react"

import { cn } from "@/lib/utils"

import { onboardingSectionId, type OnboardingStep } from "./onboarding-steps"

interface OnboardingSectionProps {
  step: OnboardingStep
  /** The section's number on the page. */
  index: number
  title: ReactNode
  description?: ReactNode
  /** Beside the heading: the section's own buttons. */
  aside?: ReactNode
  /** Not reached yet: shows `lockedHint` instead of the content. */
  locked?: boolean
  lockedHint?: ReactNode
  children?: ReactNode
}

/** One section of the onboarding page: a landmark region with its heading. */
export function OnboardingSection({
  step,
  index,
  title,
  description,
  aside,
  locked = false,
  lockedHint,
  children,
}: OnboardingSectionProps) {
  const id = onboardingSectionId(step)
  const headingId = `${id}-heading`
  return (
    <section
      id={id}
      aria-labelledby={headingId}
      data-locked={locked || undefined}
      className={cn(
        "scroll-mt-6 rounded-xl border bg-card p-5",
        locked && "bg-transparent"
      )}
    >
      <div className="flex items-start gap-3">
        <span
          aria-hidden
          className={cn(
            "flex size-6 shrink-0 items-center justify-center rounded-full border text-xs font-medium tabular-nums",
            locked
              ? "text-muted-foreground"
              : "border-primary bg-primary text-primary-foreground"
          )}
        >
          {locked ? <Lock className="size-3" /> : index}
        </span>
        <div className="min-w-0 flex-1 space-y-1">
          <h2
            id={headingId}
            className={cn(
              "text-base leading-6 font-semibold",
              locked && "text-muted-foreground"
            )}
          >
            {title}
          </h2>
          {!locked && description && (
            <p className="text-sm text-muted-foreground">{description}</p>
          )}
          {locked && lockedHint && (
            <p className="text-xs text-muted-foreground">{lockedHint}</p>
          )}
        </div>
        {!locked && aside && (
          <div className="flex shrink-0 items-center gap-2">{aside}</div>
        )}
      </div>
      {!locked && children && <div className="mt-4 ps-9">{children}</div>}
    </section>
  )
}
