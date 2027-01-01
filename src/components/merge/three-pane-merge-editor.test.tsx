import { useEffect } from "react"
import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"
import type { editor as MonacoEditorNs } from "monaco-editor"
import enMessages from "@/i18n/messages/en.json"

type Decoration = MonacoEditorNs.IModelDeltaDecoration

/** Decorations of each pane, in mount order: local, result, remote. */
const panes = vi.hoisted(
  () => [] as { decorations: unknown[]; type: (text: string) => void }[]
)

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
        let value = props.value ?? props.defaultValue ?? ""
        let changed = () => {}
        const pane = {
          decorations: [] as unknown[],
          type: (next: string) => {
            value = next
            changed()
          },
        }
        panes.push(pane)
        const nothing = { dispose: () => {} }
        props.onMount({
          getValue: () => value,
          setValue: pane.type,
          getPosition: () => null,
          getScrollTop: () => 0,
          getScrollLeft: () => 0,
          getScrolledVisiblePosition: (at: { lineNumber: number }) => ({
            top: at.lineNumber * 18,
            left: 0,
            height: 18,
          }),
          onDidScrollChange: () => nothing,
          onDidChangeModelContent: (listener: () => void) => {
            changed = listener
            return nothing
          },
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
        range: { startLineNumber: 2, startColumn: 2, endColumn: 2 },
        options: {
          blockClassName: "merge-hunk-conflict-insertion",
          blockIsAfterEnd: true,
        },
      },
    ])
  })
})

describe("ThreePaneMergeEditor typed edits", () => {
  beforeEach(() => {
    panes.length = 0
  })

  it("keeps what was typed when the next change is accepted", async () => {
    const onContentChange = renderEditor(
      text("a", "b", "c", "d", "e"),
      text("a", "B", "c", "D", "e"),
      text("a", "b2", "c", "d2", "e")
    )
    const title = enMessages.MergePage.acceptLocal
    fireEvent.click((await screen.findAllByTitle(title))[0])
    panes[1].type(text("import x", "a", "B by hand", "c", "d", "e"))

    fireEvent.click(await screen.findByTitle(title))
    expect(onContentChange).toHaveBeenLastCalledWith(
      text("import x", "a", "B by hand", "c", "D", "e")
    )
    expect(
      resultDecorations().map(({ range }) => range.startLineNumber)
    ).toEqual([3, 5])
  })
})

describe("ThreePaneMergeEditor arrows", () => {
  beforeEach(() => {
    panes.length = 0
  })

  // One side deletes a and b, then changes only the second line of the next
  // conflict: its text for that conflict starts with the c it left alone.
  const base = text("a", "b", "c", "d", "e")
  const deleting = text("c", "D", "e")
  const other = text("A", "b", "C", "Z", "e")

  it.each([
    ["local", deleting, other, enMessages.MergePage.acceptLocal],
    ["remote", other, deleting, enMessages.MergePage.acceptRemote],
  ])(
    "gives each conflict its own arrow on the %s side",
    async (_side, ours, theirs, title) => {
      const onContentChange = renderEditor(base, ours, theirs)
      const arrows = await screen.findAllByTitle(title)
      expect(arrows.map((arrow) => arrow.style.top)).toEqual(["18px", "36px"])

      fireEvent.click(arrows[0])
      expect(onContentChange).toHaveBeenLastCalledWith(text("c", "d", "e"))
    }
  )

  it("keeps apart two arrows that point at the last line", async () => {
    renderEditor(text("a", "b", "c", "d"), text("a", "c"), text("A", "B", "c"))
    const arrows = await screen.findAllByTitle(enMessages.MergePage.acceptLocal)
    expect(arrows.map((arrow) => arrow.style.top)).toEqual(["36px", "45px"])
  })
})
