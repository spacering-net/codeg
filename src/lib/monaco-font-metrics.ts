import type { Monaco } from "@monaco-editor/react"
import type { editor as MonacoEditor } from "monaco-editor"

const observedInstances = new WeakSet<Monaco>()

export function observeEditorFonts(monaco: Monaco) {
  const fonts = document.fonts
  if (!fonts || observedInstances.has(monaco)) return
  observedInstances.add(monaco)

  const measured = new WeakSet<FontFace>()
  const { EditorOption } = monaco.editor
  monaco.editor.onDidCreateEditor((editor: MonacoEditor.ICodeEditor) => {
    const measureFont = async () => {
      const { fontFamily, fontSize, fontWeight } = editor.getOption(
        EditorOption.fontInfo
      )
      const font = `${fontWeight} ${fontSize}px ${fontFamily}`
      // Sample the halfwidth and fullwidth glyphs Monaco uses for columns one
      // at a time: `load` rejects if any matching face fails, which would hide
      // a face that did load for the other glyph. A glyph whose face is
      // unavailable keeps the fallback metrics Monaco already measured.
      const results = await Promise.allSettled(
        ["n", "ｍ"].map((glyph) => fonts.load(font, glyph))
      )
      const faces = results.flatMap((result) =>
        result.status === "fulfilled" ? result.value : []
      )
      // System fonts return no faces. Diff panes and reopened files can share
      // the same face and Monaco's font metrics cache.
      if (!faces.some((face) => !measured.has(face))) return
      for (const face of faces) measured.add(face)
      await fonts.ready
      monaco.editor.remeasureFonts()
    }

    void measureFont()
    editor.onDidChangeConfiguration((event) => {
      if (
        event.hasChanged(EditorOption.fontFamily) ||
        event.hasChanged(EditorOption.fontWeight)
      ) {
        void measureFont()
      }
    })
  })
}
