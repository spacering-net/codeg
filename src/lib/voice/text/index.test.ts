import { afterEach, describe, expect, it, vi } from "vitest"

import { cleanTranscript, type CleanOptions } from "./index"

const options = (over: Partial<CleanOptions> = {}): CleanOptions => ({
  language: "zh",
  settingLanguage: null,
  uiLocale: "zh-CN",
  removeFillers: true,
  terms: [{ word: "GitHub", heard: ["吉特哈布"] }],
  ...over,
})

afterEach(() => {
  vi.restoreAllMocks()
})

describe("cleanTranscript", () => {
  it.each<[text: string, over: Partial<CleanOptions>, expected: string]>([
    [" 嗯, 我用 git hub 提交了, 呃对吗? ", {}, "我用 GitHub 提交了，对吗？"],
    ["這個組件,推到吉特哈布", {}, "这个组件，推到GitHub"],
    ["嗯,软件里的文件", { uiLocale: "zh-TW" }, "軟件裡的文件"],
    [
      "Um, push it to git hub.",
      { language: "en", uiLocale: "en" },
      "Push it to GitHub.",
    ],
    [
      "えーと 今日 は 晴れ です",
      { language: "ja", modelId: "sensevoice-small-q8" },
      "今日は晴れです",
    ],
    ["음, 시작하자", { language: "ko", uiLocale: "ko" }, "시작하자"],
    ["嗯, 好的", { removeFillers: false }, "嗯，好的"],
    ["  ", {}, ""],
  ])("%s", async (text, over, expected) => {
    expect(await cleanTranscript(text, options(over))).toBe(expected)
    expect(await cleanTranscript(expected, options(over))).toBe(expected)
  })

  it("closes gaps between Japanese words for SenseVoice only", async () => {
    const over = { language: "ja", modelId: "another-model" }
    expect(await cleanTranscript("今日 は 晴れ", options(over))).toBe(
      "今日 は 晴れ"
    )
  })

  it("takes the settings' language when none was heard", async () => {
    const over = { language: null, settingLanguage: "ja" }
    expect(await cleanTranscript("東京會議, 明日", options(over))).toBe(
      "東京會議, 明日"
    )
  })

  it("sets only the characters and terms right after polishing", async () => {
    expect(
      await cleanTranscript("嗯, 繁體 git hub", options({ polished: true }))
    ).toBe("嗯, 繁体 GitHub")
  })

  it("keeps what the earlier steps did when one fails", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    const broken = [{ word: null as unknown as string, heard: [] }]
    expect(
      await cleanTranscript("嗯, 這個組件", options({ terms: broken }))
    ).toBe("这个组件")
    expect(warn).toHaveBeenCalledOnce()
  })
})
