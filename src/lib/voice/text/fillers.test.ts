import { describe, expect, it } from "vitest"

import { removeFillerWords } from "./fillers"

describe("removeFillerWords", () => {
  it.each<[language: string | null, text: string, expected: string]>([
    ["ar", "إممم، افتح الملف", "افتح الملف"],
    // From t3code's cases.
    ["en", "Uh, Make it red, um, blue.", "Make it red, blue."],
    [
      "de",
      `Hm, Dr. ${"Böhm".normalize("NFD")}`,
      `Dr. ${"Böhm".normalize("NFD")}`,
    ],
    ["en", "We should, um.", "We should."],
    ["en", "Um. Ship it.", "Ship it."],
    ["en", "Um, we ship today", "We ship today"],
    ["en", "um, uh, we ship today", "we ship today"],
    ["en", "The UM team said um yes", "The UM team said yes"],
    [null, "I think uh it works", "I think it works"],
    ["fr", "Euh, on y va", "On y va"],
    // Chinese
    ["zh", "呃，我觉得可以", "我觉得可以"],
    ["zh", "我觉得呃可以", "我觉得可以"],
    ["zh", "嗯，我们开始吧", "我们开始吧"],
    ["zh", "好的，嗯，我们开始", "好的，我们开始"],
    ["zh", "我们改好了，呃。", "我们改好了。"],
    ["zh", "额，额度不够", "额度不够"],
    ["zh", "額、我想一下", "我想一下"],
    ["zh", "先看 um react hook", "先看 react hook"],
    [null, "呃，这个组件", "这个组件"],
    ["yue", "呃，我哋而家開始", "我哋而家開始"],
    // Japanese
    ["ja", "えーと、今日はReactを使います", "今日はReactを使います"],
    ["ja", "えっと今日は休みです", "今日は休みです"],
    ["ja", "これ、あのー、直して", "これ、直して"],
    // Korean
    ["ko", "음, 시작하자", "시작하자"],
    ["ko", "흠 그럼 이걸로", "그럼 이걸로"],
  ])("%s: %s", (language, text, expected) => {
    expect(removeFillerWords(text, language)).toBe(expected)
    expect(removeFillerWords(expected, language)).toBe(expected)
  })

  it.each<[language: string | null, text: string]>([
    ["en", "Hmm? So, like, well"],
    ["en", "open um.txt"],
    ["de", "Er kommt um drei Uhr"],
    [null, "Er kommt um drei Uhr"],
    // 嗯 without a pause is "yes".
    ["zh", "嗯"],
    ["zh", "嗯。"],
    ["zh", "那个组件要重写"],
    ["zh", "名额，还有两个额度"],
    ["zh", "他一直打呃"],
    // To cheat.
    ["yue", "你唔好呃我"],
    ["zh", "佢哋呃人"],
    ["ja", "考えと違う"],
    ["ja", "えっとね"],
    ["ja", "額、確認"],
    ["ko", "음악, 음식"],
  ])("%s: leaves %s", (language, text) => {
    expect(removeFillerWords(text, language)).toBe(text)
  })

  it("can leave nothing", () => {
    expect(removeFillerWords("Um.", "en")).toBe("")
  })
})
