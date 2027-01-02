/**
 * Files of this desktop, by path, for a window of a remote workspace: the
 * backend cannot read them there, so they are uploaded to it first.
 */

import type { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  isEmptyAttachmentError,
  UPLOAD_I18N_KEY_NOT_A_FILE,
  UPLOAD_I18N_KEY_QUOTA_EXCEEDED,
  UPLOAD_I18N_KEY_TOO_LARGE,
  UPLOAD_MAX_BYTES,
  uploadLocalPathToRemote,
} from "@/lib/api"
import { extractAppCommandError } from "@/lib/app-error"
import type { UploadAttachmentResult } from "@/lib/types"

const CONCURRENCY = 3

/** An uploaded file, before the next one of its worker starts. */
export interface UploadedLocalPath {
  /** Its place in the given paths. */
  index: number
  /** Its path on this desktop. */
  localPath: string
  /** Its name on this desktop. */
  name: string
  result: UploadAttachmentResult
}

/**
 * Uploads `paths`, a few at a time, handing each to `onUploaded` as it is
 * there; resolves once all are settled. Those that could not be uploaded (or
 * whose `onUploaded` failed) are named in one toast per reason; an empty file
 * is left out without one.
 */
export async function uploadLocalPathsToRemote(
  paths: readonly string[],
  options: {
    sessionId: string | null
    /** Names the caller in the console. */
    logLabel: string
    t: ReturnType<typeof useTranslations<"Folder.chat.messageInput">>
    onUploaded: (file: UploadedLocalPath) => void | Promise<void>
  }
): Promise<void> {
  const { sessionId, logLabel, t, onUploaded } = options
  const failed: Array<{ name: string; reason: unknown }> = []
  const oversize: string[] = []
  const directories: string[] = []
  const quotaRejected: string[] = []

  let cursor = 0
  const workers = Array.from(
    { length: Math.min(CONCURRENCY, paths.length) },
    async () => {
      while (cursor < paths.length) {
        const index = cursor++
        const localPath = paths[index]
        const name = localPath.split(/[/\\]/).pop() || localPath
        try {
          const result = await uploadLocalPathToRemote(localPath, sessionId)
          await onUploaded({ index, localPath, name, result })
        } catch (error) {
          if (isEmptyAttachmentError(error)) {
            console.warn(
              `[${logLabel}] skipping empty remote-drop attachment: ${name}`
            )
            continue
          }
          // The Rust side tags structured upload errors with an
          // `i18n_key` (see `app_error::UPLOAD_I18N_KEY_*`); branch
          // on the key so each user-visible category lands in its own
          // toast instead of the generic "upload failed" bucket.
          // Falling back to the bare message would couple us to the
          // exact English phrasing in `remote_proxy.rs`.
          const i18nKey = extractAppCommandError(error)?.i18n_key ?? null
          if (i18nKey === UPLOAD_I18N_KEY_TOO_LARGE) {
            oversize.push(name)
          } else if (i18nKey === UPLOAD_I18N_KEY_NOT_A_FILE) {
            // Dragging a directory or a special file (FIFO, device
            // node) lands here. The Rust guard short-circuits before
            // we even read bytes; surface a dedicated toast so the
            // user understands why nothing was attached.
            directories.push(name)
          } else if (i18nKey === UPLOAD_I18N_KEY_QUOTA_EXCEEDED) {
            quotaRejected.push(name)
          } else {
            failed.push({ name, reason: error })
          }
        }
      }
    }
  )
  await Promise.all(workers)

  if (oversize.length > 0) {
    toast.error(
      t("attachUploadTooLarge", {
        limit: Math.round(UPLOAD_MAX_BYTES / (1024 * 1024)),
        names: oversize.join(", "),
      })
    )
  }
  if (directories.length > 0) {
    toast.error(t("attachUploadNotAFile", { names: directories.join(", ") }))
  }
  if (quotaRejected.length > 0) {
    toast.error(
      t("attachUploadQuotaExceeded", { names: quotaRejected.join(", ") })
    )
  }
  if (failed.length > 0) {
    for (const f of failed) {
      console.error(
        `[${logLabel}] remote path upload failed (${f.name}):`,
        f.reason
      )
    }
    toast.error(
      t("attachUploadFailed", { names: failed.map((f) => f.name).join(", ") })
    )
  }
}
