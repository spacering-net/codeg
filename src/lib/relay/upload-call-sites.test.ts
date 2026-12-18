// The three uploads of user files switch to the relay Shell inside it, and
// keep their direct paths everywhere else.

import {
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
  type Mock,
} from "vitest"

vi.mock("@/lib/transport", () => ({
  getTransport: vi.fn(),
  getShellTransport: vi.fn(),
  getServerBaseUrl: () => window.location.origin,
  isDesktop: () => false,
  isRemoteDesktopMode: () => false,
  getActiveRemoteConnectionId: () => null,
  notifyRemoteDesktopUnauthorized: vi.fn(),
}))

const notifyWebUnauthorized = vi.hoisted(() => vi.fn())
vi.mock("@/lib/transport/web-connection-store", () => ({
  notifyWebUnauthorized,
}))

import {
  isUploadAbortError,
  uploadAttachment,
  uploadBackupWeb,
  uploadWorkspaceFile,
} from "@/lib/api"

import { RelayUploadTooLargeError, SHELL_UPLOAD_MAX_FILE } from "./shell-upload"
import { FakeShellLink, enterRelayShell, leaveRelayShell } from "./testing"

let link: FakeShellLink
let fetchMock: Mock
let xhrMock: Mock

const settle = () => new Promise<void>((resolve) => setTimeout(resolve, 0))

function lastUpload() {
  const uploads = link.posted("upload")
  const upload = uploads[uploads.length - 1]
  if (!upload) throw new Error("nothing was handed to the Shell")
  return upload
}

function answer(status: number, body: unknown) {
  link.deliver({
    type: "upload-done",
    id: lastUpload().id,
    status,
    headers: [["content-type", "application/json"]],
    body: JSON.stringify(body),
  })
}

beforeEach(() => {
  link = new FakeShellLink()
  enterRelayShell(link)
  fetchMock = vi.fn(() => Promise.reject(new Error("fetch must not be used")))
  vi.stubGlobal("fetch", fetchMock)
  // A `function`, so that `new XMLHttpRequest()` reaches it.
  xhrMock = vi.fn(function () {
    throw new Error("XMLHttpRequest must not be used")
  })
  vi.stubGlobal("XMLHttpRequest", xhrMock)
  notifyWebUnauthorized.mockClear()
})

afterEach(() => {
  leaveRelayShell()
  vi.unstubAllGlobals()
})

describe("uploadAttachment inside the Shell", () => {
  it("hands the file and session to the Shell and returns the result", async () => {
    const file = new File(["png"], "shot.png", { type: "image/png" })
    const result = uploadAttachment(file, "session-7")
    await settle()

    expect(lastUpload()).toMatchObject({
      path: "/api/upload_attachment",
      fields: [["session_id", "session-7"]],
    })
    expect(lastUpload().files).toEqual([{ field: "file", file }])
    const uploaded = {
      path: "/home/u/.codeg/uploads/s/shot.png",
      name: "shot.png",
      mime_type: "image/png",
      size: 3,
    }
    answer(200, uploaded)

    await expect(result).resolves.toEqual(uploaded)
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it("sends no session field without a session", async () => {
    const result = uploadAttachment(new File(["x"], "a.txt"))
    await settle()
    expect(lastUpload().fields).toEqual([])
    answer(200, { path: "/p" })
    await result
  })

  it("throws the backend's error body for a failure", async () => {
    const result = uploadAttachment(new File(["x"], "a.txt"))
    await settle()
    const error = {
      code: "quota_exceeded",
      message: "Upload quota exceeded",
      i18n_key: "uploadQuotaExceeded",
    }
    answer(507, error)
    await expect(result).rejects.toEqual(error)
  })

  it("raises the unauthorized dialog for a 401", async () => {
    const result = uploadAttachment(new File(["x"], "a.txt"))
    await settle()
    answer(401, {})
    await expect(result).rejects.toThrow("Unauthorized")
    expect(notifyWebUnauthorized).toHaveBeenCalledWith("proxy")
  })

  it("still skips an empty file before anything is sent", async () => {
    await expect(uploadAttachment(new File([], "empty.txt"))).rejects.toThrow(
      /Empty file/
    )
    expect(link.sent).toHaveLength(0)
  })
})

describe("uploadWorkspaceFile inside the Shell", () => {
  it("sends the destination fields first, then the file, with progress", async () => {
    const file = new File(["data"], "notes.md")
    const onProgress = vi.fn()
    const result = uploadWorkspaceFile({
      rootPath: "/repo",
      targetPath: "docs",
      relativePath: "sub/notes.md",
      file,
      onProgress,
    })
    await settle()

    const upload = lastUpload()
    expect(upload).toMatchObject({
      path: "/api/upload_workspace_file",
      fields: [
        ["root_path", "/repo"],
        ["target_path", "docs"],
        ["relative_path", "sub/notes.md"],
      ],
    })
    expect(upload.files).toEqual([{ field: "file", file }])

    link.deliver({ type: "upload-progress", id: upload.id, sent: 5, total: 9 })
    expect(onProgress).toHaveBeenCalledWith(5, 9)

    answer(200, { path: "/repo/docs/sub/notes.md", name: "notes.md", size: 4 })
    await expect(result).resolves.toEqual({
      path: "/repo/docs/sub/notes.md",
      name: "notes.md",
      size: 4,
    })
    expect(xhrMock).not.toHaveBeenCalled()
  })

  it("leaves out an empty relative path", async () => {
    const result = uploadWorkspaceFile({
      rootPath: "/repo",
      targetPath: "",
      file: new File(["x"], "a"),
    })
    await settle()
    expect(lastUpload().fields).toEqual([
      ["root_path", "/repo"],
      ["target_path", ""],
    ])
    answer(200, { path: "/repo/a", name: "a", size: 1 })
    await result
  })

  it("rejects a cancelled upload as an abort the dialog recognises", async () => {
    const controller = new AbortController()
    const result = uploadWorkspaceFile({
      rootPath: "/repo",
      targetPath: "",
      file: new File(["x"], "a"),
      signal: controller.signal,
    })
    await settle()
    controller.abort()

    const error = await result.catch((err: unknown) => err)
    expect(isUploadAbortError(error)).toBe(true)
    expect(link.posted("upload-cancel")).toHaveLength(1)
  })

  it("explains a file over the relay's limit", async () => {
    const file = new File(["x"], "huge.bin")
    Object.defineProperty(file, "size", { value: SHELL_UPLOAD_MAX_FILE + 1 })
    const error = await uploadWorkspaceFile({
      rootPath: "/repo",
      targetPath: "",
      file,
    }).catch((err: unknown) => err)
    expect(error).toBeInstanceOf(RelayUploadTooLargeError)
    expect(link.sent).toHaveLength(0)
  })
})

describe("uploadBackupWeb inside the Shell", () => {
  it("hands the archive to the Shell and returns the upload id", async () => {
    const file = new File(["zip"], "backup.codeg")
    const onProgress = vi.fn()
    const result = uploadBackupWeb(file, onProgress)
    await settle()

    const upload = lastUpload()
    expect(upload).toMatchObject({ path: "/api/backup_upload", fields: [] })
    expect(upload.files).toEqual([{ field: "file", file }])
    link.deliver({ type: "upload-progress", id: upload.id, sent: 3, total: 3 })
    expect(onProgress).toHaveBeenCalledWith(3, 3)

    answer(200, { uploadId: "u-1", fileName: "backup.codeg" })
    await expect(result).resolves.toBe("u-1")
  })
})

describe("outside the Shell", () => {
  it("uploads attachments with fetch as before", async () => {
    leaveRelayShell()
    fetchMock.mockResolvedValue(
      new Response(JSON.stringify({ path: "/p" }), { status: 200 })
    )
    await expect(uploadAttachment(new File(["x"], "a.txt"))).resolves.toEqual({
      path: "/p",
    })
    expect(fetchMock).toHaveBeenCalledWith(
      `${window.location.origin}/api/upload_attachment`,
      expect.objectContaining({ method: "POST" })
    )
    expect(link.sent).toHaveLength(0)
  })

  it("uploads backups with XMLHttpRequest as before", async () => {
    leaveRelayShell()
    await expect(uploadBackupWeb(new File(["x"], "b.codeg"))).rejects.toThrow(
      "XMLHttpRequest must not be used"
    )
    expect(link.sent).toHaveLength(0)
  })
})
