import { useEffect } from "react"
import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"
import type { editor as MonacoEditorNs } from "monaco-editor"
import enMessages from "@/i18n/messages/en.json"

type Decoration = MonacoEditorNs.IModelDeltaDecoration

/** Decorations of each pane, in mount order: local, result, remote. */
const panes = vi.hoisted(() => [] as { decorations: unknown[] }[])

vi.mock("@/lib/monaco-local", () => ({}))
vi.mock("@monaco-editor/react", () => ({ useMonaco: () => null }))
vi.mock("@/lib/monaco-themes", () => ({
  defineMonacoThemes: () => {},
  MONACO_UNICODE_HIGHLIGHT_OPTIONS: {},
  useMonacoWorkspaceTheme: () => "vs",
}))
vi.mock("@/hooks/use-appearance", () => ({
  useZoomLevel: () => ({ zoomLevel: 100 }),
  useEditorFont: () => ({
    editorFontStack: "monospace",
    editorFontSize: 13,
    editorLigatures: false,
    editorWordWrap: false,
  }),
}))
vi.mock("next/dynamic", () => ({
  default: () =>
    function FakeMonacoEditor(props: {
      value?: string
      defaultValue?: string
      onMount: (editor: unknown) => void
    }) {
      useEffect(() => {
        const pane = { decorations: [] as unknown[] }
        panes.push(pane)
        let value = props.value ?? props.defaultValue ?? ""
        const nothing = { dispose: () => {} }
        props.onMount({
          getValue: () => value,
          setValue: (next: string) => {
            value = next
          },
          getPosition: () => null,
          getScrollTop: () => 0,
          getScrollLeft: () => 0,
          getScrolledVisiblePosition: () => ({ top: 0, left: 0, height: 18 }),
          onDidScrollChange: () => nothing,
          onDidChangeModelContent: () => nothing,
          onDidDispose: () => nothing,
          createDecorationsCollection: (initial: unknown[]) => {
            pane.decorations = initial
            return {
              set: (next: unknown[]) => {
                pane.decorations = next
              },
            }
          },
        })
        // eslint-disable-next-line react-hooks/exhaustive-deps -- mount only
      }, [])
      return null
    },
}))

import { ThreePaneMergeEditor } from "./three-pane-merge-editor"

const text = (...lines: string[]) => lines.join("\n")
const resultDecorations = () => panes[1].decorations as Decoration[]

function renderEditor(base: string, ours: string, theirs: string) {
  const onContentChange = vi.fn()
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ThreePaneMergeEditor
        base={base}
        ours={ours}
        theirs={theirs}
        merged=""
        onContentChange={onContentChange}
      />
    </NextIntlClientProvider>
  )
  return onContentChange
}

describe("ThreePaneMergeEditor result pane", () => {
  beforeEach(() => {
    panes.length = 0
  })

  it("marks where two insertions conflict until a side is accepted", async () => {
    const ours = text("a", "x", "b")
    const onContentChange = renderEditor(
      text("a", "b"),
      ours,
      text("a", "y", "b")
    )
    expect(resultDecorations()).toMatchObject([
      {
        range: { startLineNumber: 2, endLineNumber: 2 },
        options: {
          blockClassName: "merge-hunk-conflict-insertion",
          blockIsAfterEnd: false,
        },
      },
    ])

    fireEvent.click(await screen.findByTitle(enMessages.MergePage.acceptLocal))
    expect(onContentChange).toHaveBeenLastCalledWith(ours)
    expect(resultDecorations()).toMatchObject([
      {
        range: { startLineNumber: 2, endLineNumber: 2 },
        options: { className: "merge-hunk-applied-bg" },
      },
    ])
  })

  it("marks insertions at the end of the file below the last line", () => {
    renderEditor(text("a", "b"), text("a", "b", "x"), text("a", "b", "y"))
    expect(resultDecorations()).toMatchObject([
      {
        range: { startLineNumber: 2, endLineNumber: 2 },
        options: {
          blockClassName: "merge-hunk-conflict-insertion",
          blockIsAfterEnd: true,
        },
      },
    ])
  })
})
