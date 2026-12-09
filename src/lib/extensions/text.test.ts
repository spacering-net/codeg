import { describe, expect, it } from "vitest"

import { localeEq, localizedTextFor, resolveLocalizedText } from "./text"

describe("extension text", () => {
  it("compares locales ignoring case and _ versus -", () => {
    expect(localeEq("zh-CN", "zh_cn")).toBe(true)
    expect(localeEq("ZH-cn", "zh-CN")).toBe(true)
    expect(localeEq("zh-CN", "zh-TW")).toBe(false)
    expect(localeEq("zh", "zh-CN")).toBe(false)
  })

  it("picks the current locale, then en, then the first entry", () => {
    const text = { "zh-CN": "看板", en: "Board", ja: "ボード" }
    expect(resolveLocalizedText(text, "zh-CN")).toBe("看板")
    expect(resolveLocalizedText(text, "zh_cn")).toBe("看板")
    expect(resolveLocalizedText(text, "fr")).toBe("Board")
    expect(resolveLocalizedText({ ja: "ボード", de: "Tafel" }, "fr")).toBe(
      "ボード"
    )
  })

  it("answers an empty string for no text", () => {
    expect(resolveLocalizedText(null, "en")).toBe("")
    expect(resolveLocalizedText(undefined, "en")).toBe("")
    expect(resolveLocalizedText({}, "en")).toBe("")
    expect(localizedTextFor({ en: "Board" }, "de")).toBeUndefined()
  })
})
