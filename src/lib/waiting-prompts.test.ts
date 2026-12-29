import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { QueuedMessage } from "@/hooks/use-message-queue"
import type { PromptInputBlock } from "@/lib/types"
import {
  isOnRecord,
  sentBefore,
  type UnsentPrompt,
} from "@/lib/waiting-prompts"

const backend = vi.hoisted(() => ({
  remote: null as number | null,
  address: "https://codeg.example",
  desktop: true,
}))
vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  getActiveRemoteConnectionId: () => backend.remote,
  getServerBaseUrl: () => backend.address,
  isDesktop: () => backend.desktop,
}))

type Store = typeof import("@/stores/unsent-prompts-store")

/** `navigator.locks` as every page of the browser sees it: the locks held,
 *  and what to call when one is given back. */
let held: Map<string, (() => void)[]>

function release(name: string): void {
  const waiting = held.get(name) ?? []
  held.delete(name)
  waiting.forEach((next) => next())
}

function installLocks(): void {
  held = new Map()
  const request = async (name: string, ...rest: unknown[]) => {
    const act = rest[rest.length - 1] as (lock: unknown) => unknown
    const options = (rest.length > 1 ? rest[0] : {}) as LockOptions
    // Granted later, as by the browser.
    await Promise.resolve()
    let line = held.get(name)
    while (line) {
      const waiting = line
      await new Promise<void>((resolve, reject) => {
        waiting.push(resolve)
        options.signal?.addEventListener("abort", () =>
          reject(new DOMException("aborted", "AbortError"))
        )
      })
      line = held.get(name)
    }
    held.set(name, [])
    try {
      return await act({ name })
    } finally {
      release(name)
    }
  }
  Object.defineProperty(navigator, "locks", {
    value: { request },
    configurable: true,
  })
}

/** `BroadcastChannel` between the pages that are open. */
const channels = new Set<Channel>()
class Channel {
  onmessage: ((event: { data: unknown }) => void) | null = null
  constructor() {
    channels.add(this)
  }
  postMessage(data: unknown): void {
    for (const other of channels) {
      if (other === this) continue
      queueMicrotask(() => {
        if (channels.has(other)) other.onmessage?.({ data })
      })
    }
  }
  close(): void {
    channels.delete(this)
  }
}

type Page = Store & { close: () => void }

/** Another window: the same storage, its own copy of the modules. A view of a
 *  conversation is open in it, so it has asked for left messages once. */
async function openPage(): Promise<Page> {
  const locksBefore = new Set(held.keys())
  const channelsBefore = new Set(channels)
  vi.resetModules()
  const store = await import("@/stores/unsent-prompts-store")
  await store.adoptLeftPrompts(1)
  const locks = [...held.keys()].filter((name) => !locksBefore.has(name))
  const own = [...channels].filter((channel) => !channelsBefore.has(channel))
  return {
    ...store,
    // The browser takes a page's locks back however the page goes.
    close: () => {
      locks.forEach(release)
      own.forEach((channel) => channel.close())
    },
  }
}

/** Adopts what is left for conversation 5, and doesn't wait for real until it
 *  is clear that a page goes on. */
async function adopt(page: Page): Promise<void> {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] })
  const adopting = page.adoptLeftPrompts(5)
  await vi.advanceTimersByTimeAsync(1000)
  vi.useRealTimers()
  await adopting
}

function queuedMessage(
  id: string,
  blocks: PromptInputBlock[] = [{ type: "text", text: id }]
): QueuedMessage {
  return { id, draft: { blocks, displayText: id }, modeId: null }
}

function listed(page: Store, owner: Parameters<Store["selectUnsent"]>[1] = 5) {
  return page.selectUnsent(page.useUnsentPromptsStore.getState(), owner)
}

const ids = (page: Store) => listed(page).map((prompt) => prompt.opId)

function storedKeys(): string[] {
  return Object.keys(localStorage).filter((key) =>
    key.startsWith("codeg:queue:")
  )
}

const PICTURE = {
  type: "image" as const,
  data: "x".repeat(4000),
  mime_type: "image/png",
}

/** A storage with room for `chars` in one value. */
function limitStorage(chars: number): void {
  const setItem = Storage.prototype.setItem
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
    this: Storage,
    key: string,
    value: string
  ) {
    if (value.length > chars) {
      throw new DOMException("full", "QuotaExceededError")
    }
    setItem.call(this, key, value)
  })
}

beforeEach(() => {
  localStorage.clear()
  channels.clear()
  vi.stubGlobal("BroadcastChannel", Channel)
  backend.remote = null
  backend.address = "https://codeg.example"
  backend.desktop = true
  installLocks()
})

afterEach(() => {
  vi.useRealTimers()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  Reflect.deleteProperty(navigator, "locks")
})

describe("what a page that is gone left", () => {
  it("restored_rows_never_autosend", async () => {
    const first = await openPage()
    first.setQueuedPrompts(5, [queuedMessage("a"), queuedMessage("b")])
    first.close()

    const second = await openPage()
    await second.adoptLeftPrompts(5)

    expect(ids(second)).toEqual(["a", "b"])
    expect(listed(second)[0]).toMatchObject({
      draft: { displayText: "a" },
      delivery: "not_sent",
    })
    // The queue is what goes out by itself.
    const state = second.useUnsentPromptsStore.getState()
    expect(second.selectQueued(state, 5)).toEqual([])
  })

  it("live_window_rows_are_not_adopted", async () => {
    const first = await openPage()
    first.setQueuedPrompts(5, [queuedMessage("a")])

    const second = await openPage()
    await adopt(second)
    expect(ids(second)).toEqual([])

    first.close()
    await second.adoptLeftPrompts(5)
    expect(ids(second)).toEqual(["a"])
  })

  it("is waited for when the page is still going as its reload opens", async () => {
    const first = await openPage()
    first.setQueuedPrompts(5, [queuedMessage("a")])

    const reloaded = await openPage()
    const adopting = reloaded.adoptLeftPrompts(5)
    expect(ids(reloaded)).toEqual([])
    first.close()
    await adopting
    expect(ids(reloaded)).toEqual(["a"])
  })

  it("two_windows_adopt_once", async () => {
    const first = await openPage()
    first.setQueuedPrompts(5, [queuedMessage("a")])
    first.close()

    const second = await openPage()
    const third = await openPage()
    await Promise.all([second.adoptLeftPrompts(5), third.adoptLeftPrompts(5)])

    expect([...ids(second), ...ids(third)]).toEqual(["a"])
    expect(storedKeys()).toHaveLength(1)
  })

  it("is listed once after a crash while it was taken over", async () => {
    const first = await openPage()
    first.setQueuedPrompts(5, [queuedMessage("a")])
    first.close()
    // The second page stores the message and goes before the old list does.
    const second = await openPage()
    const removeItem = vi
      .spyOn(Storage.prototype, "removeItem")
      .mockImplementation(() => {})
    await second.adoptLeftPrompts(5)
    removeItem.mockRestore()
    second.close()
    expect(storedKeys()).toHaveLength(2)

    const third = await openPage()
    await third.adoptLeftPrompts(5)
    expect(ids(third)).toEqual(["a"])
    expect(storedKeys()).toHaveLength(1)
  })

  it("rows_are_scoped_to_the_backend", async () => {
    backend.remote = 3
    const remote = await openPage()
    remote.setQueuedPrompts(5, [queuedMessage("a")])
    remote.close()

    backend.remote = null
    const local = await openPage()
    await local.adoptLeftPrompts(5)
    expect(ids(local)).toEqual([])

    backend.remote = 3
    // The saved connection points at another server by now.
    backend.address = "https://other.example"
    const moved = await openPage()
    await moved.adoptLeftPrompts(5)
    expect(ids(moved)).toEqual([])

    backend.address = "https://codeg.example"
    const again = await openPage()
    await again.adoptLeftPrompts(5)
    expect(ids(again)).toEqual(["a"])
  })

  it("is dropped after a month", async () => {
    vi.useFakeTimers({ toFake: ["Date"] })
    vi.setSystemTime(new Date("2026-11-01T00:00:00Z"))
    const first = await openPage()
    first.setQueuedPrompts(5, [queuedMessage("a")])
    first.close()

    vi.setSystemTime(new Date("2026-12-02T00:00:00Z"))
    const second = await openPage()
    await second.adoptLeftPrompts(5)
    expect(ids(second)).toEqual([])
    expect(storedKeys()).toEqual([])
  })

  it("goes with its deleted conversation", async () => {
    const first = await openPage()
    first.setQueuedPrompts(5, [queuedMessage("a")])
    first.setQueuedPrompts(55, [queuedMessage("other")])
    first.close()

    const second = await openPage()
    second.forgetPrompts(5)
    await second.adoptLeftPrompts(5)
    await second.adoptLeftPrompts(55)
    expect(ids(second)).toEqual([])
    expect(listed(second, 55)).toHaveLength(1)
  })
})

describe("a message that was on its way as its page went", () => {
  const DAY = 24 * 60 * 60 * 1000
  const onItsWay = (sentAt: number) => ({
    opId: "a",
    draft: queuedMessage("a").draft,
    modeId: null,
    sentAt,
    afterTurn: null,
  })

  it("is to be asked about, and is never sent by itself", async () => {
    const sentAt = Date.now() - 1000
    const first = await openPage()
    first.noteSentPrompt(5, onItsWay(sentAt))
    first.close()

    const second = await openPage()
    await second.adoptLeftPrompts(5)
    expect(listed(second)).toMatchObject([
      { opId: "a", delivery: "unconfirmed", sentAt, asking: true },
    ])
    const state = second.useUnsentPromptsStore.getState()
    expect(second.selectQueued(state, 5)).toEqual([])
    expect(second.selectSent(state, 5)).toEqual([])
    second.close()

    // The next page asks for itself.
    const third = await openPage()
    await third.adoptLeftPrompts(5)
    expect(listed(third)).toMatchObject([{ opId: "a", sentAt, asking: true }])
  })

  it("belongs to its window as long as that one lives", async () => {
    const first = await openPage()
    first.noteSentPrompt(5, onItsWay(Date.now()))
    const second = await openPage()
    await adopt(second)
    expect(ids(second)).toEqual([])
  })

  it("can't be asked about once the record of it is gone", async () => {
    vi.useFakeTimers({ toFake: ["Date"] })
    const sentAt = Date.now()
    const first = await openPage()
    first.noteSentPrompt(5, onItsWay(sentAt))
    // Another message saves the list again.
    vi.setSystemTime(sentAt + 29 * DAY)
    first.setQueuedPrompts(5, [queuedMessage("b")])
    first.close()

    vi.setSystemTime(sentAt + 31 * DAY)
    const second = await openPage()
    await second.adoptLeftPrompts(5)
    expect(ids(second)).toEqual(["a", "b"])
    expect(listed(second)[0].asking).toBeUndefined()
    expect(isOnRecord(listed(second)[0])).toBe(false)
  })

  it("goes again under its id, unless nobody can say what became of it", () => {
    const sentAt = Date.now()
    const prompt: UnsentPrompt = {
      opId: "a",
      draft: queuedMessage("a").draft,
      modeId: null,
      delivery: "not_sent",
      sentAt,
      reason: null,
    }
    expect(sentBefore(prompt)).toEqual({ opId: "a", sentAt })
    expect(sentBefore({ ...prompt, delivery: "unconfirmed" })).toEqual({
      opId: "a",
      sentAt,
    })
    expect(sentBefore({ ...prompt, delivery: "unknown" })).toBeUndefined()
    expect(sentBefore({ ...prompt, sentAt: undefined })).toBeUndefined()
    const old = sentAt - 31 * DAY
    expect(sentBefore({ ...prompt, sentAt: old })).toBeUndefined()
  })
})

describe("without Web Locks", () => {
  beforeEach(() => {
    Reflect.deleteProperty(navigator, "locks")
  })

  it("takes over only from a page that doesn't answer", async () => {
    const first = await openPage()
    first.setQueuedPrompts(5, [queuedMessage("a")])

    // A duplicated tab, say.
    const second = await openPage()
    await adopt(second)
    expect(ids(second)).toEqual([])

    // Crashed: nothing was heard of its end.
    first.close()
    await adopt(second)
    expect(ids(second)).toEqual(["a"])
  })

  it("two_windows_adopt_once", async () => {
    const first = await openPage()
    first.setQueuedPrompts(5, [queuedMessage("a")])
    first.close()

    const second = await openPage()
    const third = await openPage()
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] })
    const adopting = [second.adoptLeftPrompts(5), third.adoptLeftPrompts(5)]
    await vi.advanceTimersByTimeAsync(1000)
    await Promise.all(adopting)
    expect([...ids(second), ...ids(third)]).toEqual(["a"])
  })
})

describe("what is stored", () => {
  it("holds a message only until it is sent or dropped", async () => {
    const page = await openPage()
    page.setQueuedPrompts(5, [queuedMessage("a")])
    expect(storedKeys()).toHaveLength(1)
    page.setQueuedPrompts(5, [])
    expect(storedKeys()).toEqual([])

    page.setQueuedPrompts(5, [queuedMessage("b")])
    page.setQueueAside(5)
    expect(ids(page)).toEqual(["b"])
    page.removeUnsentPrompt(5, "b")
    expect(storedKeys()).toEqual([])
  })

  it("follows a draft into its conversation", async () => {
    const first = await openPage()
    first.setQueuedPrompts("draft:new-1", [queuedMessage("a")])
    first.moveWaitingPrompts("draft:new-1", 5)
    expect(storedKeys()).toHaveLength(1)
    first.close()

    const second = await openPage()
    await second.adoptLeftPrompts(5)
    expect(ids(second)).toEqual(["a"])
  })

  it("quota_keeps_the_text", async () => {
    limitStorage(2000)
    const first = await openPage()
    first.setQueuedPrompts(5, [
      queuedMessage("a", [{ type: "text", text: "look at this" }, PICTURE]),
      queuedMessage("b"),
    ])
    first.close()

    const second = await openPage()
    await second.adoptLeftPrompts(5)
    expect(ids(second)).toEqual(["a", "b"])
    expect(listed(second)[0]).toMatchObject({
      draft: { blocks: [{ type: "text", text: "look at this" }] },
      attachmentsLost: true,
    })
    expect(listed(second)[1].attachmentsLost).toBeUndefined()
  })

  it("keeps what was stored when there is no room for more", async () => {
    const first = await openPage()
    first.setQueuedPrompts(5, [queuedMessage("sent"), queuedMessage("a")])
    limitStorage(2000)
    const long = { type: "text" as const, text: "x".repeat(4000) }
    first.setQueuedPrompts(5, [queuedMessage("a"), queuedMessage("b", [long])])
    first.close()

    const second = await openPage()
    await second.adoptLeftPrompts(5)
    expect(ids(second)).toEqual(["a"])
  })

  it("keeps an attachment that has room, or that is a file by name", async () => {
    const first = await openPage()
    first.setQueuedPrompts(5, [queuedMessage("a", [PICTURE])])
    first.close()
    const second = await openPage()
    await second.adoptLeftPrompts(5)
    expect(listed(second)[0].draft.blocks).toEqual([PICTURE])
    second.close()

    // In a browser a picture was uploaded: the backend reads it by its name.
    localStorage.clear()
    backend.desktop = false
    limitStorage(2000)
    const uploaded = { ...PICTURE, uri: "file:///data/uploads/p.png" }
    const third = await openPage()
    third.setQueuedPrompts(5, [queuedMessage("a", [uploaded])])
    third.close()
    const fourth = await openPage()
    await fourth.adoptLeftPrompts(5)
    expect(listed(fourth)[0].draft.blocks).toEqual([{ ...uploaded, data: "" }])
    expect(listed(fourth)[0].attachmentsLost).toBeUndefined()
  })

  it("is nothing when there is no storage: the queue goes on", async () => {
    limitStorage(0)
    const page = await openPage()
    page.setQueuedPrompts(5, [queuedMessage("a")])
    expect(storedKeys()).toEqual([])
    const state = page.useUnsentPromptsStore.getState()
    expect(page.selectQueued(state, 5)).toHaveLength(1)
  })
})
