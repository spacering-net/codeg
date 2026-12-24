import { describe, expect, it } from "vitest"

import { joinJapaneseWords, widenChinesePunctuation } from "./punctuation"

describe("widenChinesePunctuation", () => {
  it.each([
    ["你好, 世界", "你好，世界"],
    ["你好,React", "你好，React"],
    ["真的?! 太好了!", "真的？！太好了！"],
    ["OK, 好的", "OK，好的"],
    [
      "用 React, Vue 和 Svelte 都行, 对吧?",
      "用 React，Vue 和 Svelte 都行，对吧？",
    ],
    ['他说:"可以"', '他说："可以"'],
    ["端口:3000", "端口：3000"],
    // Times, numbers, addresses and code keep theirs.
    [
      "会议 3:30 开始, 预算 1,000, 见 https://a.com/?q=1, 好吗?",
      "会议 3:30 开始，预算 1,000，见 https://a.com/?q=1，好吗？",
    ],
    ["调用 a.b, 再看 std::vector", "调用 a.b，再看 std::vector"],
    ["运行 `foo(a, b)`, 然后提交", "运行 `foo(a, b)`，然后提交"],
    ["样式里写 !important, 不要写 :root", "样式里写 !important，不要写 :root"],
  ])("%s", (text, expected) => {
    expect(widenChinesePunctuation(text, "zh")).toBe(expected)
    expect(widenChinesePunctuation(expected, "zh")).toBe(expected)
  })

  it.each<[text: string, language: string | null]>([
    ["Ship it, please: at 3:30?", null],
    ["The word 你好, means hello", null],
    ["はい, 会議です", null],
    ["会議, 明日", "ja"],
    ["네, 漢字 좋아요", null],
  ])("leaves %s", (text, language) => {
    expect(widenChinesePunctuation(text, language)).toBe(text)
  })

  it("judges each sentence by itself", () => {
    expect(
      widenChinesePunctuation("Fix it, then ship. 好了, 提交吧", null)
    ).toBe("Fix it, then ship. 好了，提交吧")
  })
})

describe("joinJapaneseWords", () => {
  it("closes the gaps between Japanese words only", () => {
    expect(joinJapaneseWords("今日 は React を 使い ます", "ja")).toBe(
      "今日は React を使います"
    )
    expect(joinJapaneseWords("会議 室", "ja")).toBe("会議室")
  })

  it("leaves other languages", () => {
    expect(joinJapaneseWords("你好 世界", "zh")).toBe("你好 世界")
    expect(joinJapaneseWords("오늘 회의", "ko")).toBe("오늘 회의")
  })
})
