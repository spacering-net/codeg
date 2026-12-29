import { describe, expect, it } from "vitest"

import { formatEnv, parseEnvLines } from "./env-lines"

describe("variables as lines", () => {
  it("are sorted, and read back as they were", () => {
    const env = { B: "x=y", A: "1" }
    expect(formatEnv(env)).toBe("A=1\nB=x=y")
    expect(parseEnvLines(formatEnv(env))).toEqual({ env, badLines: [] })
  })

  it("skip blank lines and comments, and say which lines are none", () => {
    expect(parseEnvLines("# mine\n\nA=\nnope\n1B=2\n")).toEqual({
      env: { A: "" },
      badLines: [4, 5],
    })
  })
})
