import { parse as parseTomlDocument } from "smol-toml"
import { describe, expect, it } from "vitest"

import {
  readTomlRootInteger,
  tomlLinesInsideMultilineString,
  updateTomlRootPlainKey,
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

describe("an integer of the root table", () => {
  const KEY = "model_context_window"
  const read = (toml: string) => readTomlRootInteger(toml, KEY)
  const set = (toml: string, value: number | null) =>
    updateTomlRootPlainKey(toml, KEY, value)

  it.each([
    [`${KEY} = 400000`, 400000],
    [`${KEY} = 1_000_000 # a million`, 1000000],
    [`  "${KEY}"=400000# mine`, 400000],
    [`'${KEY}' = +400000`, 400000],
    [`${KEY} = "400000"`, null],
    [`${KEY} = 4e5`, null],
    [`${KEY}_max = 400000`, null],
    [`# ${KEY} = 400000`, null],
  ])("reads %j as %j", (line, value) => {
    expect(read(`model = "gpt-5.5"\n${line}\n`)).toBe(value)
  })

  it("isn't one of a profile, or of a text", () => {
    const toml = [
      'developer_instructions = """',
      "[profiles.example]",
      `${KEY} = 5`,
      '"""',
      "",
      "[profiles.fast]",
      `${KEY} = 6`,
      "",
    ].join("\n")
    expect(read(toml)).toBeNull()
    expect(set(toml, null)).toBe(toml)
    expect(parseTomlDocument(set(toml, 7))).toEqual({
      developer_instructions: `[profiles.example]\n${KEY} = 5\n`,
      [KEY]: 7,
      profiles: { fast: { [KEY]: 6 } },
    })
  })

  it("is written without touching another byte", () => {
    const own = `"${KEY}" = 400_000 # mine`
    const toml = `  model = "x"  # y\r\n\r\n${own}\r\n[features]\r\nx = true \r\n`
    expect(set(toml, 1000000)).toBe(toml.replace(own, `${KEY} = 1000000`))
    expect(set(toml, null)).toBe(toml.replace(`${own}\r\n`, ""))
  })

  it.each([
    "",
    'model = "gpt-5.5"',
    '# mine\nmodel = "gpt-5.5"\n\n[features]\nx = true\n',
    "[features]\r\nx = true\r\n",
  ])("leaves nothing behind in %j", (toml) => {
    const added = set(toml, 5)
    expect(read(added)).toBe(5)
    expect(set(added, null)).toBe(toml)
  })

  it("takes the place of a value of another kind", () => {
    expect(set(`${KEY} = "400000"\n`, 5)).toBe(`${KEY} = 5\n`)
  })
})
