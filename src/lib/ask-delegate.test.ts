import { describe, expect, it } from "vitest"

import { delegatesPlan, delegatesQuestion } from "./ask-delegate"

describe("what the assistant answers", () => {
  const both = { bot_id: 1, questions: true, plans: true }
  it("questions, but not one asking for a secret", () => {
    expect(delegatesQuestion(both, [{ is_secret: false }])).toBe(true)
    expect(delegatesQuestion(both, [{}, { is_secret: true }])).toBe(false)
    expect(delegatesQuestion({ ...both, questions: false }, [])).toBe(false)
    expect(delegatesQuestion(null, [])).toBe(false)
  })

  it("plans", () => {
    expect(delegatesPlan(both)).toBe(true)
    expect(delegatesPlan({ ...both, plans: false })).toBe(false)
  })
})
