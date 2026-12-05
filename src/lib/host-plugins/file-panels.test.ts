import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import { describe, expect, it } from "vitest"
import {
  MAX_PLUGIN_FILE_PANELS,
  MAX_PLUGIN_FILE_PANEL_EXTENSIONS,
  MAX_PLUGIN_FILE_READ_TEXT_BYTES,
  MAX_PLUGIN_FILE_WRITE_TEXT_BYTES,
  extractFileBaseName,
  extractFilePanelExtension,
  isPluginFileTextTruncated,
  pluginFilePanelKey,
  resolvePluginFilePanel,
  selectPluginFilePanels,
  truncateUtf8ToBytes,
  validatePluginFileReadRequest,
  validatePluginFileReadTextResult,
  validatePluginFileWriteRequest,
  type InstalledPlugin,
} from "./index"

describe("filePanels selection, extension matching, and P1-4 validation", () => {
  it("loads and localizes json-outline and json-editor examples with writable flags", () => {
    const outlineManifest = JSON.parse(
      readFileSync(
        resolve(
          process.cwd(),
          "examples/plugins/json-outline/codeg-plugin.json"
        ),
        "utf8"
      )
    ) as InstalledPlugin["manifest"]
    const editorManifest = JSON.parse(
      readFileSync(
        resolve(
          process.cwd(),
          "examples/plugins/json-editor/codeg-plugin.json"
        ),
        "utf8"
      )
    ) as InstalledPlugin["manifest"]

    const plugins: InstalledPlugin[] = [
      { enabled: true, manifest: outlineManifest },
      { enabled: true, manifest: editorManifest },
    ]

    const matched = selectPluginFilePanels(plugins, "/repo/PKG.JSON", "zh-CN")
    expect(matched).toEqual([
      {
        key: pluginFilePanelKey("codeg.json-outline", "outline"),
        pluginId: "codeg.json-outline",
        pluginName: "JSON Outline",
        id: "outline",
        title: "JSON 大纲",
        extensions: ["json"],
        writable: false,
      },
      {
        key: pluginFilePanelKey("codeg.json-editor", "editor"),
        pluginId: "codeg.json-editor",
        pluginName: "JSON Editor",
        id: "editor",
        title: "JSON 编辑器",
        extensions: ["json"],
        writable: true,
      },
    ])

    expect(
      resolvePluginFilePanel(
        plugins,
        "config.json",
        "codeg.json-editor:editor",
        "es"
      )?.title
    ).toBe("Editor JSON")
    expect(selectPluginFilePanels(plugins, "README.md")).toEqual([])
  })

  it("extracts basenames & extensions safely and enforces limits", () => {
    expect(MAX_PLUGIN_FILE_PANELS).toBe(16)
    expect(MAX_PLUGIN_FILE_PANEL_EXTENSIONS).toBe(16)
    expect(MAX_PLUGIN_FILE_READ_TEXT_BYTES).toBe(64 * 1024)
    expect(MAX_PLUGIN_FILE_WRITE_TEXT_BYTES).toBe(64 * 1024)

    expect(extractFileBaseName("/a/b/file.JSON")).toBe("file.JSON")
    expect(extractFileBaseName("C:\\dir\\notes.md\\")).toBe("notes.md")
    expect(extractFileBaseName("..")).toBe("")
    expect(extractFilePanelExtension(".env")).toBeNull()
    expect(extractFilePanelExtension("archive.tar.gz")).toBe("gz")
    expect(extractFilePanelExtension("src/app.c++")).toBe("c++")
  })

  it("truncates >64 KiB readText safely on UTF-8 codepoint boundaries and validates P1-4 writeText expectedRevision", () => {
    expect(() =>
      validatePluginFileReadRequest({ type: "readText" })
    ).not.toThrow()
    expect(() =>
      validatePluginFileReadRequest({ type: "readText", path: "/etc/passwd" })
    ).toThrow()

    const normal = validatePluginFileReadTextResult("hello", 3)
    expect(normal).toEqual({
      text: "hello",
      truncated: false,
      bufferRevision: 3,
    })
    expect(isPluginFileTextTruncated("hello")).toBe(false)

    // 21,846 CJK chars = 65,538 UTF-8 bytes (> 64 KiB) -> cleanly truncated to 21,845 chars (65,535 bytes)
    const oversized = "汉".repeat(21_846)
    expect(isPluginFileTextTruncated(oversized)).toBe(true)
    const truncatedResult = validatePluginFileReadTextResult(oversized, 9)
    expect(truncatedResult.truncated).toBe(true)
    expect(truncatedResult.bufferRevision).toBe(9)
    expect(truncatedResult.text).toBe("汉".repeat(21_845))

    // Surrogate pairs (4-byte emoji) are never split in half
    const emojiTrunc = truncateUtf8ToBytes("😀😀😀", 9)
    expect(emojiTrunc).toEqual({ text: "😀😀", truncated: true })

    // writeText payload validation with optional expectedRevision
    expect(
      validatePluginFileWriteRequest({
        type: "writeText",
        text: "ok",
      })
    ).toEqual({ text: "ok" })
    expect(
      validatePluginFileWriteRequest({
        type: "writeText",
        text: "ok",
        expectedRevision: 4,
      })
    ).toEqual({ text: "ok", expectedRevision: 4 })
    expect(() =>
      validatePluginFileWriteRequest({
        type: "writeText",
        text: "ok",
        expectedRevision: -1,
      })
    ).toThrow(/non-negative integer/i)
    expect(() =>
      validatePluginFileWriteRequest({
        type: "writeText",
        text: "ok",
        path: "/etc/passwd",
      })
    ).toThrow()
    expect(() =>
      validatePluginFileWriteRequest({
        type: "writeText",
        text: "bad\0text",
      })
    ).toThrow(/NUL/i)
    expect(() =>
      validatePluginFileWriteRequest({
        type: "writeText",
        text: oversized,
      })
    ).toThrow(/64 KiB/i)
  })
})
