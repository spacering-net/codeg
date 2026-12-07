import { describe, it } from "vitest"

// Skeleton (F0): every case below is a behavior the owning stream must
// verify. Implement each as it("…", …) under the same name.

describe("extensions store: switch", () => {
  it.todo("sends nothing and holds nothing while the switch is off")
  it.todo(
    "starts reading when the switch turns on and clears everything when it turns off"
  )
  it.todo("voids a snapshot answer that lands after the switch turned off")
})

describe("extensions store: sync order", () => {
  it.todo("subscribes to changed and delta before reading the snapshot")
  it.todo("does not read the snapshot after unmount")
  it.todo("reads the snapshot again on reconnect")
  it.todo("unsubscribes both events on unmount")
  it.todo(
    "marks an older backend without extension commands as unsupported, not an error"
  )
})

describe("extensions store: snapshot", () => {
  it.todo("applies a snapshot with its generation, seq and activation table")
  it.todo("drops a snapshot answer whose request number is no longer current")
  it.todo(
    "keeps the previous snapshot while a new read is in flight and when it fails"
  )
  it.todo("replays buffered deltas after the snapshot's seq")
  it.todo("refetches the snapshot when the delta buffer is incomplete")
})

describe("extensions store: deltas", () => {
  it.todo("applies a panel-post, status-bar and nav-badge delta in seq order")
  it.todo("drops a delta at or below the applied seq")
  it.todo("drops the batch and refetches on a seq gap")
  it.todo("refetches when a delta comes from another generation")
  it.todo("moves the activation table with activation deltas in seq order")
  it.todo("drops a delta whose activation does not match the table at its seq")
  it.todo("keeps a new activation's own deltas after a reload")
  it.todo("removes an invalidated extension's contributions")
  it.todo("treats extensions://changed only as a refetch signal")
  it.todo("does not refetch for a changed signal it is already past")
})

describe("extensions store: backend switch", () => {
  it.todo("voids requests in flight when the backend changes")
  it.todo("keeps the request counter running across resets")
})

describe("extensions store: page target", () => {
  it.todo("remembers the extension page to show and forgets it")
})

describe("extensions store: selectors", () => {
  it.todo(
    "orders extensions by instance id with the installed copy before its dev link"
  )
  it.todo("finds a panel by key and nothing once it is gone")
  it.todo("lists panels by placement")
  it.todo("lists one nav row per extension with its badge above zero")
  it.todo("leaves hidden status bar items out")
  it.todo(
    "keys themes, terminal themes, quick messages and templates as ext:<instance>:<id>"
  )
  it.todo("resolves media paths to data URLs")
})
