import type { Monaco } from "@monaco-editor/react"
import { afterEach, describe, expect, it, vi } from "vitest"

import { observeEditorFonts } from "./monaco-font-metrics"

afterEach(() => vi.unstubAllGlobals())

function setup() {
  const fonts = Object.assign(new EventTarget(), {
    load: vi
      .fn<(font: string, text?: string) => Promise<object[]>>()
      .mockResolvedValue([]),
    ready: Promise.resolve(),
  })
  vi.stubGlobal("document", { fonts })
  const api = {
    EditorOption: {
      fontInfo: "fontInfo",
      fontFamily: "fontFamily",
      fontWeight: "fontWeight",
    },
    onDidCreateEditor: vi.fn(),
    remeasureFonts: vi.fn(),
  }
  const monaco = { editor: api } as unknown as Monaco
  observeEditorFonts(monaco)
  observeEditorFonts(monaco)
  function open(fontFamily: string) {
    const info = { fontFamily, fontSize: 15, fontWeight: "normal" }
    const editor = {
      getOption: () => info,
      onDidChangeConfiguration: vi.fn(),
    }
    for (const [created] of api.onDidCreateEditor.mock.calls) created(editor)
    return (family: string) => {
      info.fontFamily = family
      const [[change]] = editor.onDidChangeConfiguration.mock.calls
      change({ hasChanged: (key: string) => key === "fontFamily" })
    }
  }
  return { fonts, api, open }
}

describe("Monaco font metrics", () => {
  it("leaves system fonts and unrelated UI font loads alone", async () => {
    const { fonts, api, open } = setup()
    open("monospace")
    const probes = fonts.load.mock.calls.length
    fonts.dispatchEvent(new Event("loading"))
    fonts.dispatchEvent(new Event("loadingdone"))
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(fonts.load).toHaveBeenCalledTimes(probes)
    expect(api.remeasureFonts).not.toHaveBeenCalled()
  })

  it("remeasures a loaded editor face once across panes, including a late font switch", async () => {
    const { fonts, api, open } = setup()
    let finish!: (faces: object[]) => void
    const loaded = new Promise<object[]>((resolve) => {
      finish = resolve
    })
    fonts.load.mockReturnValue(loaded)
    const switchFont = open('"JetBrains Mono Variable", monospace')
    open('"JetBrains Mono Variable", monospace')
    expect(api.onDidCreateEditor).toHaveBeenCalledTimes(1)
    expect(api.remeasureFonts).not.toHaveBeenCalled()
    finish([{}])
    await vi.waitFor(() => expect(api.remeasureFonts).toHaveBeenCalledTimes(1))

    fonts.load.mockResolvedValue([{}])
    switchFont('"Fira Code Variable", monospace')
    await vi.waitFor(() => expect(api.remeasureFonts).toHaveBeenCalledTimes(2))
  })

  it("keeps the fallback if the editor font fails to load, and retries on reopen", async () => {
    const { fonts, api, open } = setup()
    fonts.load.mockRejectedValue(new Error("font unavailable"))
    open("CustomFont, monospace")
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(api.remeasureFonts).not.toHaveBeenCalled()
    fonts.load.mockResolvedValue([{}])
    open("CustomFont, monospace")
    await vi.waitFor(() => expect(api.remeasureFonts).toHaveBeenCalledTimes(1))
  })

  it("remeasures a face that loaded even if another glyph's face failed", async () => {
    const { fonts, api, open } = setup()
    const latin = {}
    fonts.load.mockImplementation((_font, text) =>
      text === "n"
        ? Promise.resolve([latin])
        : Promise.reject(new Error("fullwidth face unavailable"))
    )
    open('"Custom Mono", monospace')
    await vi.waitFor(() => expect(api.remeasureFonts).toHaveBeenCalledTimes(1))
    expect(fonts.load).toHaveBeenCalledWith(
      'normal 15px "Custom Mono", monospace',
      "n"
    )
  })
})
