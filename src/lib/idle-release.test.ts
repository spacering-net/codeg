import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  CONNECTION_IDLE_RELEASE_DEFAULT_MINUTES,
  CONNECTION_IDLE_RELEASE_MAX_WARM_INACTIVE,
  CONNECTION_IDLE_RELEASE_STORAGE_KEY,
} from "@/lib/constants"
import {
  IDLE_RELEASE_CHANGED_EVENT,
  isKnownIdleReleaseMinutes,
  pickOverCapWarm,
  readIdleReleaseMinutes,
  writeIdleReleaseMinutes,
} from "@/lib/idle-release"

/**
 * Node 22+ defines a `localStorage` getter on the global object that returns
 * `undefined` unless the process was started with `--localstorage-file`, and
 * under vitest's jsdom environment that getter hides jsdom's own storage. So
 * these tests install the storage they want instead of assuming one.
 */
function installStorage(store: Storage | undefined) {
  Object.defineProperty(window, "localStorage", {
    value: store,
    configurable: true,
    writable: true,
  })
}

function memoryStorage(): Storage {
  const data = new Map<string, string>()
  return {
    get length() {
      return data.size
    },
    clear: () => data.clear(),
    getItem: (key: string) => data.get(key) ?? null,
    key: (index: number) => Array.from(data.keys())[index] ?? null,
    removeItem: (key: string) => void data.delete(key),
    setItem: (key: string, value: string) => void data.set(key, value),
  } as Storage
}

function throwingStorage(): Storage {
  const fail = () => {
    throw new Error("denied")
  }
  return {
    length: 0,
    clear: fail,
    getItem: fail,
    key: () => null,
    removeItem: fail,
    setItem: fail,
  } as unknown as Storage
}

describe("idle agent release", () => {
  beforeEach(() => {
    installStorage(memoryStorage())
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it("defaults to releasing a background tab, not to keeping it warm forever", () => {
    expect(readIdleReleaseMinutes()).toBe(CONNECTION_IDLE_RELEASE_DEFAULT_MINUTES)
    expect(CONNECTION_IDLE_RELEASE_DEFAULT_MINUTES).toBeGreaterThan(0)
  })

  it("honours an explicit off", () => {
    window.localStorage.setItem(CONNECTION_IDLE_RELEASE_STORAGE_KEY, "0")
    expect(readIdleReleaseMinutes()).toBe(0)
  })

  it("falls back to the default for a value it cannot use", () => {
    for (const raw of ["soon", "-5", ""]) {
      window.localStorage.setItem(CONNECTION_IDLE_RELEASE_STORAGE_KEY, raw)
      expect(readIdleReleaseMinutes()).toBe(CONNECTION_IDLE_RELEASE_DEFAULT_MINUTES)
    }
  })

  it("writes the value, clamps nonsense to off and notifies listeners", () => {
    const listener = vi.fn()
    window.addEventListener(IDLE_RELEASE_CHANGED_EVENT, listener)

    writeIdleReleaseMinutes(10)
    expect(window.localStorage.getItem(CONNECTION_IDLE_RELEASE_STORAGE_KEY)).toBe("10")
    expect(readIdleReleaseMinutes()).toBe(10)

    writeIdleReleaseMinutes(-1)
    expect(window.localStorage.getItem(CONNECTION_IDLE_RELEASE_STORAGE_KEY)).toBe("0")
    expect(readIdleReleaseMinutes()).toBe(0)
    expect(listener).toHaveBeenCalledTimes(2)

    window.removeEventListener(IDLE_RELEASE_CHANGED_EVENT, listener)
  })

  it("still holds the value when storage throws", () => {
    installStorage(throwingStorage())
    writeIdleReleaseMinutes(60)
    expect(readIdleReleaseMinutes()).toBe(60)
  })

  it("still holds the value when there is no storage at all", () => {
    installStorage(undefined)
    writeIdleReleaseMinutes(120)
    expect(readIdleReleaseMinutes()).toBe(120)
  })

  it("only offers values the picker can show", () => {
    expect(isKnownIdleReleaseMinutes(CONNECTION_IDLE_RELEASE_DEFAULT_MINUTES)).toBe(true)
    expect(isKnownIdleReleaseMinutes(0)).toBe(true)
    expect(isKnownIdleReleaseMinutes(7)).toBe(false)
  })
})

describe("the cap on warm background tabs", () => {
  it("leaves every tab alone while the count is within the cap", () => {
    expect(pickOverCapWarm([], 3)).toEqual([])
    expect(
      pickOverCapWarm(
        [
          { key: "a", lastActive: 3 },
          { key: "b", lastActive: 2 },
          { key: "c", lastActive: 1 },
        ],
        3,
      ),
    ).toEqual([])
  })

  it("gives up the least recently active tabs first", () => {
    const warm = [
      { key: "newest", lastActive: 500 },
      { key: "oldest", lastActive: 100 },
      { key: "middle", lastActive: 300 },
      { key: "older", lastActive: 200 },
    ]
    expect(pickOverCapWarm(warm, 2)).toEqual(["older", "oldest"])
  })

  it("keeps the given order between equal timestamps", () => {
    const warm = [
      { key: "first", lastActive: 5 },
      { key: "second", lastActive: 5 },
      { key: "third", lastActive: 5 },
    ]
    expect(pickOverCapWarm(warm, 1)).toEqual(["second", "third"])
  })

  it("reads a missing cap as no cap, not as release everything", () => {
    const warm = [{ key: "a", lastActive: 1 }]
    expect(pickOverCapWarm(warm, 0)).toEqual([])
    expect(pickOverCapWarm(warm, -2)).toEqual([])
    expect(pickOverCapWarm(warm, Number.NaN)).toEqual([])
  })

  it("ships a cap that bounds the peak without starving the user", () => {
    expect(CONNECTION_IDLE_RELEASE_MAX_WARM_INACTIVE).toBeGreaterThan(0)
    expect(CONNECTION_IDLE_RELEASE_MAX_WARM_INACTIVE).toBeLessThanOrEqual(6)
  })
})
