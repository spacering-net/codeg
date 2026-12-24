import { describe, expect, it } from "vitest"

import { chineseConverterFor } from "./chinese-script"

async function convert(
  text: string,
  uiLocale: string,
  language: string | null = null,
  settingLanguage: string | null = null
): Promise<string> {
  const converter = await chineseConverterFor(text, {
    language,
    settingLanguage,
    uiLocale,
  })
  return converter ? converter(text) : text
}

describe("chineseConverterFor", () => {
  it.each([
    ["這個組件的顯著問題", "这个组件的显著问题"],
    // Characters, not words.
    ["軟體和軟件", "软体和软件"],
    ["他看著我", "他看着我"],
    ["開著錄音", "开着录音"],
    ["著名的著作", "著名的著作"],
    ["嗰個", "嗰个"],
    ["软件里的文件", "软件里的文件"],
  ])("simplified: %s", async (text, expected) => {
    expect(await convert(text, "zh-CN")).toBe(expected)
    expect(await convert(expected, "zh-CN")).toBe(expected)
  })

  it.each([
    ["软件里的文件", "軟件裡的文件"],
    ["程序员的头发", "程序員的頭髮"],
    ["放在后面", "放在後面"],
    ["佢哋话", "佢哋話"],
    // Already traditional: the dictionary alone would write 萬裡, 不準.
    ["萬里長城不准拆", "萬里長城不准拆"],
    ["台灣", "台灣"],
    ["我們在开发这个", "我們在開發這個"],
    ["這是標題，软件", "這是標題，軟件"],
  ])("traditional: %s", async (text, expected) => {
    expect(await convert(text, "zh-TW")).toBe(expected)
    expect(await convert(expected, "zh-TW")).toBe(expected)
  })

  it("goes by the page's language, and by a bare zh when that is not Chinese", async () => {
    expect(await convert("这个", "zh-HK")).toBe("這個")
    expect(await convert("这个", "zh-TW", "zh", "zh")).toBe("這個")
    expect(await convert("這個", "en", "zh", "zh")).toBe("这个")
    expect(await convert("這個", "en", "zh", null)).toBe("這個")
    expect(await convert("這個", "en", "yue", "yue")).toBe("這個")
    expect(await convert("这个", "zh-TW", "yue", "yue")).toBe("這個")
  })

  it("converts Chinese in a text heard as another language", async () => {
    expect(await convert("Fix the 組件", "zh-CN", "en")).toBe("Fix the 组件")
  })

  it("leaves Japanese and Korean", async () => {
    expect(await convert("東京の会議", "zh-CN")).toBe("東京の会議")
    expect(await convert("東京會議", "zh-CN", "ja")).toBe("東京會議")
    expect(await convert("漢字 확인", "zh-CN", "ko")).toBe("漢字 확인")
  })
})
