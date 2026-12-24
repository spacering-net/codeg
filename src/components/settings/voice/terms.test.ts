import { describe, expect, it } from "vitest"

import { MAX_TERM_CHARS, MAX_TERM_HEARD, MAX_TERMS } from "@/lib/voice/types"

import { formatTerms, isOverLimit, parseTerms } from "./terms"

describe("parseTerms", () => {
  it("reads a word a line, with how it is misheard after the equals sign", () => {
    expect(
      parseTerms("worktree = word tree, work tree\nTauri\n\n  pnpm=p n p m ")
    ).toEqual({
      terms: [
        { word: "worktree", heard: ["word tree", "work tree"] },
        { word: "Tauri", heard: [] },
        { word: "pnpm", heard: ["p n p m"] },
      ],
      tooMany: false,
      tooLong: null,
      tooManyHeard: null,
    })
  })

  it("takes the punctuation of a Chinese keyboard", () => {
    expect(parseTerms("工作树＝工作数，公作树、工做树").terms).toEqual([
      { word: "工作树", heard: ["工作数", "公作树", "工做树"] },
    ])
  })

  it("leaves out empty parts and lines without a word", () => {
    expect(parseTerms("rebase = , re base,,\r\n= nothing\r\n").terms).toEqual([
      { word: "rebase", heard: ["re base"] },
    ])
  })

  it("makes one term of a word written twice", () => {
    expect(parseTerms("JSON = jason\nJSON = jay son, jason").terms).toEqual([
      { word: "JSON", heard: ["jason", "jay son"] },
    ])
  })

  it("cuts what is over a limit and says so", () => {
    const many = parseTerms(
      Array.from({ length: MAX_TERMS + 1 }, (_, i) => `w${i}`).join("\n")
    )
    expect(many.terms).toHaveLength(MAX_TERMS)
    expect(many.tooMany).toBe(true)
    expect(isOverLimit(many)).toBe(true)

    // Characters, not UTF-16 units.
    const fits = "😀".repeat(MAX_TERM_CHARS)
    expect(isOverLimit(parseTerms(fits))).toBe(false)
    const long = parseTerms(`${fits}x`)
    expect(long.terms).toEqual([{ word: fits, heard: [] }])
    expect(long.tooLong).toBe(`${fits}x`)

    const heard = parseTerms(
      `word = ${Array.from({ length: MAX_TERM_HEARD + 1 }, (_, i) => `h${i}`)}`
    )
    expect(heard.terms[0].heard).toHaveLength(MAX_TERM_HEARD)
    expect(heard.tooManyHeard).toBe("word")
  })
})

describe("formatTerms", () => {
  it("writes what parseTerms reads back the same", () => {
    const terms = [
      { word: "worktree", heard: ["work tree", "word tree"] },
      { word: "Codeg", heard: [] },
      { word: "工作树", heard: ["工作数"] },
    ]
    const text = formatTerms(terms)
    expect(text).toBe("worktree = work tree, word tree\nCodeg\n工作树 = 工作数")
    expect(parseTerms(text).terms).toEqual(terms)
    expect(formatTerms([])).toBe("")
  })
})
