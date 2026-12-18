import "@testing-library/jest-dom/vitest"
import { beforeEach } from "vitest"

import { resetDisclosureStore } from "@/components/message/activity/disclosure-store"

// The activity timeline remembers which rows were opened in a module-level
// store keyed by step (tool call) id, so it outlives a test's render: without
// a reset, a row one test opened mounts already open in the next test that
// reuses the id, and that test's click closes it instead.
beforeEach(() => {
  resetDisclosureStore()
})

// jsdom doesn't implement a few layout APIs that ProseMirror's EditorView
// touches on mount (used by Tiptap-based editors such as the message composer).
// Polyfill them as no-ops so headless/component editor tests can construct a
// view. Only defined when missing, so real browsers/environments are untouched.
if (typeof document !== "undefined" && !document.elementFromPoint) {
  document.elementFromPoint = () => null
}
if (typeof Element !== "undefined") {
  // jsdom doesn't implement scrollIntoView; the composer's suggestion popup
  // calls it to keep the active row visible.
  Element.prototype.scrollIntoView ??= () => {}
  // jsdom doesn't implement Pointer Capture; Radix menus/popovers touch these
  // during the pointer interactions @testing-library/user-event drives.
  Element.prototype.hasPointerCapture ??= () => false
  Element.prototype.setPointerCapture ??= () => {}
  Element.prototype.releasePointerCapture ??= () => {}
}
if (typeof globalThis !== "undefined" && !("ResizeObserver" in globalThis)) {
  // jsdom doesn't implement ResizeObserver; cmdk (the command palette used by
  // the branch/folder pickers) constructs one on mount. A no-op stub is enough
  // for headless rendering — layout callbacks never need to fire.
  ;(globalThis as { ResizeObserver?: unknown }).ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
}
if (typeof window !== "undefined" && !window.matchMedia) {
  // jsdom doesn't implement matchMedia, which `useMediaQuery` (and so
  // `useIsMobile`) subscribes to on mount. Nothing matches by default, so a
  // component tree renders at its desktop breakpoint; a test that needs the
  // other side stubs this itself.
  window.matchMedia = ((query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addEventListener: () => {},
    removeEventListener: () => {},
    addListener: () => {},
    removeListener: () => {},
    dispatchEvent: () => false,
  })) as unknown as typeof window.matchMedia
}
if (typeof Range !== "undefined") {
  Range.prototype.getClientRects ??= () =>
    ({
      length: 0,
      item: () => null,
      [Symbol.iterator]: function* () {},
    }) as unknown as DOMRectList
  Range.prototype.getBoundingClientRect ??= () =>
    ({
      top: 0,
      left: 0,
      right: 0,
      bottom: 0,
      width: 0,
      height: 0,
      x: 0,
      y: 0,
    }) as DOMRect
}
if (typeof window !== "undefined") {
  // Newer Node versions define `localStorage` on the global object themselves
  // (backed by `--localstorage-file`), and that accessor shadows the one jsdom
  // installs — it returns undefined when the flag is absent, so every suite
  // that saves a preference here (`settings:mention-panel:v1`, the composer
  // drafts, the stats range) silently read the defaults instead. Give the
  // tests a real in-memory Storage when, and only when, that happened.
  //
  // The methods go on `Storage.prototype`, not on the instance: suites that
  // pin a storage failure (`vi.spyOn(Storage.prototype, "setItem")` throwing
  // QuotaExceededError) only see a prototype method, so an own-property set
  // would silently swallow the write and fail the very tests about refusing
  // it. Backing each instance with its own map keeps `localStorage` and
  // `sessionStorage` separate.
  const backing = new WeakMap<object, Map<string, string>>()
  const items = (self: object) => {
    let map = backing.get(self)
    if (!map) {
      map = new Map()
      backing.set(self, map)
    }
    return map
  }
  const shared: Record<string, unknown> = {
    key(index: number) {
      return Array.from(items(this as unknown as object).keys())[index] ?? null
    },
    getItem(key: string) {
      return items(this as unknown as object).get(String(key)) ?? null
    },
    setItem(key: string, value: string) {
      items(this as unknown as object).set(String(key), String(value))
    },
    removeItem(key: string) {
      items(this as unknown as object).delete(String(key))
    },
    clear() {
      items(this as unknown as object).clear()
    },
  }
  for (const name of ["localStorage", "sessionStorage"] as const) {
    if (window[name]) continue
    try {
      for (const [key, value] of Object.entries(shared)) {
        Object.defineProperty(Storage.prototype, key, {
          value,
          configurable: true,
          writable: true,
        })
      }
      // `length` is a getter, not a value: the store walks `length` + `key(i)`
      // to read what is stored, so a frozen 0 would hide every entry.
      Object.defineProperty(Storage.prototype, "length", {
        get(this: object) {
          return items(this).size
        },
        configurable: true,
      })
      Object.defineProperty(window, name, {
        value: Object.create(Storage.prototype) as Storage,
        configurable: true,
        writable: true,
      })
    } catch {
      // A non-configurable accessor: leave it, the suite fails loudly.
    }
  }
}
