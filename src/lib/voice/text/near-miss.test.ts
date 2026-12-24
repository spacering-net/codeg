import { describe, expect, it, vi } from "vitest"

import { findNearMisses } from "./near-miss"

const COMMON = new Set(["deploy", "with", "vessel", "drizzle", "part"])
const load = async () => (word: string) => COMMON.has(word)
const find = (words: string[], terms: string[], english: boolean | null) =>
  findNearMisses(
    words,
    terms.map((term) => [term, term] as const),
    english,
    load
  )

describe("findNearMisses", () => {
  it("finds words that sound and are spelled like a term", async () => {
    expect(
      await find(
        ["superbase", "versal", "kubernetis", "deepseq"],
        ["supabase", "vercel", "kubernetes", "deepseek"],
        true
      )
    ).toEqual(["supabase", "vercel", "kubernetes", "deepseek"])
  })

  it("leaves common words, common terms and short terms", async () => {
    expect(await find(["vessel"], ["vercel"], true)).toBeNull()
    expect(await find(["drizle"], ["drizzle"], true)).toBeNull()
    expect(await find(["vote"], ["vite"], true)).toBeNull()
  })

  it("goes by the other words when the language is unknown", async () => {
    const terms = ["supabase"]
    expect(await find(["deploy", "superbase"], terms, null)).toEqual([
      undefined,
      "supabase",
    ])
    expect(
      await find(["ein", "part", "mit", "superbase"], terms, null)
    ).toBeNull()
    expect(await find(["deploy", "superbase"], terms, false)).toBeNull()
  })

  it("loads the common words only for a candidate", async () => {
    const spy = vi.fn(load)
    await findNearMisses(["deploy"], [["supabase", 1]], true, spy)
    expect(spy).not.toHaveBeenCalled()
    await findNearMisses(["superbase"], [["supabase", 1]], true, spy)
    expect(spy).toHaveBeenCalledOnce()
  })
})
