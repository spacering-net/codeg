// @vitest-environment jsdom

import { afterEach, describe, expect, it } from "vitest"

import {
  parseOpenFragment,
  takeOpenFragment,
  takePairingFragment,
} from "./fragment.ts"

const HOST_ID = "fvyrmqvxe2yeialcpsu7xlbs6u"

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

describe("open-conversation fragment", () => {
  afterEach(() => {
    history.replaceState(null, "", "/")
  })

  it("parses a host id and a conversation id", () => {
    expect(parseOpenFragment(`#open=${HOST_ID}:42`)).toEqual({
      hostId: HOST_ID,
      conversationId: 42,
    })
  })

  it("rejects anything else", () => {
    for (const hash of [
      "",
      "#section",
      `#open=${HOST_ID}`,
      `#open=${HOST_ID}:`,
      `#open=${HOST_ID}:0`,
      `#open=${HOST_ID}:-1`,
      `#open=${HOST_ID}:007`,
      `#open=${HOST_ID}:1.5`,
      `#open=${HOST_ID}:99999999999999999999`,
      `#open=${HOST_ID.toUpperCase()}:1`,
      "#open=notahostid:1",
    ]) {
      expect(parseOpenFragment(hash)).toBeNull()
    }
  })

  it("takes the fragment and clears it from the address", () => {
    history.replaceState(null, "", `/#open=${HOST_ID}:7`)
    expect(takeOpenFragment(location, history)).toEqual({
      hostId: HOST_ID,
      conversationId: 7,
    })
    expect(location.hash).toBe("")
    expect(location.pathname).toBe("/")
  })

  it("clears a malformed one too and leaves other fragments alone", () => {
    history.replaceState(null, "", "/#open=garbage")
    expect(takeOpenFragment(location, history)).toBeNull()
    expect(location.hash).toBe("")
    history.replaceState(null, "", "/#section")
    expect(takeOpenFragment(location, history)).toBeNull()
    expect(location.hash).toBe("#section")
  })
})
