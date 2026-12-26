import type { OnboardingState } from "@/lib/agent-contract"

export type OnboardingStep = OnboardingState["step"]

/** The page's steps, in their order; each unlocks the next. */
export const ONBOARDING_STEPS: readonly OnboardingStep[] = [
  "welcome",
  "agents",
  "history",
  "done",
]

export function stepRank(step: OnboardingStep): number {
  return ONBOARDING_STEPS.indexOf(step)
}

/** A `?section=` value, or `null` when it names no step. */
export function parseOnboardingStep(
  value: string | null | undefined
): OnboardingStep | null {
  return ONBOARDING_STEPS.find((step) => step === value) ?? null
}

/** How far the page is unlocked: everything once onboarding is done. */
export function reachedRank(
  state: OnboardingState,
  linked: OnboardingStep | null
): number {
  if (state.done) return stepRank("done")
  return Math.max(stepRank(state.step), linked ? stepRank(linked) : 0)
}

/** The step the page opens at: the linked one, else where the user left, or
 *  the first again once they had finished. */
export function openingStep(
  state: OnboardingState,
  linked: OnboardingStep | null
): OnboardingStep {
  return linked ?? (state.done ? "welcome" : state.step)
}

/** Whether a finished onboarding was opened for one of its steps alone ("Set
 *  up agents", a readiness link). Opened at the first, it is gone through as
 *  a whole again. */
export function isTaskVisit(
  state: OnboardingState,
  linked: OnboardingStep | null
): boolean {
  return state.done === true && linked !== null && linked !== "welcome"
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
