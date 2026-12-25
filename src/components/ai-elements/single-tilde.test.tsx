import { render, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { expect, it, vi } from "vitest"

// The real Markdown pipelines; only app hooks with no bearing on them are
// stubbed.
vi.mock("@/components/ai-elements/link-safety", () => ({
  useStreamdownLinkSafety: () => ({ enabled: false }),
}))
vi.mock("@/hooks/use-open-url-target", () => ({
  useOpenUrlTarget: () => vi.fn(),
}))
vi.mock("@/hooks/use-appearance", () => ({
  useAppearance: () => ({ isDarkMode: false }),
}))

import { MarkdownDocumentPreview } from "@/components/files/markdown-document-preview"
import { SkillMarkdownBody } from "@/components/harness/skills/skill-markdown-body"
import { ReleaseNotes } from "@/components/settings/release-notes"
import enMessages from "@/i18n/messages/en.json"
import { MessageResponse } from "./message"
import { ReasoningMarkdown } from "./reasoning"

const RANGES = "大多是 180~500 天配 50~100 天减半"
const MARKDOWN = `${RANGES}，~~删掉~~。`

it.each([
  ["reply", <MessageResponse key="0">{MARKDOWN}</MessageResponse>],
  [
    "reasoning",
    <ReasoningMarkdown key="0" isStreaming={false}>
      {MARKDOWN}
    </ReasoningMarkdown>,
  ],
  [
    "document preview",
    <MarkdownDocumentPreview
      key="0"
      content={MARKDOWN}
      fileDir={null}
      previewRoot={null}
      openFilePreview={() => {}}
    />,
  ],
  ["skill body", <SkillMarkdownBody key="0" markdown={MARKDOWN} />],
  ["release notes", <ReleaseNotes key="0" notes={MARKDOWN} emptyLabel="" />],
])("%s: strikes out ~~text~~, not what is between ranges", async (_, node) => {
  const { container } = render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {node}
    </NextIntlClientProvider>
  )
  await waitFor(() => expect(container.textContent).toContain(RANGES))
  const struck = Array.from(container.querySelectorAll("del"))
  expect(struck.map((del) => del.textContent)).toEqual(["删掉"])
})
