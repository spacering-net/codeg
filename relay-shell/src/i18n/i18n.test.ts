import { describe, expect, it } from "vitest"

import {
  LOCALES,
  MESSAGES,
  format,
  isRtl,
  pickLocale,
  translator,
  type MessageKey,
} from "./index.ts"

function placeholders(text: string): string[] {
  return [...text.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort()
}

describe("Shell dictionaries", () => {
  const reference = Object.keys(MESSAGES.en).sort()

  it.each(LOCALES)("%s has exactly the English keys", (locale) => {
    expect(Object.keys(MESSAGES[locale]).sort()).toEqual(reference)
  })

  it.each(LOCALES)("%s has non-empty strings and the same {vars}", (l) => {
    for (const key of reference as MessageKey[]) {
      const text = MESSAGES[l][key]
      expect(typeof text).toBe("string")
      expect(text.trim()).not.toBe("")
      expect(placeholders(text)).toEqual(placeholders(MESSAGES.en[key]))
    }
  })

  it("keeps the prototype's zh-CN copy for a removed device", () => {
    expect(MESSAGES["zh-CN"]["error.unknownDevice.body"]).toBe(
      "这台电脑不再接受此设备（可能已被移除，或电脑重置了身份），请重新配对。"
    )
  })
})

describe("pickLocale", () => {
  it("takes the first supported language", () => {
    expect(pickLocale(["xx-YY", "de-AT", "fr"])).toBe("de")
    expect(pickLocale(["ja-JP"])).toBe("ja")
    expect(pickLocale(["pt-BR"])).toBe("pt")
    expect(pickLocale(["ar-EG"])).toBe("ar")
  })

  it("splits Chinese by script and region", () => {
    expect(pickLocale(["zh-CN"])).toBe("zh-CN")
    expect(pickLocale(["zh"])).toBe("zh-CN")
    expect(pickLocale(["zh-Hans-CN"])).toBe("zh-CN")
    expect(pickLocale(["zh-TW"])).toBe("zh-TW")
    expect(pickLocale(["zh-HK"])).toBe("zh-TW")
    expect(pickLocale(["zh-Hant"])).toBe("zh-TW")
    expect(pickLocale(["zh-Hant-TW"])).toBe("zh-TW")
  })

  it("falls back to English", () => {
    expect(pickLocale([])).toBe("en")
    expect(pickLocale(["xx"])).toBe("en")
  })

  it("marks Arabic as right-to-left", () => {
    expect(isRtl("ar")).toBe(true)
    expect(isRtl("en")).toBe(false)
  })
})

describe("format", () => {
  it("replaces known placeholders and keeps unknown ones", () => {
    expect(format("Connect to {host}", { host: "Mac" })).toBe("Connect to Mac")
    expect(format("{a} {b}", { a: "1" })).toBe("1 {b}")
  })

  it("translates with variables", () => {
    const t = translator("zh-CN")
    expect(t("action.connectTo", { host: "MacBook" })).toBe("连接到 MacBook")
  })
})
