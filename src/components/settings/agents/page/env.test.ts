import { describe, expect, it } from "vitest"

import {
  handlesHostTools,
  hostToolsChange,
  isVariableOn,
  variableSwitch,
} from "./env"
import { ownKey } from "./own-key"
import { applyEnvPatch } from "./use-agents"

describe("switches among the variables", () => {
  it("are on for 1 and true alone, as the launch reads them", () => {
    for (const value of ["1", "true", " TRUE "]) {
      expect(isVariableOn({ X: value }, "X")).toBe(true)
    }
    for (const value of ["0", "false", "yes", ""]) {
      expect(isVariableOn({ X: value }, "X")).toBe(false)
    }
    expect(isVariableOn({}, "X")).toBe(false)
  })

  // Left out, a variable may come from the environment Codeg runs in.
  it("are written out on either side", () => {
    expect(variableSwitch("X", true)).toEqual({ X: "1" })
    expect(variableSwitch("X", false)).toEqual({ X: "0" })
    expect(hostToolsChange(true)).toEqual({ CODEG_ACP_HOST_TOOLS: "agent" })
    expect(hostToolsChange(false)).toEqual({ CODEG_ACP_HOST_TOOLS: "default" })
  })
})

describe("handlesHostTools", () => {
  it("goes by the variable, and without one by what Codeg worked out", () => {
    const read = (value: string | null, host_tools_agent_mode: boolean) =>
      handlesHostTools({
        env: value === null ? {} : { CODEG_ACP_HOST_TOOLS: value },
        host_tools_agent_mode,
      })
    expect(read("agent", false)).toBe(true)
    expect(read("default", true)).toBe(false)
    expect(read(null, true)).toBe(true)
    expect(read(" ", false)).toBe(false)
  })
})

describe("applyEnvPatch", () => {
  it("sets, removes and leaves the others", () => {
    expect(
      applyEnvPatch({ A: "1", B: "2", C: "3" }, { A: " 9 ", B: null, C: " " })
    ).toEqual({ A: "9" })
    expect(applyEnvPatch({ A: "1" }, { B: "2" })).toEqual({ A: "1", B: "2" })
  })
})

describe("ownKey", () => {
  it("sends a typed key and names a stored one by what it is shown as", () => {
    expect(ownKey("cline", " sk-new ")).toEqual({ apiKey: "sk-new" })
    expect(ownKey("cline", "••••a1b2")).toEqual({
      storedKey: { kind: "agentOwn", agentType: "cline", masked: "••••a1b2" },
    })
    expect(ownKey("cline", "")).toEqual({ apiKey: "" })
  })
})
