// Uploads carried by the relay Shell.
//
// Inside the Shell every request of the app goes through the Shell's service
// worker, which holds a request body in memory before it can send it, up to a
// bound. Uploads of user files have no such bound of their own, so they are
// handed to the Shell instead: the `File` objects themselves (cloned by
// reference, the browser keeps the bytes on disk), from which the Shell builds
// the multipart body and streams it through the tunnel slice by slice,
// reporting how much has been sent.

import { getCurrentEffectiveAppLocale } from "@/lib/i18n"
import { connectRelayShell, type RelayShellLink } from "./embedded"

/** Largest file the Shell takes (`SHELL_UPLOAD_MAX_FILE` of the protocol). */
export const SHELL_UPLOAD_MAX_FILE = 536_870_912

export const RELAY_UPLOAD_TOO_LARGE_CODE = "relay_upload_too_large"
const TOO_LARGE_I18N_KEY = "RelayApp.uploadTooLarge"
const TOO_LARGE_FALLBACK =
  "Files larger than 512 MB can't be uploaded over relay access."

export interface ShellUploadFile {
  /** Multipart field name. */
  field: string
  file: File
}

export interface ShellUploadRequest {
  /** Path of the Host endpoint, e.g. `/api/upload_attachment`. */
  path: string
  /** Text fields, sent before the files and in this order. */
  fields?: [string, string][]
  /** Files, sent after the fields and in this order. */
  files: ShellUploadFile[]
  /** Bytes of the request body sent so far, out of its total. */
  onProgress?: (sent: number, total: number) => void
  signal?: AbortSignal
}

export interface ShellUploadResponse {
  status: number
  headers: Headers
  body: string
}

/**
 * A file over the relay's upload limit. Shaped like a backend error (`code`,
 * `message`, `i18n_key`), so the app's error helpers show it like one; the
 * message is already in the app's language.
 */
export class RelayUploadTooLargeError extends Error {
  readonly code = RELAY_UPLOAD_TOO_LARGE_CODE
  readonly i18n_key = TOO_LARGE_I18N_KEY

  constructor(message: string) {
    super(message)
    this.name = "RelayUploadTooLargeError"
  }
}

export function isRelayUploadTooLargeError(err: unknown): boolean {
  return (
    typeof err === "object" &&
    err !== null &&
    (err as { code?: unknown }).code === RELAY_UPLOAD_TOO_LARGE_CODE
  )
}

// A plain message (no ICU arguments) at a dotted key, if the catalogue has it.
function lookupMessage(messages: unknown, key: string): string | null {
  let node = messages
  for (const part of key.split(".")) {
    if (!node || typeof node !== "object") return null
    node = (node as Record<string, unknown>)[part]
  }
  return typeof node === "string" && node.trim() ? node : null
}

// Outside React there is no translator at hand, so the message is read from
// the catalogue of the language the app shows, loaded only when needed.
async function tooLargeMessage(): Promise<string> {
  try {
    const { getMessagesForLocale } = await import("@/i18n/messages")
    const messages = await getMessagesForLocale(getCurrentEffectiveAppLocale())
    const text = lookupMessage(messages, TOO_LARGE_I18N_KEY)
    if (text) return text
  } catch {
    // Fall back to English below.
  }
  return TOO_LARGE_FALLBACK
}

async function tooLargeError(): Promise<RelayUploadTooLargeError> {
  return new RelayUploadTooLargeError(await tooLargeMessage())
}

function abortError(): DOMException {
  return new DOMException("Upload aborted", "AbortError")
}

// The same words the direct upload uses when its request fails in transit.
function tunnelError(): Error {
  return new Error("Network error during upload")
}

function responseHeaders(pairs: [string, string][]): Headers {
  try {
    return new Headers(pairs)
  } catch {
    // A header the Fetch API refuses is one no caller here reads.
    return new Headers()
  }
}

let nextUploadId = 0

/**
 * Send a `multipart/form-data` POST through the relay Shell and resolve with
 * the Host's answer, whatever its status. Rejects with an `AbortError`
 * `DOMException` when cancelled, a `RelayUploadTooLargeError` for a file over
 * `SHELL_UPLOAD_MAX_FILE`, and an `Error` when the tunnel fails.
 */
export async function shellUpload(
  request: ShellUploadRequest
): Promise<ShellUploadResponse> {
  const { signal } = request
  if (signal?.aborted) throw abortError()
  // The Shell refuses these too, before sending anything; refusing here saves
  // the round trip and works the same with any Shell.
  if (request.files.some(({ file }) => file.size > SHELL_UPLOAD_MAX_FILE)) {
    throw await tooLargeError()
  }

  return new Promise<ShellUploadResponse>((resolve, reject) => {
    const id = `upload-${++nextUploadId}`
    let link: RelayShellLink | null = null
    let unlisten: (() => void) | null = null
    let settled = false

    const settle = (action: () => void) => {
      if (settled) return
      settled = true
      unlisten?.()
      unlisten = null
      signal?.removeEventListener("abort", onAbort)
      action()
    }
    const onAbort = () => {
      if (settled) return
      link?.post({ type: "upload-cancel", id })
      settle(() => reject(abortError()))
    }
    signal?.addEventListener("abort", onAbort, { once: true })

    connectRelayShell().then(
      (shell) => {
        if (settled) return
        link = shell
        unlisten = shell.listen(id, (message) => {
          switch (message.type) {
            case "upload-progress":
              request.onProgress?.(message.sent, message.total)
              return
            case "upload-done":
              settle(() =>
                resolve({
                  status: message.status,
                  headers: responseHeaders(message.headers),
                  body: message.body,
                })
              )
              return
            case "upload-error":
              settle(() => {
                if (message.code === "too_large") {
                  void tooLargeError().then(reject)
                } else if (message.code === "aborted") {
                  reject(abortError())
                } else {
                  reject(tunnelError())
                }
              })
              return
            default:
              return
          }
        })
        try {
          shell.post({
            type: "upload",
            id,
            path: request.path,
            fields: request.fields ?? [],
            files: request.files.map(({ field, file }) => ({ field, file })),
          })
        } catch {
          settle(() => reject(tunnelError()))
        }
      },
      () => settle(() => reject(tunnelError()))
    )
  })
}
