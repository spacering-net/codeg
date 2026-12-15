// @vitest-environment jsdom

import { afterEach, describe, expect, it } from "vitest"

import { takePairingFragment } from "./fragment.ts"

describe("takePairingFragment", () => {
  afterEach(() => {
    history.replaceState(null, "", "/")
  })

  it("returns the pairing fragment and clears it from the address", () => {
    history.replaceState({ keep: 1 }, "", "/?x=1#pair=eyJ2IjoxfQ")
    const hash = takePairingFragment(location, history)
    expect(hash).toBe("#pair=eyJ2IjoxfQ")
    expect(location.hash).toBe("")
    expect(location.pathname + location.search).toBe("/?x=1")
    expect(location.href.includes("pair=")).toBe(false)
    // The history entry is replaced in place, not pushed.
    expect(history.state).toEqual({ keep: 1 })
  })

  it("leaves other fragments alone", () => {
    history.replaceState(null, "", "/#section")
    expect(takePairingFragment(location, history)).toBeNull()
    expect(location.hash).toBe("#section")
  })

  it("does nothing without a fragment", () => {
    const calls: unknown[] = []
    const hist = {
      state: null,
      replaceState: (...args: unknown[]) => {
        calls.push(args)
      },
    }
    const loc = { hash: "", pathname: "/", search: "" }
    expect(takePairingFragment(loc, hist)).toBeNull()
    expect(calls).toEqual([])
  })
})
