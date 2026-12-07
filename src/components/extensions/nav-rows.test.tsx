import { describe, it } from "vitest"

// Skeleton (F0): every case below is a behavior the owning stream must
// verify. Implement each as it("…", …) under the same name.

describe("sidebar nav rows", () => {
  it.todo(
    "lists one row per extension with a nav panel, after the built-in rows, by id"
  )
  it.todo("marks the row of the page being shown")
  it.todo(
    "shows an attention badge in the primary tint and an error badge in red"
  )
  it.todo("hides the badge at zero")
  it.todo("closes the mobile drawer before opening the page")
  it.todo("keeps a hidden row's preference while its extension is away")
  it.todo("lists the same rows in the quick actions menu")
  it.todo("lists nothing while the switch is off")
})
