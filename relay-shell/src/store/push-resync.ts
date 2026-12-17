/**
 * "The browser changed this origin's push subscription": set by the service
 * worker on `pushsubscriptionchange` (`sw/push.ts`), cleared by the Shell
 * page once it has told the computer (`page/push-resync.ts`). Kept in the
 * Shell's database, which the worker opens too, so it survives until a page
 * with a tunnel comes along.
 */
import { kvBackend } from "./db.ts"

const PUSH_RESYNC_KEY = "pushResync"

/** The worker posts `PUSH_RESYNC_MESSAGE` here after setting the mark. */
export const PUSH_RESYNC_CHANNEL = "codeg-relay-push"
export const PUSH_RESYNC_MESSAGE = { type: "push-resync", v: 1 } as const

export async function markPushResync(): Promise<void> {
  await (await kvBackend()).put("meta", PUSH_RESYNC_KEY, Date.now())
}

/** When the mark was set (Unix ms), or null. */
export async function pushResyncMark(): Promise<number | null> {
  const value = await (await kvBackend()).get<unknown>("meta", PUSH_RESYNC_KEY)
  return typeof value === "number" ? value : null
}

/**
 * Clears the mark if it is still the one read as `mark`: the worker may
 * have set a newer one meanwhile, which needs its own report.
 */
export async function clearPushResync(mark: number): Promise<void> {
  await (
    await kvBackend()
  ).update("meta", PUSH_RESYNC_KEY, (value) =>
    value === mark ? null : undefined
  )
}
