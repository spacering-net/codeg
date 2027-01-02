import { beforeEach, describe, expect, it, vi } from "vitest"

const upload = vi.hoisted(() => vi.fn())
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  uploadLocalPathToRemote: upload,
}))
const toastError = vi.hoisted(() => vi.fn())
vi.mock("sonner", () => ({ toast: { error: toastError } }))

import {
  EmptyAttachmentError,
  UPLOAD_I18N_KEY_NOT_A_FILE,
  UPLOAD_I18N_KEY_QUOTA_EXCEEDED,
  UPLOAD_I18N_KEY_TOO_LARGE,
} from "@/lib/api"

import { uploadLocalPathsToRemote } from "./remote-path-upload"

const t = ((key: string, values?: { names?: string }) =>
  `${key}:${values?.names}`) as never

function refusal(i18nKey: string) {
  return { code: "io_error", message: "no", i18n_key: i18nKey }
}

beforeEach(() => {
  upload.mockReset()
  toastError.mockReset()
  vi.spyOn(console, "error").mockImplementation(() => {})
  vi.spyOn(console, "warn").mockImplementation(() => {})
})

describe("uploadLocalPathsToRemote", () => {
  it("hands over what was uploaded and names the rest by reason", async () => {
    const outcomes: Record<string, unknown> = {
      "/a/big.bin": refusal(UPLOAD_I18N_KEY_TOO_LARGE),
      "/a/folder": refusal(UPLOAD_I18N_KEY_NOT_A_FILE),
      "/a/full.txt": refusal(UPLOAD_I18N_KEY_QUOTA_EXCEEDED),
      "/a/lost.txt": new Error("offline"),
      "/a/empty.txt": new EmptyAttachmentError("empty.txt"),
    }
    upload.mockImplementation(async (path: string) => {
      if (path in outcomes) throw outcomes[path]
      return { path: `/srv${path}`, name: path, size: 1, mimeType: null }
    })
    const uploaded: [number, string, string][] = []
    await uploadLocalPathsToRemote(
      ["/a/one.txt", ...Object.keys(outcomes), "/a/two.txt"],
      {
        sessionId: "s",
        logLabel: "test",
        t,
        onUploaded: ({ index, name, result }) => {
          uploaded.push([index, name, result.path])
        },
      }
    )
    expect(upload).toHaveBeenCalledWith("/a/one.txt", "s")
    expect(uploaded.sort(([a], [b]) => a - b)).toEqual([
      [0, "one.txt", "/srv/a/one.txt"],
      [6, "two.txt", "/srv/a/two.txt"],
    ])
    expect(toastError.mock.calls.flat()).toEqual([
      "attachUploadTooLarge:big.bin",
      "attachUploadNotAFile:folder",
      "attachUploadQuotaExceeded:full.txt",
      "attachUploadFailed:lost.txt",
    ])
  })

  it("counts a file its taker could not handle as failed", async () => {
    upload.mockResolvedValue({ path: "/srv/a", name: "a", size: 1 })
    await uploadLocalPathsToRemote(["/a/one.png"], {
      sessionId: null,
      logLabel: "test",
      t,
      onUploaded: async () => {
        throw new Error("no preview")
      },
    })
    expect(toastError.mock.calls.flat()).toEqual(["attachUploadFailed:one.png"])
  })
})
