import { describe, expect, it } from "vitest"

import { CODE_MODE_CALLS_META_KEY, codeModeCalls } from "./code-mode"

describe("codeModeCalls", () => {
  it("keeps the interrupted status OpenCode 2.5 reports", () => {
    // OpenCode 2.5.1's `metadata.toolCalls` for a script that returned with a
    // call still pending, verbatim.
    const calls = codeModeCalls({
      [CODE_MODE_CALLS_META_KEY]: [
        {
          input: { text: "cm715 awaited" },
          status: "completed",
          tool: "probe.echo",
        },
        {
          input: { text: "cm715 pending" },
          status: "interrupted",
          tool: "probe.slow",
        },
      ],
    })
    expect(calls.map((call) => call.status)).toEqual([
      "completed",
      "interrupted",
    ])
  })

  it("reads an unknown status as still running", () => {
    const calls = codeModeCalls({
      [CODE_MODE_CALLS_META_KEY]: [{ status: "paused", tool: "probe.echo" }],
    })
    expect(calls).toEqual([
      { tool: "probe.echo", status: "running", input: null },
    ])
  })
})
