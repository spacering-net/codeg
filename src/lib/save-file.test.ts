import {
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
  type MockInstance,
} from "vitest"

const h = vi.hoisted(() => ({
  native: vi.fn<(blob: Blob, name: string) => Promise<string | null>>(),
}))
vi.mock("@/lib/platform", () => ({ isDesktop: () => false }))
vi.mock("@/lib/native-shell", () => ({ saveFileNatively: h.native }))

import { downloadImage } from "./image-download"
import { saveTextFile } from "./save-file"

const w = window as unknown as Record<string, unknown>
const text = {
  content: "hi",
  suggestedName: "notes.md",
  mimeType: "text/markdown",
  filterName: "Markdown",
  ext: "md",
}

describe("saving a file", () => {
  let click: MockInstance<() => void>
  beforeEach(() => {
    h.native.mockReset()
    click = vi
      .spyOn(HTMLAnchorElement.prototype, "click")
      .mockImplementation(() => {})
    URL.createObjectURL = () => "blob:x"
    URL.revokeObjectURL = () => {}
  })
  afterEach(() => {
    delete w.__CODEG_MOBILE__
    vi.restoreAllMocks()
  })

  it("in a browser: the download link, the app not asked", async () => {
    expect(await saveTextFile(text)).toBe("saved")
    expect(
      await downloadImage({
        data: "aGk=",
        mime_type: "image/png",
        suggestedName: "a.png",
      })
    ).toBe(true)
    expect(click).toHaveBeenCalledTimes(2)
    expect(h.native).not.toHaveBeenCalled()
  })

  it("in the mobile app: through the app, a dismissal is a cancel", async () => {
    w.__CODEG_MOBILE__ = { shell: 1, platform: "ios", version: "2.0.0" }
    h.native.mockResolvedValueOnce("done").mockResolvedValueOnce("dismissed")
    expect(await saveTextFile(text)).toBe("saved")
    expect(await saveTextFile(text)).toBe("cancelled")
    h.native.mockResolvedValueOnce("dismissed")
    expect(
      await downloadImage({
        data: "aGk=",
        mime_type: "image/png",
        suggestedName: "a.png",
      })
    ).toBe(false)
    const [blob, name] = h.native.mock.calls[0]
    expect(name).toBe("notes.md")
    expect(blob.type).toBe("text/markdown")
    expect(h.native.mock.calls[2][1]).toBe("a.png")
    expect(click).not.toHaveBeenCalled()
  })

  it("in an app that cannot save: the download link", async () => {
    w.__CODEG_MOBILE__ = { shell: 1, platform: "ios", version: "2.0.0" }
    h.native.mockResolvedValue(null)
    expect(await saveTextFile(text)).toBe("saved")
    expect(click).toHaveBeenCalledTimes(1)
  })
})
