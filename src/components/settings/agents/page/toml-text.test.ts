import { parse as parseTomlDocument } from "smol-toml"
import { describe, expect, it } from "vitest"

import {
  tomlLinesInsideMultilineString,
  updateTomlRootStringKey,
} from "./toml-text"

describe("tomlLinesInsideMultilineString", () => {
  function inside(text: string): boolean[] {
    return tomlLinesInsideMultilineString(text.split("\n"))
  }

  it("marks the lines after an opening delimiter up to the closing one", () => {
    expect(inside('a = """\nx\ny"""\nb = 1')).toEqual([
      false,
      true,
      true,
      false,
    ])
    expect(inside("a = '''\n[x]\n'''\n[y]")).toEqual([false, true, true, false])
  })

  it("does not open on a single-line, quoted or commented delimiter", () => {
    expect(inside('a = """one line"""\n[x]')).toEqual([false, false])
    expect(inside(`a = '"""'\n[x]`)).toEqual([false, false])
    expect(inside('a = "\\"\\"\\""\n[x]')).toEqual([false, false])
    expect(inside('a = 1 # """\n[x]')).toEqual([false, false])
  })

  it("honours escapes and quotes just inside the closing delimiter", () => {
    // `\"""` is an escaped quote plus two quotes, not a delimiter; `""""`
    // closes the string with one quote of content.
    expect(inside('a = """\n\\"""\n""""\n[x]')).toEqual([
      false,
      true,
      true,
      false,
    ])
    expect(inside("a = '''\nb'''''\n[x]")).toEqual([false, true, false])
  })
})

describe("updateTomlRootStringKey", () => {
  // Read as structure, the pseudo-header would also end the root table early.
  it("rewrites the root key, not a look-alike in an earlier string", () => {
    const toml = [
      'developer_instructions = """',
      "[profiles.example]",
      'model = "not-a-key"',
      '"""',
      'model = "gpt-5.5"',
      "",
    ].join("\n")
    expect(
      parseTomlDocument(updateTomlRootStringKey(toml, "model", "gpt-6-astra"))
    ).toEqual({
      developer_instructions: '[profiles.example]\nmodel = "not-a-key"\n',
      model: "gpt-6-astra",
    })
  })

  it("leaves the same key of a profile alone", () => {
    const toml = [
      'model = "gpt-5.5"',
      "",
      "[profiles.fast]",
      'model = "gpt-5.5-mini"',
      "",
    ].join("\n")
    expect(
      parseTomlDocument(updateTomlRootStringKey(toml, "model", "gpt-6-astra"))
    ).toEqual({
      model: "gpt-6-astra",
      profiles: { fast: { model: "gpt-5.5-mini" } },
    })
  })
})
