import { describe, expect, it } from "vitest"

import { movedCopies } from "./advanced/json"
import {
  configChange,
  parseConfigJsonText,
  variablesOf,
  withConfigChange,
} from "./config-json"

describe("configChange", () => {
  it("names only what differs, with null for a key that went", () => {
    const from = { model: "opus", env: { A: "1", B: "2" }, hooks: { x: [1] } }
    expect(
      configChange(from, { env: { A: "1", B: "3", C: "4" }, hooks: { x: [1] } })
    ).toEqual({ model: null, env: { B: "3", C: "4" } })
  })

  it("is nothing for the same content, whatever the order of its keys", () => {
    expect(
      configChange({ a: 1, b: { c: 2, d: 3 } }, { b: { d: 3, c: 2 }, a: 1 })
    ).toBeNull()
  })

  it("replaces a list, and a value of another kind, as a whole", () => {
    expect(
      configChange({ allow: ["a", "b"], env: {} }, { allow: ["b"], env: "x" })
    ).toEqual({ allow: ["b"], env: "x" })
  })

  it("turns one file into the other when it is merged into it", () => {
    const from = { env: { A: "1", B: "2" }, keep: { deep: { x: 1, y: 2 } } }
    const to = { env: { B: "2" }, keep: { deep: { y: 3 } }, added: { z: [1] } }
    expect(withConfigChange(from, configChange(from, to) ?? {})).toEqual(to)
  })
})

describe("withConfigChange", () => {
  it("adds no empty table for a key taken out of one that isn't there", () => {
    expect(withConfigChange({ a: 1 }, { env: { X: null } })).toEqual({ a: 1 })
    expect(withConfigChange({}, { env: { X: "1", Y: null } })).toEqual({
      env: { X: "1" },
    })
  })
})

describe("parseConfigJsonText", () => {
  it("reads an empty text as nothing set and refuses what is no object", () => {
    expect(parseConfigJsonText(" \n")).toEqual({ config: {}, error: null })
    for (const text of ["[]", "1", "{"]) {
      const { config, error } = parseConfigJsonText(text)
      expect(config).toEqual({})
      expect(error).not.toBeNull()
    }
  })
})

describe("variables kept in two places", () => {
  it("are what the settings file says, as when the agent is started", () => {
    expect(
      variablesOf({
        env: { A: "codeg", B: "codeg" },
        config_json: '{"env":{"A":"file","C":" ","D":1}}',
      })
    ).toEqual({ A: "file", B: "codeg" })
  })

  // Left as it was, Codeg's copy would be used once the file has none.
  it("take an edit of the file along", () => {
    const from = { env: { A: "1", B: "2", C: "3" } }
    const to = { env: { A: "9", C: "3" } }
    expect(movedCopies({ A: "1", B: "2", C: "3" }, from, to)).toEqual({
      A: "9",
      B: null,
    })
    // One Codeg has no copy of is the file's alone.
    expect(movedCopies({}, from, to)).toBeNull()
  })
})
