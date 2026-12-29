import { describe, expect, it } from "vitest"
import { MARK_CLOSE, MARK_OPEN } from "@/lib/api/conversation-search"
import { markTerms, searchTerms } from "./search-terms"

/** `[…]` for the marks. */
const marked = (text: string, query: string) =>
  markTerms(text, query).split(MARK_OPEN).join("[").split(MARK_CLOSE).join("]")

describe("the words of a query", () => {
  it.each([
    ["  loader   fails ", ["loader", "fails"]],
    ['"not found" loader', ["not found", "loader"]],
    ["搜索　面板", ["搜索", "面板"]],
    ['5" screen', ['5"', "screen"]],
    ['loader "not fou', ["loader", "not fou"]],
    ['"a"b', ["a", "b"]],
    ['"   "', []],
    ["", []],
  ])("splits %j", (query, terms) => {
    expect(searchTerms(query)).toEqual(terms)
  })
})

describe("the words in a title", () => {
  it("marks every place, in either case", () => {
    expect(marked("Loader: the LOADER fails", "loader fails")).toBe(
      "[Loader]: the [LOADER] [fails]"
    )
  })

  it("takes a quoted phrase whole", () => {
    expect(marked("not here, not found", '"not found"')).toBe(
      "not here, [not found]"
    )
  })

  it("folds only ASCII letters, as the server does", () => {
    expect(marked("Élan élan", "élan")).toBe("Élan [élan]")
    // Lower-cased, `İ` is two characters long: what follows must not move.
    expect(marked("İİ Loader", "loader")).toBe("İİ [Loader]")
  })

  it("makes one mark of words that overlap", () => {
    expect(marked("foobarbaz", "foobar barbaz")).toBe("[foobarbaz]")
    expect(marked("会话搜索面板", "搜索 搜索面")).toBe("会话[搜索面]板")
  })

  it("takes the characters of a pattern for what they are", () => {
    expect(marked("100% of a_b (c)", "0% a_b (c)")).toBe(
      "10[0%] of [a_b] [(c)]"
    )
  })

  it("leaves a title without them as it is", () => {
    expect(marked("Loader", "")).toBe("Loader")
    expect(marked("Loader", "index")).toBe("Loader")
  })
})
