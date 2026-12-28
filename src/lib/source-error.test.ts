import { describe, expect, it } from "vitest"

import { parseSourceError } from "./source-error"

describe("parseSourceError", () => {
  it.each([
    [
      {
        code: "source_gone",
        params: { instance: "codex", because: "removed" },
      },
      { code: "source_gone", instance: "codex", because: "removed" },
    ],
    [
      { code: "source_ask", params: { candidates: ["codex", "codex@work"] } },
      { code: "source_ask", candidates: ["codex", "codex@work"] },
    ],
    [
      { code: "no_source", params: { why: { type: "all_off" } } },
      { code: "no_source", why: { type: "all_off" } },
    ],
    [
      {
        code: "source_not_switched",
        params: { to: "codex@work", message: "it didn't start" },
      },
      {
        code: "source_not_switched",
        to: "codex@work",
        message: "it didn't start",
      },
    ],
    [
      {
        code: "source_not_switched",
        params: { to: "pi", message: "no mode", why: "mode", mode: "all" },
      },
      {
        code: "source_not_switched",
        to: "pi",
        message: "no mode",
        why: "mode",
        mode: "all",
      },
    ],
    [
      {
        code: "source_not_switched",
        params: { to: "pi", message: "open", why: "unsettled" },
      },
      {
        code: "source_not_switched",
        to: "pi",
        message: "open",
        why: "unsettled",
      },
    ],
    [
      { code: "source_busy", params: { tasks: ["pnpm dev"] } },
      { code: "source_busy", tasks: ["pnpm dev"] },
    ],
  ])("reads %o", (error, read) => {
    expect(parseSourceError(error)).toEqual(read)
  })

  it("reads a reason it doesn't know as another one", () => {
    expect(
      parseSourceError({ code: "source_gone", params: { because: "eaten" } })
    ).toEqual({ code: "source_gone", instance: undefined, because: "other" })
    expect(
      parseSourceError({ code: "no_source", params: { why: { type: "new" } } })
    ).toEqual({ code: "no_source", why: { type: "other" } })
  })

  it("takes the error's own words where the params have none", () => {
    expect(
      parseSourceError({
        code: "source_not_switched",
        message: "couldn't switch",
        params: { to: "codex@work" },
      })
    ).toMatchObject({ to: "codex@work", message: "couldn't switch" })
  })

  it.each([
    [new Error("source_gone")],
    ["source_gone"],
    [null],
    [{ code: "not_found", params: {} }],
    // Nothing to name.
    [{ code: "source_not_switched", params: {} }],
  ])("leaves %o to the others", (error) => {
    expect(parseSourceError(error)).toBeNull()
  })
})
