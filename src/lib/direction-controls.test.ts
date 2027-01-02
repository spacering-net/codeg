import { describe, expect, it } from "vitest"

import { showDirectionControls } from "@/lib/direction-controls"

describe("showDirectionControls", () => {
  it("writes out every mark, embedding, override, isolate and end of one", () => {
    const controls = [
      ..."\u061c\u200e\u200f",
      ..."\u202a\u202b\u202c\u202d\u202e",
      ..."\u2066\u2067\u2068\u2069",
    ]
    for (const control of controls) {
      const code = control.charCodeAt(0).toString(16).padStart(4, "0")
      expect(showDirectionControls(`a${control}b`)).toBe(`a\\u${code}b`)
    }
    expect(showDirectionControls("rm \u202etxt.exe\u202c")).toBe(
      "rm \\u202etxt.exe\\u202c"
    )
  })

  it("leaves everything else, right-to-left letters among it", () => {
    const text = "rm مرحبا שלום.txt 👩‍💻\n\t'\\u202e'"
    expect(showDirectionControls(text)).toBe(text)
  })
})
