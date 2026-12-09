import { describe, expect, it } from "vitest"
import { prBodyPreview, prSourceLine } from "./pr-body-preview"
// Shared with `forge::deliver`'s Rust test: both sides must build exactly
// these lines and bodies.
import fixture from "./pr-source-line.fixture.json"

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

  it("names an extension's source as the backend does", () => {
    for (const c of fixture.lines) {
      expect(
        prSourceLine({ label: c.label, key: c.key, url: c.url }),
        c.label
      ).toBe(c.line)
    }
    for (const c of fixture.bodies) {
      expect(
        prBodyPreview({
          description: c.description,
          taskId: c.taskId,
          issues: null,
          closes: new Set(),
          source: c.source,
        })
      ).toBe(c.body)
    }
  })

  it("leaves a forge task's body alone", () => {
    const body = prBodyPreview({
      description: "",
      taskId: 12,
      issues: [{ number: 7, url: "https://github.com/a/b/issues/7" }],
      closes: new Set([7]),
      source: { label: "Jira", key: "WEB-1", url: null },
    })
    expect(body).not.toContain("Source:")
  })
})
