// @vitest-environment node

import { describe, expect, it, vi } from "vitest"

import { ensurePersisted } from "./persist.ts"

function storage(persisted: boolean | Error) {
  const answer = async () => {
    if (persisted instanceof Error) throw persisted
    return persisted
  }
  return { persisted: vi.fn(answer), persist: vi.fn(async () => false) }
}

describe("ensurePersisted", () => {
  it("asks when storage is not persistent yet", async () => {
    const s = storage(false)
    await ensurePersisted(s)
    expect(s.persist).toHaveBeenCalledTimes(1)
  })

  it("does not ask again once it is", async () => {
    const s = storage(true)
    await ensurePersisted(s)
    expect(s.persist).not.toHaveBeenCalled()
  })

  it("ignores a browser without the API or one that fails", async () => {
    await expect(ensurePersisted(undefined)).resolves.toBeUndefined()
    const failing = storage(new Error("nope"))
    await expect(ensurePersisted(failing)).resolves.toBeUndefined()
    expect(failing.persist).not.toHaveBeenCalled()
  })
})
