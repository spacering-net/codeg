import { describe, expect, it } from "vitest"
import { RewindRefusedError, asRewindRefusedError } from "./rewind-refused"

describe("asRewindRefusedError", () => {
  it("reads the agent's reason out of either transport's rejection", () => {
    // Tauri: the AcpError's Display string; web: AppCommandError.message.
    expect(asRewindRefusedError("edited message refused: busy")?.reason).toBe(
      "busy"
    )
    expect(
      asRewindRefusedError({
        code: "invalid_input",
        message: "edited message refused: beforeCompaction",
      })?.reason
    ).toBe("beforeCompaction")
    const own = new RewindRefusedError("unavailable")
    expect(asRewindRefusedError(own)).toBe(own)
  })

  it("keeps what an agent says in a sentence", () => {
    const said = "The files can't be restored: src/a.ts was deleted."
    const refusal = asRewindRefusedError({
      message: `edited message refused: ${said}`,
    })
    expect(refusal?.reason).toBe("other")
    expect(refusal?.detail).toBe(said)
    expect(asRewindRefusedError("edited message refused: busy")?.detail).toBe(
      null
    )
  })

  it("leaves every other failure alone", () => {
    expect(asRewindRefusedError("turn already in progress")).toBeNull()
    expect(asRewindRefusedError(new Error("network down"))).toBeNull()
    expect(asRewindRefusedError(null)).toBeNull()
  })
})
