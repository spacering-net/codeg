import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  RelayUploadTooLargeError,
  SHELL_UPLOAD_MAX_FILE,
  isRelayUploadTooLargeError,
  shellUpload,
} from "./shell-upload"
import { FakeShellLink, enterRelayShell, leaveRelayShell } from "./testing"

let link: FakeShellLink

beforeEach(() => {
  link = new FakeShellLink()
  enterRelayShell(link)
})

afterEach(() => {
  leaveRelayShell()
  document.cookie = "codeg.locale=; expires=Thu, 01 Jan 1970 00:00:00 GMT"
})

// Lets the upload's first step (getting the port to the Shell) run.
const settle = () => new Promise<void>((resolve) => setTimeout(resolve, 0))

function fileOfSize(name: string, size: number): File {
  const file = new File(["x"], name)
  Object.defineProperty(file, "size", { value: size })
  return file
}

function outcome<T>(promise: Promise<T>) {
  return promise.then(
    (value) => ({ value }),
    (error: unknown) => ({ error })
  )
}

describe("shellUpload", () => {
  it("hands the fields and files to the Shell and reports progress", async () => {
    const file = new File(["hello"], "a.txt", { type: "text/plain" })
    const onProgress = vi.fn()
    const pending = shellUpload({
      path: "/api/upload_workspace_file",
      fields: [
        ["root_path", "/w"],
        ["target_path", "src"],
      ],
      files: [{ field: "file", file }],
      onProgress,
    })
    await settle()

    const [upload] = link.posted("upload")
    const { id } = upload
    expect(upload).toMatchObject({
      path: "/api/upload_workspace_file",
      fields: [
        ["root_path", "/w"],
        ["target_path", "src"],
      ],
    })
    expect(upload.files).toHaveLength(1)
    expect(upload.files[0].field).toBe("file")
    expect(upload.files[0].file).toBe(file)

    link.deliver({ type: "upload-progress", id, sent: 40, total: 90 })
    link.deliver({ type: "upload-progress", id, sent: 90, total: 90 })
    expect(onProgress.mock.calls).toEqual([
      [40, 90],
      [90, 90],
    ])

    link.deliver({
      type: "upload-done",
      id,
      status: 200,
      headers: [["content-type", "application/json"]],
      body: '{"ok":true}',
    })
    const response = await pending
    expect(response.status).toBe(200)
    expect(response.headers.get("content-type")).toBe("application/json")
    expect(response.body).toBe('{"ok":true}')
    expect(link.isListening(id)).toBe(false)
  })

  it("resolves with the Host's error status for the caller to read", async () => {
    const result = shellUpload({
      path: "/api/backup_upload",
      files: [{ field: "file", file: new File(["x"], "b.bin") }],
    })
    await settle()
    const [upload] = link.posted("upload")
    expect(upload.fields).toEqual([])
    link.deliver({
      type: "upload-done",
      id: upload.id,
      status: 413,
      headers: [],
      body: '{"code":"too_large","message":"nope"}',
    })
    await expect(result).resolves.toMatchObject({ status: 413 })
  })

  it("refuses a file over the relay's limit without asking the Shell", async () => {
    const big = fileOfSize("big.iso", SHELL_UPLOAD_MAX_FILE + 1)
    const error = await shellUpload({
      path: "/api/upload_attachment",
      files: [{ field: "file", file: big }],
    }).catch((err: unknown) => err)

    expect(error).toBeInstanceOf(RelayUploadTooLargeError)
    expect(isRelayUploadTooLargeError(error)).toBe(true)
    expect((error as Error).message).toContain("512 MB")
    expect(link.sent).toHaveLength(0)
  })

  it("takes a file of exactly the limit", async () => {
    const edge = fileOfSize("edge.bin", SHELL_UPLOAD_MAX_FILE)
    const result = outcome(
      shellUpload({
        path: "/api/upload_attachment",
        files: [{ field: "file", file: edge }],
      })
    )
    await settle()
    expect(link.posted("upload")).toHaveLength(1)
    const [upload] = link.posted("upload")
    link.deliver({
      type: "upload-done",
      id: upload.id,
      status: 200,
      headers: [],
      body: "{}",
    })
    expect("value" in (await result)).toBe(true)
  })

  it("words the limit in the app's language", async () => {
    document.cookie = "codeg.locale=zh_cn"
    const big = fileOfSize("big.iso", SHELL_UPLOAD_MAX_FILE + 1)
    const error = await shellUpload({
      path: "/api/upload_attachment",
      files: [{ field: "file", file: big }],
    }).catch((err: unknown) => err)
    const expected = "通过中继访问时单个文件不能超过 512 MB"
    expect((error as Error).message).toBe(expected)
  })

  it("maps the Shell's too_large to the same error", async () => {
    const result = shellUpload({
      path: "/api/upload_attachment",
      files: [{ field: "file", file: new File(["x"], "a") }],
    })
    await settle()
    const [upload] = link.posted("upload")
    link.deliver({
      type: "upload-error",
      id: upload.id,
      code: "too_large",
      message: "file too large",
    })
    await expect(result).rejects.toBeInstanceOf(RelayUploadTooLargeError)
  })

  it("maps a tunnel failure to a network error", async () => {
    const result = shellUpload({
      path: "/api/upload_attachment",
      files: [{ field: "file", file: new File(["x"], "a") }],
    })
    await settle()
    const [upload] = link.posted("upload")
    link.deliver({
      type: "upload-error",
      id: upload.id,
      code: "tunnel",
      message: "tunnel closed",
    })
    await expect(result).rejects.toThrow("Network error during upload")
  })

  it("cancels through the Shell and rejects with AbortError", async () => {
    const controller = new AbortController()
    const onProgress = vi.fn()
    const result = outcome(
      shellUpload({
        path: "/api/upload_workspace_file",
        files: [{ field: "file", file: new File(["x"], "a") }],
        onProgress,
        signal: controller.signal,
      })
    )
    await settle()
    const [upload] = link.posted("upload")

    controller.abort()

    expect(link.posted("upload-cancel")).toEqual([
      { type: "upload-cancel", id: upload.id },
    ])
    const settled = (await result) as { error: unknown }
    expect(settled.error).toBeInstanceOf(DOMException)
    expect((settled.error as DOMException).name).toBe("AbortError")
    // Nothing the Shell says afterwards reaches the caller.
    link.deliver({ type: "upload-progress", id: upload.id, sent: 1, total: 1 })
    expect(onProgress).not.toHaveBeenCalled()
  })

  it("maps the Shell's aborted to AbortError", async () => {
    const result = shellUpload({
      path: "/api/upload_attachment",
      files: [{ field: "file", file: new File(["x"], "a") }],
    })
    await settle()
    const [upload] = link.posted("upload")
    link.deliver({
      type: "upload-error",
      id: upload.id,
      code: "aborted",
      message: "",
    })
    await expect(result).rejects.toMatchObject({ name: "AbortError" })
  })

  it("sends nothing for a signal that was already aborted", async () => {
    const controller = new AbortController()
    controller.abort()
    await expect(
      shellUpload({
        path: "/api/upload_attachment",
        files: [{ field: "file", file: new File(["x"], "a") }],
        signal: controller.signal,
      })
    ).rejects.toMatchObject({ name: "AbortError" })
    await settle()
    expect(link.sent).toHaveLength(0)
  })

  it("fails as a network error without a Shell", async () => {
    leaveRelayShell()
    await expect(
      shellUpload({
        path: "/api/upload_attachment",
        files: [{ field: "file", file: new File(["x"], "a") }],
      })
    ).rejects.toThrow("Network error during upload")
  })
})
