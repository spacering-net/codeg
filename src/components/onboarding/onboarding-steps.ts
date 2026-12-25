import type { OnboardingState } from "@/lib/agent-contract"

export type OnboardingStep = OnboardingState["step"]

/** The page's sections, top to bottom; each unlocks the next. */
export const ONBOARDING_STEPS: readonly OnboardingStep[] = [
  "welcome",
  "agents",
  "history",
  "done",
]

export function stepRank(step: OnboardingStep): number {
  return ONBOARDING_STEPS.indexOf(step)
}

/** A `?section=` value, or `null` when it names no section. */
export function parseOnboardingStep(
  value: string | null | undefined
): OnboardingStep | null {
  return ONBOARDING_STEPS.find((step) => step === value) ?? null
}

/** The DOM id of a section, for `?section=` links and scrolling. */
export function onboardingSectionId(step: OnboardingStep): string {
  return `onboarding-${step}`
}

/** How far the page is unlocked: everything once onboarding is done. */
export function reachedRank(
  state: OnboardingState,
  linked: OnboardingStep | null
): number {
  if (state.done) return stepRank("done")
  return Math.max(stepRank(state.step), linked ? stepRank(linked) : 0)
}

/**
 * `/welcome` for a first run, the workspace's entry query (`?srn=`,
 * `?harness=`, see `lib/workspace-address.ts`) carried in `next` so the way
 * out can hand it back.
 */
export function welcomeAddress(search: string): string {
  return search.length > 1
    ? `/welcome?next=${encodeURIComponent(search)}`
    : "/welcome"
}

/** The query `next` carried, `""` for none: only ever a query, never a path. */
export function resumeQuery(next: string | null): string {
  return next?.startsWith("?") ? next : ""
}

export function scrollToSection(step: OnboardingStep): void {
  // After the commit that unlocked it, so its content is there to scroll to.
  requestAnimationFrame(() => {
    document
      .getElementById(onboardingSectionId(step))
      ?.scrollIntoView({ behavior: "smooth", block: "start" })
  })
}
