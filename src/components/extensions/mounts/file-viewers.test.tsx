import { describe, it } from "vitest"

describe("useExtensionFileViewers", () => {
  it.todo("matches a file's folder-relative path against every viewer's globs")
  it.todo("answers nothing while extensions are off")
})

describe("ExtensionFileViewer", () => {
  it.todo("answers fileViewer/read with the buffer's content and revision")
  it.todo(
    "applies fileViewer/write to the buffer and refuses a stale base revision with conflict"
  )
  it.todo("refuses writes from a viewer that is not writable")
  it.todo("saves through the normal save flow only when asked")
})
