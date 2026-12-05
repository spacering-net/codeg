import { render } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"

vi.mock("next-intl", () => ({ useTranslations: () => (key: string) => key }))
vi.mock("@/components/ai-elements/link-safety", () => ({
  useStreamdownLinkSafety: () => ({ enabled: false }),
  parseLocalFileTarget: () => null,
}))

// The real Streamdown animate plugin: the split is its, and an upgrade that
// changed it should fail here rather than on screen.
import { MessageResponse } from "@/components/ai-elements/message"
import { LIVE_TEXT_ANIMATION } from "./content-parts-renderer"

function fadeUnits(text: string): string[] {
  const { container } = render(
    <MessageResponse
      mode="streaming"
      parseIncompleteMarkdown
      animated={LIVE_TEXT_ANIMATION}
      isAnimating
    >
      {text}
    </MessageResponse>
  )
  return [...container.querySelectorAll("[data-sd-animate]")].map((span) =>
    (span.textContent ?? "").trim()
  )
}

describe("the fade of the prose being written", () => {
  it("fades English a word at a time", () => {
    expect(fadeUnits("Reading the file")).toEqual(["Reading", "the", "file"])
  })

  it("fades Chinese and Japanese a character at a time, though they have no spaces", () => {
    // As one growing "word", a run of Chinese would never fade at all.
    expect(fadeUnits("正在读取文件")).toEqual([
      "正",
      "在",
      "读",
      "取",
      "文",
      "件",
    ])
    expect(fadeUnits("ファイルを読む")).toEqual([
      "フ",
      "ァ",
      "イ",
      "ル",
      "を",
      "読",
      "む",
    ])
  })

  it("splits a mixed line at every word and every character", () => {
    expect(fadeUnits("Run 测试 now")).toEqual(["Run", "测", "试", "now"])
  })
})
