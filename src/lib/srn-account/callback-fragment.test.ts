import { describe, expect, it } from "vitest"

import { parseSrnCallbackFragment } from "./callback-fragment"

const CODE = "c".repeat(43)
const STATE = "S_t-a".repeat(9).slice(0, 43)

describe("parseSrnCallbackFragment", () => {
  it("reads the code and the state SpaceRing sent back", () => {
    expect(parseSrnCallbackFragment(`#code=${CODE}&state=${STATE}`)).toEqual({
      kind: "code",
      code: CODE,
      state: STATE,
    })
    // in either order, with or without the leading #
    expect(parseSrnCallbackFragment(`state=${STATE}&code=${CODE}`)).toEqual({
      kind: "code",
      code: CODE,
      state: STATE,
    })
  })

  it("tells a declined sign-in apart", () => {
    expect(
      parseSrnCallbackFragment(`#error=access_denied&state=${STATE}`)
    ).toEqual({ kind: "declined" })
    expect(parseSrnCallbackFragment("#error=access_denied")).toEqual({
      kind: "declined",
    })
  })

  it("sends nothing anywhere for anything else", () => {
    for (const hash of [
      "",
      "#",
      `#code=${CODE}`,
      `#state=${STATE}`,
      // each once
      `#code=${CODE}&code=${CODE}&state=${STATE}`,
      `#code=${CODE}&state=${STATE}&state=${STATE}`,
      // nothing else beside them
      `#code=${CODE}&state=${STATE}&next=/settings`,
      // not of the shape SpaceRing makes
      `#code=short&state=${STATE}`,
      `#code=${CODE}&state=${"s".repeat(129)}`,
      `#code=${CODE.slice(1)}!&state=${STATE}`,
      `#code=${encodeURIComponent("a b".repeat(15))}&state=${STATE}`,
      // an error that is not SpaceRing's, or with company
      "#error=server_error",
      `#error=access_denied&code=${CODE}`,
      "#error=access_denied&error=access_denied",
    ]) {
      expect(parseSrnCallbackFragment(hash), hash).toEqual({
        kind: "invalid",
      })
    }
  })
})
