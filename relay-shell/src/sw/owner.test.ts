// @vitest-environment node

import { describe, expect, it } from "vitest"

import {
  admitRequest,
  applyGrant,
  decideClaim,
  initialOwnerState,
  pruneBindings,
  revokeTargets,
  type ClientInfo,
  type OwnerState,
} from "./owner.ts"

const SWITCHED = "/__relay/switched"

function owned(
  overrides: Partial<OwnerState> = {},
  hostId = "host-a"
): OwnerState {
  return {
    owner: { shellClientId: "shell-1", hostId, gen: 4 },
    lastGen: 4,
    bindings: {},
    switching: false,
    ...overrides,
  }
}

describe("decideClaim", () => {
  it("grants generation 1 when nobody owns the tunnel", () => {
    const claim = { clientId: "shell-1", hostId: "host-a", force: false }
    expect(decideClaim(initialOwnerState(), claim, false)).toEqual({
      kind: "grant",
      gen: 1,
      previous: null,
    })
  })

  it("never reuses a generation", () => {
    const state = { ...initialOwnerState(), lastGen: 9 }
    const claim = { clientId: "shell-1", hostId: "host-a", force: false }
    expect(decideClaim(state, claim, false)).toMatchObject({ gen: 10 })
  })

  it("keeps the owner that claims its own Host again", () => {
    const claim = { clientId: "shell-1", hostId: "host-a", force: false }
    expect(decideClaim(owned(), claim, true)).toEqual({ kind: "keep", gen: 4 })
  })

  it("starts a new generation when the owner switches Hosts", () => {
    const claim = { clientId: "shell-1", hostId: "host-b", force: false }
    expect(decideClaim(owned(), claim, true)).toEqual({
      kind: "grant",
      gen: 5,
      previous: null,
    })
  })

  it("asks before taking over from a live tab", () => {
    const state = owned()
    const claim = { clientId: "shell-2", hostId: "host-a", force: false }
    expect(decideClaim(state, claim, true)).toEqual({
      kind: "busy",
      owner: state.owner,
    })
  })

  it("takes over from a live tab when the user says so", () => {
    const state = owned()
    const claim = { clientId: "shell-2", hostId: "host-a", force: true }
    expect(decideClaim(state, claim, true)).toEqual({
      kind: "grant",
      gen: 5,
      previous: state.owner,
    })
  })

  it("replaces a closed owner without asking", () => {
    const claim = { clientId: "shell-2", hostId: "host-a", force: false }
    expect(decideClaim(owned(), claim, false)).toEqual({
      kind: "grant",
      gen: 5,
      previous: null,
    })
  })
})

describe("applyGrant", () => {
  it("records the new owner and generation", () => {
    const next = applyGrant(owned(), "shell-2", "host-b", 5)
    expect(next.owner).toEqual({
      shellClientId: "shell-2",
      hostId: "host-b",
      gen: 5,
    })
    expect(next.lastGen).toBe(5)
  })
})

describe("admitRequest", () => {
  it("refuses everything during a hand-over", () => {
    const ids = { clientId: "app", resultingClientId: "", navigate: false }
    expect(admitRequest(owned({ switching: true }), ids)).toEqual({
      ok: false,
      reason: "switching",
    })
  })

  it("refuses when no Shell owns the tunnel", () => {
    const ids = { clientId: "app", resultingClientId: "", navigate: false }
    expect(admitRequest(initialOwnerState(), ids)).toEqual({
      ok: false,
      reason: "no_owner",
    })
  })

  it("binds a new client to the current generation", () => {
    const ids = { clientId: "app", resultingClientId: "", navigate: false }
    expect(admitRequest(owned(), ids)).toEqual({
      ok: true,
      gen: 4,
      bind: "app",
    })
  })

  it("admits a client of the current generation without rebinding", () => {
    const state = owned({ bindings: { app: 4 } })
    const ids = { clientId: "app", resultingClientId: "", navigate: false }
    expect(admitRequest(state, ids)).toEqual({ ok: true, gen: 4, bind: null })
  })

  it("refuses a client of an older generation", () => {
    const state = owned({ bindings: { app: 3 } })
    const ids = { clientId: "app", resultingClientId: "", navigate: false }
    expect(admitRequest(state, ids)).toEqual({
      ok: false,
      reason: "switched",
    })
  })

  it("binds the document a navigation creates, not its initiator", () => {
    const state = owned({ bindings: { shell: 4 } })
    const ids = { clientId: "shell", resultingClientId: "app", navigate: true }
    expect(admitRequest(state, ids)).toEqual({
      ok: true,
      gen: 4,
      bind: "app",
    })
  })

  it("refuses a navigation started by an old-generation page", () => {
    const state = owned({ bindings: { old: 2 } })
    const ids = { clientId: "old", resultingClientId: "new", navigate: true }
    expect(admitRequest(state, ids)).toEqual({
      ok: false,
      reason: "switched",
    })
  })

  it("refuses a navigation into an old-generation client", () => {
    const state = owned({ bindings: { frame: 3 } })
    const ids = { clientId: "", resultingClientId: "frame", navigate: true }
    expect(admitRequest(state, ids)).toEqual({
      ok: false,
      reason: "switched",
    })
  })

  it("admits requests without a client but binds nothing", () => {
    const ids = { clientId: "", resultingClientId: "", navigate: false }
    expect(admitRequest(owned(), ids)).toEqual({ ok: true, gen: 4, bind: null })
  })
})

describe("pruneBindings", () => {
  it("keeps only live clients", () => {
    const bindings = { a: 1, b: 2, c: 2 }
    expect(pruneBindings(bindings, new Set(["b", "x"]))).toEqual({ b: 2 })
  })

  it("keeps protected ids that are not listed yet", () => {
    const bindings = { a: 1, b: 2, fresh: 2 }
    expect(
      pruneBindings(bindings, new Set(["b"]), new Set(["fresh", "never"]))
    ).toEqual({ b: 2, fresh: 2 })
  })
})

describe("revokeTargets", () => {
  function client(id: string, overrides: Partial<ClientInfo> = {}) {
    const info: ClientInfo = {
      id,
      type: "window",
      frameType: "top-level",
      url: "https://relay.example/",
      ...overrides,
    }
    return info
  }

  const previous = { shellClientId: "old-shell", hostId: "host-a", gen: 4 }

  it("sends the old owner and old App tabs to the switched page", () => {
    const clients = [
      client("old-shell"),
      client("old-tab", { url: "https://relay.example/files" }),
      client("current-tab"),
      client("unbound"),
      client("claimant"),
      client("frame", { frameType: "nested" }),
      client("worker", { type: "worker", frameType: "none" }),
      client("done", { url: "https://relay.example" + SWITCHED }),
    ]
    const bindings = { "old-tab": 4, "current-tab": 5, frame: 4, worker: 4 }
    const targets = revokeTargets(
      clients,
      previous,
      bindings,
      5,
      "claimant",
      SWITCHED
    )
    expect(targets).toEqual(["old-shell", "old-tab"])
  })

  it("never revokes the claimant, even if it was the old owner", () => {
    const clients = [client("old-shell")]
    const targets = revokeTargets(clients, previous, {}, 5, "old-shell", "/x")
    expect(targets).toEqual([])
  })
})

describe("generations across a take-over", () => {
  it("cuts the old App off and admits the new one", () => {
    let state = owned({ bindings: { "old-app": 4 } })
    const claim = { clientId: "shell-2", hostId: "host-a", force: true }
    const decision = decideClaim(state, claim, true)
    expect(decision.kind).toBe("grant")
    if (decision.kind !== "grant") return
    state = applyGrant(state, "shell-2", "host-a", decision.gen)
    const old = { clientId: "old-app", resultingClientId: "", navigate: false }
    expect(admitRequest(state, old)).toEqual({ ok: false, reason: "switched" })
    const fresh = { clientId: "", resultingClientId: "app-2", navigate: true }
    expect(admitRequest(state, fresh)).toEqual({
      ok: true,
      gen: 5,
      bind: "app-2",
    })
  })
})
