import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { WorkTask } from "@/lib/types"

import { TaskDetailSheet } from "./task-detail-sheet"

vi.mock("@/lib/api", () => ({
  workTaskGet: vi.fn().mockRejectedValue(new Error("not in this test")),
  readFileBase64: vi.fn(),
  readWorkspaceFileBase64: vi.fn(),
  getFolderConversation: vi.fn().mockRejectedValue(new Error("no transcript")),
  workTaskChangedFiles: vi.fn().mockResolvedValue([]),
  workTaskDiff: vi.fn().mockResolvedValue(""),
  workTaskEvents: vi.fn().mockResolvedValue([]),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn().mockResolvedValue(() => {}),
  onTransportReconnect: vi.fn(() => () => {}),
}))
vi.mock("@/components/ai-elements/link-safety", () => ({
  useStreamdownLinkSafety: () => ({ enabled: false }),
}))
vi.mock("@/components/diff/unified-diff-preview", () => ({
  UnifiedDiffPreview: () => <div />,
}))
vi.mock("./task-message-composer", () => ({
  TaskMessageComposer: () => <div />,
}))
vi.mock("./task-transcript-dialog", () => ({
  TaskTranscriptDialog: () => null,
}))

function markdown(label: string) {
  return [
    "##### Details",
    "",
    "###### Example",
    "",
    `See \`${label}\`.`,
    "",
    "```ts",
    "const answer = 42",
    "```",
    "",
    "| Name |",
    "| --- |",
    "| answer |",
  ].join("\n")
}

describe("task Markdown typography", () => {
  it("scales the result and thread reply to the drawer's compact text", () => {
    const task = {
      id: 7,
      folder_id: 1,
      title: "Check the answer",
      status: "done",
      files_changed: 0,
      result_summary: markdown("summary"),
      writeback_drafts: { "42": markdown("reply") },
    } as unknown as WorkTask

    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <TaskDetailSheet
          open
          onOpenChange={vi.fn()}
          task={task}
          folderName="repo"
          onMerge={vi.fn()}
          onComplete={vi.fn()}
          onDeliverPr={vi.fn()}
          onCancel={vi.fn()}
          onEdit={vi.fn()}
          onSchedule={vi.fn()}
        />
      </NextIntlClientProvider>
    )

    for (const label of ["summary", "reply"]) {
      const inline = screen.getByText(label)
      expect(inline.matches('code[data-streamdown="inline-code"]')).toBe(true)
      const panel = inline.closest(".text-xs")!
      for (const tag of ["h5", "h6", "th", "td"]) {
        expect(panel.querySelector(tag)).toBeInTheDocument()
        expect(panel).toHaveClass(`[&_${tag}]:text-xs`)
      }
      expect(
        panel.querySelector('[data-streamdown="code-block-body"] code')
      ).toBeInTheDocument()
      expect(panel).toHaveClass(
        '[&_[data-streamdown="code-block-body"]]:text-[0.6875rem]',
        '[&_[data-streamdown="raw-code-block"]]:text-[0.6875rem]'
      )
    }
  })
})
