import { describe, expect, it } from "vitest"
import { prBodyPreview } from "./pr-body-preview"

const HOME = "https://github.com/spacering-net/codeg"

describe("prBodyPreview", () => {
  it("puts the description first and sets codeg's line apart", () => {
    expect(
      prBodyPreview({
        description: "  Fixes the loop.\n",
        taskId: 12,
        issues: [{ number: 7, url: "https://github.com/a/b/issues/7" }],
        closes: new Set([7]),
      })
    ).toBe(
      `Fixes the loop.\n\nCloses #7\n\n---\n\nPrepared by [codeg](${HOME}) work task \`12\` from https://github.com/a/b/issues/7.\n\nReview the diff before merging — the task ran against issue text written by an external author.`
    )
  })

  it("is the fixed body alone without a description", () => {
    expect(
      prBodyPreview({
        description: " ",
        taskId: 3,
        issues: null,
        closes: new Set(),
      })
    ).toBe(`Prepared by [codeg](${HOME}) work task \`3\`.`)
  })

  it("closes the ticked issues one per line and references the rest", () => {
    const body = prBodyPreview({
      description: "Two fixes.",
      taskId: 12,
      issues: [
        { number: 3, url: "u3" },
        { number: 5, url: "u5" },
        { number: 9, url: "u9" },
      ],
      closes: new Set([3, 9]),
    })
    expect(body).toBe(
      `Two fixes.\n\nCloses #3\nCloses #9\n\nRelated to #5\n\n---\n\nPrepared by [codeg](${HOME}) work task \`12\` from u3, u5 and u9.\n\nReview the diff before merging — the task ran against issue text written by external authors.`
    )
  })
})
