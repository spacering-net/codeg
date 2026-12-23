import { describe, expect, it } from "vitest"

import { textTokenAt } from "./text-token-at"

/** Offset of the first character of `needle`, plus `within` characters. */
function at(text: string, needle: string, within = 1): number {
  const index = text.indexOf(needle)
  expect(index).toBeGreaterThanOrEqual(0)
  return index + within
}

describe("textTokenAt", () => {
  it("returns nothing for empty text", () => {
    expect(textTokenAt("", 0)).toBeNull()
  })

  it("returns nothing when the caret sits in whitespace", () => {
    const text = "ping  adam@example.com"
    expect(textTokenAt(text, 5)).toBeNull()
  })

  it("reads an address out of a sentence", () => {
    const text = "mail adam.d@example.co.uk about it"
    const token = textTokenAt(text, at(text, "adam.d@", 3))
    expect(token).toEqual({
      kind: "email",
      value: "adam.d@example.co.uk",
      start: 5,
      end: 25,
      href: "mailto:adam.d@example.co.uk",
    })
  })

  it("keeps an address whole through wrapping punctuation", () => {
    const text = "(adam@example.com),"
    const token = textTokenAt(text, at(text, "adam"))
    expect(token?.kind).toBe("email")
    expect(token?.value).toBe("adam@example.com")
  })

  it("unwraps a mailto address to the same action", () => {
    const token = textTokenAt("mailto:adam@example.com", 12)
    expect(token?.kind).toBe("email")
    expect(token?.value).toBe("mailto:adam@example.com")
    expect(token?.href).toBe("mailto:adam@example.com")
  })

  it("reads a url with a scheme, including its query", () => {
    const text = "see https://example.com/docs?q=1#top for more"
    const token = textTokenAt(text, at(text, "https", 8))
    expect(token?.kind).toBe("url")
    expect(token?.value).toBe("https://example.com/docs?q=1#top")
    expect(token?.href).toBe("https://example.com/docs?q=1#top")
  })

  it("completes a schemeless url to https", () => {
    const token = textTokenAt("www.example.com/path", 4)
    expect(token?.kind).toBe("url")
    expect(token?.href).toBe("https://www.example.com/path")
  })

  it("reads a bare host with a common web tld as a url", () => {
    const token = textTokenAt("try example.com today", 6)
    expect(token?.kind).toBe("url")
    expect(token?.value).toBe("example.com")
    expect(token?.href).toBe("https://example.com")
  })

  it("keeps a source filename out of the url bucket", () => {
    const token = textTokenAt("open utils.ts please", 7)
    expect(token?.kind).toBe("word")
    expect(token?.value).toBe("utils.ts")
    expect(token?.href).toBeUndefined()
  })

  it("drops the sentence period after a url but keeps a balanced paren", () => {
    const text = "read https://en.wikipedia.org/wiki/Ruby_(gem)."
    const token = textTokenAt(text, at(text, "wiki"))
    expect(token?.value).toBe("https://en.wikipedia.org/wiki/Ruby_(gem)")
  })

  it("drops an unbalanced closing paren", () => {
    const text = "(see https://example.com/a)"
    const token = textTokenAt(text, at(text, "example"))
    expect(token?.value).toBe("https://example.com/a")
  })

  it("ends a url at the CJK punctuation after it", () => {
    for (const text of [
      "文档在 https://example.com/a。",
      "文档在 https://example.com/a，然后运行测试",
      "文档（https://example.com/a）里有说明",
      "已推送 (https://example.com/a)。",
    ]) {
      const token = textTokenAt(text, at(text, "example"))
      expect(token?.kind).toBe("url")
      expect(token?.value).toBe("https://example.com/a")
      expect(token?.href).toBe("https://example.com/a")
      expect(text.slice(token?.start, token?.end)).toBe(token?.value)
    }
  })

  it("ends a bare host and an address at CJK punctuation too", () => {
    const host = "打开 example.com，登录"
    expect(textTokenAt(host, at(host, "example"))?.href).toBe(
      "https://example.com"
    )
    const mail = "发给 adam@example.com、eve@example.com。"
    expect(textTokenAt(mail, at(mail, "eve"))?.href).toBe(
      "mailto:eve@example.com"
    )
  })

  it("keeps CJK punctuation inside a url that is not percent-encoded", () => {
    for (const url of [
      "https://zh.wikipedia.org/wiki/刘洋（航天员）",
      "https://zh.wikipedia.org/wiki/三体：黑暗森林",
    ]) {
      const text = `见 ${url} 吧`
      expect(textTokenAt(text, at(text, "wikipedia"))?.href).toBe(url)
    }
    const stop = "见 https://zh.wikipedia.org/wiki/三体。"
    expect(textTokenAt(stop, at(stop, "wikipedia"))?.href).toBe(
      "https://zh.wikipedia.org/wiki/三体"
    )
  })

  it("drops what closes the sentence after such a url", () => {
    const url = "https://zh.wikipedia.org/wiki/刘洋（航天员）"
    for (const text of [
      `见 ${url}。`,
      `（见 ${url}）`,
      `“${url}。”`,
      `(见 ${url}。)`,
    ]) {
      for (const needle of ["wikipedia", "航天员"]) {
        const token = textTokenAt(text, at(text, needle))
        expect(token?.kind).toBe("url")
        expect(token?.href).toBe(url)
        expect(text.slice(token?.start, token?.end)).toBe(url)
      }
    }
    const wrapped = "（https://zh.wikipedia.org/wiki/三体）"
    expect(textTokenAt(wrapped, at(wrapped, "wikipedia"))?.href).toBe(
      "https://zh.wikipedia.org/wiki/三体"
    )
  })

  it("does not read the text after a link as part of it", () => {
    for (const text of [
      "https://example.com/a，然后运行测试",
      "example.com/a，然后运行测试。",
      "https://example.com/a，https://example.com/b，然后运行测试",
    ]) {
      const token = textTokenAt(text, at(text, "然后"))
      expect(token?.kind).toBe("word")
      expect(token?.value).toBe("然后运行测试")
      expect(token?.href).toBeUndefined()
      expect(text.slice(token?.start, token?.end)).toBe(token?.value)
    }
  })

  it("keeps the link at the punctuation right after it", () => {
    const text = "https://example.com/a，然后"
    const comma = text.indexOf("，")
    expect(textTokenAt(text, comma)?.value).toBe("https://example.com/a")
    const closed = "https://example.com/a。）"
    expect(textTokenAt(closed, closed.length)?.value).toBe(
      "https://example.com/a"
    )
  })

  it("keeps CJK punctuation inside a file name", () => {
    const text = "打开 C:\\文档\\报告（终稿）.docx"
    const token = textTokenAt(text, at(text, "报告"))
    expect(token?.kind).toBe("path")
    expect(token?.value).toBe("C:\\文档\\报告（终稿）.docx")
  })

  it("reads a Windows path whole", () => {
    const text = "edit C:\\Users\\adam\\notes.md now"
    const token = textTokenAt(text, at(text, "Users"))
    expect(token?.kind).toBe("path")
    expect(token?.value).toBe("C:\\Users\\adam\\notes.md")
    expect(token?.href).toBeUndefined()
  })

  it("reads a UNC path whole", () => {
    const token = textTokenAt("\\\\build\\share\\out.log", 9)
    expect(token?.kind).toBe("path")
    expect(token?.value).toBe("\\\\build\\share\\out.log")
  })

  it("reads a POSIX path whole, line suffix included", () => {
    const text = "crash at /var/log/app.log:42 tonight"
    const token = textTokenAt(text, at(text, "/var"))
    expect(token?.kind).toBe("path")
    expect(token?.value).toBe("/var/log/app.log:42")
  })

  it("reads home and relative paths as paths", () => {
    expect(textTokenAt("~/.config/codeg", 4)?.kind).toBe("path")
    expect(textTokenAt("./src/lib/utils.ts", 4)?.kind).toBe("path")
    expect(textTokenAt("../sibling/main.rs", 4)?.kind).toBe("path")
  })

  it("reads a bare repo-relative path as a path", () => {
    const token = textTokenAt("src/components/chat/message-input.tsx", 6)
    expect(token?.kind).toBe("path")
    expect(token?.value).toBe("src/components/chat/message-input.tsx")
  })

  it("reads a plain word and drops its trailing comma", () => {
    const text = "hello, world"
    const token = textTokenAt(text, 2)
    expect(token).toEqual({
      kind: "word",
      value: "hello",
      start: 0,
      end: 5,
    })
  })

  it("keeps an apostrophe inside a word but not around it", () => {
    expect(textTokenAt("it's", 1)?.value).toBe("it's")
    expect(textTokenAt("'quoted'", 3)?.value).toBe("quoted")
  })

  it("takes the run starting at the caret when it sits on the first character", () => {
    const text = "alpha beta"
    expect(textTokenAt(text, 6)?.value).toBe("beta")
  })

  it("reaches back for the run the caret ends", () => {
    const text = "alpha beta"
    expect(textTokenAt(text, 5)?.value).toBe("alpha")
    expect(textTokenAt(text, text.length)?.value).toBe("beta")
  })

  it("clamps an out-of-range offset instead of failing", () => {
    expect(textTokenAt("alpha", -5)?.value).toBe("alpha")
    expect(textTokenAt("alpha", 99)?.value).toBe("alpha")
  })

  it("selects a run made only of punctuation rather than nothing", () => {
    const token = textTokenAt("a ... b", 3)
    expect(token?.kind).toBe("word")
    expect(token?.value).toBe("...")
  })
})
