"use client"

import { useTranslations } from "next-intl"
import { Check } from "lucide-react"

import { cn } from "@/lib/utils"

import {
  ONBOARDING_STEPS,
  stepRank,
  type OnboardingStep,
} from "./onboarding-steps"
import { STEP_COLUMN } from "./step-frame"

interface StepIndicatorProps {
  current: OnboardingStep
  /** The rank of the last step that can be opened. */
  reached: number
  disabled?: boolean
  onSelect: (step: OnboardingStep) => void
}

/** Where the user is and what is left; any step reached can be gone to. On a
 *  narrow screen only the current one is named, the others are numbers. */
export function StepIndicator({
  current,
  reached,
  disabled = false,
  onSelect,
}: StepIndicatorProps) {
  const t = useTranslations("Onboarding.steps")
  const now = stepRank(current)
  const last = ONBOARDING_STEPS.length - 1
  return (
    <nav aria-label={t("label")} className="shrink-0 border-b">
      <ol className={cn(STEP_COLUMN, "flex h-12 items-center gap-3")}>
        {ONBOARDING_STEPS.map((step, rank) => {
          const passed = rank < now
          const name = t(step)
          return (
            <li
              key={step}
              className={cn(
                "flex min-w-0 items-center gap-3",
                rank < last && "flex-1"
              )}
            >
              <button
                type="button"
                aria-label={passed ? t("passed", { step: name }) : undefined}
                aria-current={rank === now ? "step" : undefined}
                disabled={disabled || rank > reached}
                onClick={rank === now ? undefined : () => onSelect(step)}
                className={cn(
                  "-m-1 flex shrink-0 items-center gap-2 rounded-full p-1 text-xs transition-colors outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50",
                  rank === now
                    ? "font-medium text-foreground"
                    : "text-muted-foreground enabled:hover:text-foreground"
                )}
              >
                <span
                  aria-hidden
                  className={cn(
                    "flex size-5 shrink-0 items-center justify-center rounded-full border border-transparent tabular-nums",
                    rank === now && "bg-primary text-primary-foreground",
                    passed && "bg-primary/10 text-primary",
                    rank > now && "border-border",
                    rank > reached && "opacity-60"
                  )}
                >
                  {passed ? <Check className="size-3" /> : rank + 1}
                </span>
                <span
                  className={cn(
                    rank !== now && "max-sm:sr-only",
                    rank > reached && "opacity-60"
                  )}
                >
                  {name}
                </span>
              </button>
              {rank < last ? (
                <span aria-hidden className="h-px min-w-2 flex-1 bg-border" />
              ) : null}
            </li>
          )
        })}
      </ol>
    </nav>
  )
}
