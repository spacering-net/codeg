import { describe, expect, it } from "vitest"

import {
  ONBOARDING_STEPS,
  isTaskVisit,
  openingStep,
  parseOnboardingStep,
  reachedRank,
  resumeQuery,
  stepRank,
  welcomeAddress,
} from "./onboarding-steps"

describe("onboarding steps", () => {
  it("has its steps in order", () => {
    expect(ONBOARDING_STEPS).toEqual(["welcome", "agents", "history", "done"])
    expect(ONBOARDING_STEPS.map((step) => stepRank(step))).toEqual([0, 1, 2, 3])
  })

  it("reads only known ?section= values", () => {
    expect(parseOnboardingStep("agents")).toBe("agents")
    expect(parseOnboardingStep("bogus")).toBeNull()
    expect(parseOnboardingStep(null)).toBeNull()
  })

  it("unlocks up to the saved step or a link, and everything once done", () => {
    expect(reachedRank({ step: "agents" }, null)).toBe(1)
    expect(reachedRank({ step: "welcome" }, "history")).toBe(2)
    expect(reachedRank({ step: "history" }, "agents")).toBe(2)
    expect(reachedRank({ done: true, step: "agents" }, null)).toBe(3)
  })

  it("opens at the link, else where the user left, else at the start", () => {
    expect(openingStep({ step: "history" }, null)).toBe("history")
    expect(openingStep({ step: "history" }, "agents")).toBe("agents")
    expect(openingStep({ done: true, step: "done" }, null)).toBe("welcome")
    expect(openingStep({ done: true, step: "done" }, "agents")).toBe("agents")
  })

  it("is a task only when a finished one is opened past its start", () => {
    expect(isTaskVisit({ done: true, step: "done" }, "agents")).toBe(true)
    expect(isTaskVisit({ done: true, step: "done" }, "welcome")).toBe(false)
    expect(isTaskVisit({ done: true, step: "done" }, null)).toBe(false)
    expect(isTaskVisit({ step: "agents" }, "agents")).toBe(false)
  })

  it("carries the workspace's entry query to /welcome and back", () => {
    expect(welcomeAddress("")).toBe("/welcome")
    expect(welcomeAddress("?")).toBe("/welcome")
    const address = welcomeAddress("?srn=ok&harness=a%20b")
    const next = new URL(address, "http://codeg.test").searchParams.get("next")
    expect(resumeQuery(next)).toBe("?srn=ok&harness=a%20b")
  })

  it("hands back only a query, never a path", () => {
    expect(resumeQuery(null)).toBe("")
    expect(resumeQuery("")).toBe("")
    expect(resumeQuery("//evil.test/x")).toBe("")
    expect(resumeQuery("/settings")).toBe("")
  })
})
