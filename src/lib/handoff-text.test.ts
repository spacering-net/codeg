import { describe, expect, it } from "vitest"

import { isHandoffText, parseHandoffText } from "./handoff-text"
/** As the Rust side writes it: its test checks it against the same file. */
import sample from "../../src-tauri/crates/codeg-protocol/tests/fixtures/handoff/bundle.json"

/** A bundle of `sections`, as `render` puts one together. */
function bundle(sections: string, holder = 'dispatch="d1"'): string {
  return `<codeg-handoff ${holder} version="2">\nHow to read it.\n${sections}</codeg-handoff>`
}

describe("parseHandoffText", () => {
  it("reads the owner's words and the notes, without their labels", () => {
    expect(parseHandoffText(sample.text)).toEqual({
      // A heading the owner wrote themselves is theirs.
      owner:
        "The login page is broken.\n\n## Notes (understanding or suggestions)\nThis heading is mine.\n\nCheck why, change nothing.",
      notes: "Search plan:\n- the logs\n- the session store",
      task: null,
    })
  })

  it("reads it with its blank lines dropped, as an attachment leaves it", () => {
    const text = sample.text.replace(/\n\s+/g, "\n")
    const handoff = parseHandoffText(text)
    expect(handoff?.owner).toContain("Check why, change nothing.")
    expect(handoff?.owner).not.toContain("[handoff v1")
    expect(handoff?.notes).toBe("Search plan:\n- the logs\n- the session store")
  })

  it("reads what a bundle gained, and a message's", () => {
    const gained =
      "\n## Owner's words\n[handoff v2 · #9 · owner · 2026-12-30 10:00]\nOne more thing.\n\n"
    expect(parseHandoffText(bundle(gained))?.owner).toBe("One more thing.")
    expect(parseHandoffText(bundle(gained, 'message="m4"'))?.owner).toBe(
      "One more thing."
    )
  })

  it("falls back to the contract, then the data, with no words of the owner's", () => {
    const contract =
      "\n## Task contract (codeg)\n[handoff v1 · plan:3/step:2]\nDo step 2.\n\n"
    const data = "\n## External data\n[handoff v1 · pr:7/checks]\nfailed\n\n"
    expect(parseHandoffText(bundle(contract + data))?.task).toBe("Do step 2.")
    expect(parseHandoffText(bundle(data))?.task).toBe("failed")
  })

  it("keeps words that name the closing tag", () => {
    const words =
      "\n## Owner's words\n[handoff v1 · #9 · owner · 2026-12-30 10:00]\nWhy is </codeg-handoff> shown?\n\n"
    expect(parseHandoffText(bundle(words))?.owner).toBe(
      "Why is </codeg-handoff> shown?"
    )
  })

  it("leaves everything else alone", () => {
    for (const text of [
      "hello",
      "Why do I see <codeg-handoff> in the chat?",
      `Look at this:\n${sample.text}`,
      '<codeg-handoff dispatch="d1" version="1">\ncut off',
    ]) {
      expect(isHandoffText(text)).toBe(false)
      expect(parseHandoffText(text)).toBeNull()
    }
    // One with nothing to show stays as it is.
    expect(parseHandoffText(bundle(""))).toBeNull()
  })
})
