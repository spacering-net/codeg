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
      let faces: FontFace[]
      try {
        // Sample the halfwidth and fullwidth glyphs Monaco uses for columns.
        faces = await fonts.load(
          `${fontWeight} ${fontSize}px ${fontFamily}`,
          "nｍ"
        )
      } catch {
        // The editor continues using the fallback if the font is unavailable.
        return
      }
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
