import { stripUploadedImagePayloads } from "@/lib/api"
import {
  getActiveRemoteConnectionId,
  getServerBaseUrl,
  isDesktop,
} from "@/lib/transport"
import type { PromptDraft, PromptInputBlock } from "@/lib/types"
import { randomUUID } from "@/lib/utils"

// The messages waiting to be sent, in localStorage, so that a reload, a closed
// window or a crash loses none of them. Every page (a window, a browser tab)
// writes a list of its own per conversation; one that is gone leaves its lists
// behind, and the page that opens the conversation next takes them over. Only
// to show them: a restored message is never sent by itself.
//
// Storage that is full or switched off costs only this: the messages go on in
// memory, and nobody is told.

/** A conversation's id, or the draft tab a new conversation is written in. */
export type PromptOwner = number | `draft:${string}`

export function draftOwner(tabId: string): PromptOwner {
  return `draft:${tabId}`
}

/** `not_sent`: it certainly never reached the agent. `unconfirmed`: nothing
 *  says it did, nor that it didn't. */
export type UnsentDelivery = "not_sent" | "unconfirmed"

export interface UnsentPrompt {
  /** The id it was sent under (`clientMessageId`), or its queued row's. */
  opId: string
  draft: PromptDraft
  modeId: string | null
  delivery: UnsentDelivery
  /** Why, when something said so. */
  reason: string | null
  /** The backend kept what was to be sent and `draft` is only its display
   *  copy: good for writing the message again, not for sending. */
  held?: boolean
  /** An attachment was too large to store and is missing from `draft`. */
  attachmentsLost?: boolean
}

interface StoredList {
  savedAt: number
  rows: UnsentPrompt[]
}

const LIST_PREFIX = "codeg:queue:"
const MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000
/** Pictures are stored while a list stays under this: all of Codeg's settings
 *  and drafts share the few megabytes a browser gives a page. */
const MAX_CHARS_WITH_PICTURES = 1_000_000

/** `codeg:queue:<backend>:<owner>:<page>`. Backends share a localStorage only
 *  in the desktop app's remote windows; elsewhere each has its own origin. A
 *  remote one is its address: a saved connection can be pointed at another
 *  server, whose conversations have the same ids. */
function listKey(owner: PromptOwner, page: string): string {
  const backend =
    getActiveRemoteConnectionId() === null
      ? "local"
      : `remote-${encodeURIComponent(getServerBaseUrl())}`
  return `${LIST_PREFIX}${backend}:${owner}:${page}`
}

function storedKeys(prefix: string): string[] {
  const keys: string[] = []
  for (let i = 0; i < localStorage.length; i++) {
    const key = localStorage.key(i)
    if (key?.startsWith(prefix)) keys.push(key)
  }
  return keys
}

/** The list under `key`. One that can't be read, or that nobody opened for a
 *  month, is dropped. */
function readList(key: string): UnsentPrompt[] | null {
  const json = localStorage.getItem(key)
  if (json === null) return null
  try {
    const { savedAt, rows } = JSON.parse(json) as Partial<StoredList>
    if (
      Array.isArray(rows) &&
      typeof savedAt === "number" &&
      Date.now() - savedAt <= MAX_AGE_MS
    ) {
      return rows
    }
  } catch {
    // Not a list of ours.
  }
  localStorage.removeItem(key)
  return null
}

// ── Pages ───────────────────────────────────────────────────────────────────

/** This page, new on every load. */
let pageId: string | null = null

const PAGES_CHANNEL = "codeg:queue-pages"
/** How long a page that goes on has to say so, and one that is on its way out
 *  to be gone. */
const MOMENT_MS = 1000

/** `ask`: is this page still there? `here`: it is. */
type PageMessage = { ask?: string; here?: string }

function webLocks(): LockManager | null {
  return typeof navigator !== "undefined" && "locks" in navigator
    ? navigator.locks
    : null
}

function pagesChannel(): BroadcastChannel | null {
  return typeof BroadcastChannel === "undefined"
    ? null
    : new BroadcastChannel(PAGES_CHANNEL)
}

function pageLock(page: string): string {
  return `codeg:queue-page:${page}`
}

function thisPage(): string {
  if (pageId !== null) return pageId
  const id = randomUUID()
  pageId = id
  void holdLock(id)
  answerFor(id)
  try {
    // Reading clears out the old ones.
    storedKeys(LIST_PREFIX).forEach(readList)
  } catch {
    // No storage here.
  }
  return id
}

/** Tells the other pages this one lives: the browser takes the lock back when
 *  the page goes, however it goes. */
async function holdLock(page: string): Promise<void> {
  try {
    await webLocks()?.request(pageLock(page), () => new Promise(() => {}))
  } catch {
    // Refused in this page: then it can't ask about the others either.
  }
}

/** The same where there are no Web Locks: a page opened over plain HTTP, as on
 *  the local network, has none. */
function answerFor(page: string): void {
  const channel = pagesChannel()
  if (!channel) return
  channel.onmessage = ({ data }: MessageEvent<PageMessage>) => {
    if (data.ask === page) {
      channel.postMessage({ here: page } satisfies PageMessage)
    }
  }
}

function answers(page: string): Promise<boolean> {
  const channel = pagesChannel()
  if (!channel) return Promise.resolve(false)
  return new Promise((resolve) => {
    const settle = (here: boolean) => {
      clearTimeout(timer)
      channel.close()
      resolve(here)
    }
    const timer = setTimeout(() => settle(false), MOMENT_MS)
    channel.onmessage = ({ data }: MessageEvent<PageMessage>) => {
      if (data.here === page) settle(true)
    }
    channel.postMessage({ ask: page } satisfies PageMessage)
  })
}

/** Runs `act` if `page` is gone. */
async function ifPageIsGone(page: string, act: () => void): Promise<void> {
  const locks = webLocks()
  if (locks) {
    const waiting = new AbortController()
    const timer = setTimeout(() => waiting.abort(), MOMENT_MS)
    try {
      // The page this one was reloaded from may still be going: hence a wait.
      await locks.request(pageLock(page), { signal: waiting.signal }, act)
      return
    } catch {
      // It goes on. Otherwise this page is refused its locks.
      if (waiting.signal.aborted) return
    } finally {
      clearTimeout(timer)
    }
  }
  if (!(await answers(page))) act()
}

// ── Lists ───────────────────────────────────────────────────────────────────

/** `row` without the data it carries itself: its text and the files it names
 *  stay. An uploaded picture is such a file, its data only the preview. */
function withoutInlineData(row: UnsentPrompt): UnsentPrompt {
  const blocks = stripUploadedImagePayloads(
    row.draft.blocks,
    !isDesktop() || getActiveRemoteConnectionId() !== null
  )
  const kept = blocks.filter((block) => !hasInlineData(block))
  return {
    ...row,
    draft: { ...row.draft, blocks: kept },
    ...(kept.length < blocks.length ? { attachmentsLost: true } : {}),
  }
}

function hasInlineData(block: PromptInputBlock): boolean {
  if (block.type === "image") return block.data.length > 0
  return block.type === "resource" && Boolean(block.blob)
}

function writeList(key: string, json: string): boolean {
  try {
    localStorage.setItem(key, json)
    return true
  } catch {
    return false
  }
}

function listJson(rows: readonly UnsentPrompt[]): string {
  return JSON.stringify({ savedAt: Date.now(), rows })
}

/** Stores what waits for `owner` in this page, in place of what was stored
 *  before. False when it didn't all fit. */
export function saveWaitingPrompts(
  owner: PromptOwner,
  rows: readonly UnsentPrompt[]
): boolean {
  // Nothing was ever stored.
  if (rows.length === 0 && pageId === null) return true
  try {
    const key = listKey(owner, thisPage())
    if (rows.length === 0) {
      localStorage.removeItem(key)
      return true
    }
    const json = listJson(rows)
    if (json.length <= MAX_CHARS_WITH_PICTURES && writeList(key, json)) {
      return true
    }
    // The old list goes first: it takes up room, and may hold a message that
    // is on its way by now.
    const before = readList(key) ?? []
    localStorage.removeItem(key)
    if (!writeList(key, listJson(rows.map(withoutInlineData)))) {
      // No room for the new ones: those that were stored stay stored.
      const waiting = new Set(rows.map((row) => row.opId))
      const kept = before.filter((row) => waiting.has(row.opId))
      if (kept.length > 0) writeList(key, listJson(kept))
    }
  } catch {
    // No storage here.
  }
  return false
}

/**
 * Hands over what pages that are gone left for `owner`. `take` adds the rows
 * to this page's and stores them (true: all of it) before the old list is
 * removed, so a crash in between shows a message twice and loses none; it may
 * be given the same rows again.
 */
export async function takeLeftPrompts(
  owner: PromptOwner,
  take: (rows: UnsentPrompt[]) => boolean
): Promise<void> {
  try {
    const own = listKey(owner, thisPage())
    const prefix = listKey(owner, "")
    await Promise.all(
      storedKeys(prefix)
        .filter((key) => key !== own)
        .map((key) =>
          ifPageIsGone(key.slice(prefix.length), () => {
            const rows = readList(key)
            if (!rows) return
            const stored = take(rows)
            localStorage.removeItem(key)
            // Two copies may have been too much; now there is room.
            if (!stored) take(rows)
          })
        )
    )
  } catch {
    // No storage here.
  }
}

/** Drops what any page stored for `owner`: its conversation was deleted. */
export function forgetWaitingPrompts(owner: PromptOwner): void {
  try {
    for (const key of storedKeys(listKey(owner, ""))) {
      localStorage.removeItem(key)
    }
  } catch {
    // No storage here.
  }
}
