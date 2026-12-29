import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { DecorArt, DecorWelcome } from "./types"
import {
  boxLedge,
  inkLedge,
  land,
  placeFigure,
  runsOf,
  settle,
  startWelcomeStage,
  welcomeScale,
  WELCOME_LEAVE_MS,
} from "./welcome"

const box = (left: number, top: number, right: number, bottom: number) => ({
  left,
  top,
  right,
  bottom,
})

describe("welcomeScale", () => {
  it("follows the shorter side, within bounds", () => {
    expect(welcomeScale(1160, 800)).toBe(1)
    expect(welcomeScale(1160, 600)).toBe(0.75)
    expect(welcomeScale(300, 800)).toBe(0.5)
    expect(welcomeScale(5000, 4000)).toBe(1.4)
  })
})

describe("placeFigure", () => {
  const page = { width: 1160, ground: 760 }
  const input = box(210, 340, 950, 460)

  it("stands at its place, on the ground, where that is free", () => {
    const at = placeFigure([240, 280], 86, 1, page, [input])!
    expect(at.top + 280 * at.scale).toBeCloseTo(760)
    expect(at.left).toBeGreaterThan(700)
    expect(at.left + 240 * at.scale).toBeLessThanOrEqual(1160)
  })

  it("touches nothing that is taken, and gets smaller for it", () => {
    const tall = box(210, 100, 950, 700)
    const at = placeFigure([240, 280], 86, 1, page, [tall])!
    expect(at.left).toBeGreaterThanOrEqual(950)
    expect(at.scale).toBeLessThan(1)
  })

  it("stays away where there is no room", () => {
    const all = box(20, 100, 1140, 740)
    expect(placeFigure([240, 280], 86, 1, page, [all])).toBeNull()
    expect(
      placeFigure([240, 280], 86, 0.5, { width: 90, ground: 700 }, [])
    ).toBeNull()
  })
})

describe("what lies somewhere", () => {
  it("gets thicker where something lands, up to its most", () => {
    const ledge = boxLedge("input", box(100, 50, 500, 150), 20, 12)
    expect(Math.max(...ledge.height)).toBe(0)
    land(ledge, 300, 2, 20)
    const middle = Math.round((300 - ledge.left) / ledge.step)
    expect(ledge.height[middle]).toBeCloseTo(2, 0)
    expect(ledge.height[middle - 20]).toBe(0)
    for (let i = 0; i < 100; i++) land(ledge, 300, 2, 20)
    expect(ledge.height[middle]).toBe(ledge.most[middle])
    expect(Math.max(...ledge.most)).toBeLessThanOrEqual(12)
  })

  it("is all there in the end", () => {
    const ledge = boxLedge("input", box(100, 50, 500, 150), 20, 12)
    expect(settle(ledge, 0.5)).toBe(true)
    expect(settle(ledge, 1)).toBe(false)
    expect([...ledge.height]).toEqual([...ledge.most])
  })

  it("lies on the strokes of the letters and not between them", () => {
    // Two strokes: 10–40 at 8, 60–62 at 20 (too short for much).
    const ledge = inkLedge(
      "title",
      { left: 200, top: 100, width: 100, height: 40 },
      1,
      (x, y) => (x >= 10 && x < 40 && y >= 8) || (x >= 60 && x < 63 && y >= 20),
      6
    )
    const runs = runsOf(ledge)
    expect(runs).toHaveLength(2)
    expect(ledge.top[20]).toBe(108)
    expect(ledge.most[50]).toBe(0)
    const most = ([first, last]: [number, number]) =>
      Math.max(...ledge.most.slice(first, last + 1))
    expect(most(runs[0])).toBeGreaterThan(most(runs[1]))
    expect(most(runs[0])).toBeLessThanOrEqual(6)
  })
})

describe("startWelcomeStage", () => {
  const dot: DecorArt = { box: [8, 8], shapes: [{ d: "M0 0H8V8Z" }] }
  const welcome: DecorWelcome = {
    pile: {
      color: "#fff",
      shade: "#abc",
      ground: [40, 80],
      ledge: 12,
      text: 5,
      seconds: 20,
    },
    particles: [
      {
        art: ["dot"],
        count: 20,
        size: [2, 8],
        speed: [10, 40],
        opacity: [0.2, 1],
      },
    ],
    figure: {
      size: [100, 100],
      at: 80,
      parts: [
        { art: "dot", box: [0, 0, 50, 50] },
        { art: "dot", box: [50, 0, 50, 50], after: 5, follow: 2 },
      ],
    },
  }
  let frames: FrameRequestCallback[]
  let reduced: boolean
  let now: number
  let running: ReturnType<typeof startWelcomeStage> | null = null

  beforeEach(() => {
    vi.useFakeTimers()
    frames = []
    reduced = false
    now = performance.now()
    const context = new Proxy({} as Record<string, unknown>, {
      get: (target, key: string) =>
        key === "createLinearGradient"
          ? () => ({ addColorStop() {} })
          : (target[key] ?? (() => {})),
      set: (target, key: string, value) => {
        target[key] = value
        return true
      },
    })
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(
      context as never
    )
    vi.stubGlobal("Path2D", class {})
    vi.stubGlobal("matchMedia", () => ({
      matches: reduced,
      addEventListener() {},
      removeEventListener() {},
    }))
    vi.stubGlobal("requestAnimationFrame", (run: FrameRequestCallback) =>
      frames.push(run)
    )
    vi.stubGlobal("cancelAnimationFrame", (id: number) => {
      if (id) frames[id - 1] = () => {}
    })
  })
  afterEach(() => {
    running?.stop()
    // Nothing on these pages goes wrong.
    expect(failed).not.toHaveBeenCalled()
    running = null
    document.body.innerHTML = ""
    vi.useRealTimers()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  })

  const failed = vi.fn()

  it("hands on what goes wrong painting it", () => {
    const wrong = new Error("no such color")
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(
      () => {
        throw wrong
      }
    )
    expect(() => start()).toThrow(wrong)
    const context = new Proxy({} as Record<string, unknown>, {
      get: (target, key: string) => {
        if (key === "createLinearGradient") throw wrong
        return target[key] ?? (() => {})
      },
    })
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(
      context as never
    )
    expect(() => start()).not.toThrow()
    expect(failed).toHaveBeenCalledWith(wrong)
    failed.mockReset()
  })

  function start(since = 0) {
    document.body.innerHTML =
      '<div><div id="root"><canvas></canvas><canvas></canvas><div id="figure">' +
      '<div data-welcome-part="0"></div><div data-welcome-part="1"></div></div></div></div>'
    const root = document.querySelector<HTMLElement>("#root")!
    root.getBoundingClientRect = () => new DOMRect(0, 0, 1160, 800)
    const [piles, flakes] = document.querySelectorAll("canvas")
    running = startWelcomeStage(
      { root, piles, flakes, figure: document.querySelector("#figure") },
      welcome,
      { dot },
      { moving: true, failed },
      since
    )
    return { stage: running, piles, flakes }
  }
  /** Runs the frames of so many seconds. */
  function pass(seconds: number) {
    for (let i = 0; i < seconds * 25; i++) {
      now += 40
      const due = frames
      frames = []
      for (const run of due) run(now)
    }
  }
  const shown = () =>
    [...document.querySelectorAll("[data-welcome-part]")].map((part) =>
      part.hasAttribute("data-shown")
    )

  it("puts the figure together one after the other", () => {
    const { stage } = start()
    pass(1)
    expect(shown()).toEqual([true, false])
    pass(5)
    expect(shown()).toEqual([true, true])
    expect(stage.clock).toBeCloseTo(6, 0)
  })

  it("goes on from where it was", () => {
    start(12)
    pass(0.1)
    expect(shown()).toEqual([true, true])
  })

  it("stands still while the page is out of sight", () => {
    const { stage } = start()
    pass(1)
    stage.setRunning(false)
    const { clock } = stage
    pass(3)
    expect(stage.clock).toBe(clock)
    stage.setRunning(true)
    pass(1)
    expect(stage.clock).toBeGreaterThan(clock)
  })

  it("shows the end and asks for no frames where less motion is wanted", () => {
    reduced = true
    const { stage } = start()
    expect(shown()).toEqual([true, true])
    pass(2)
    expect(stage.clock).toBe(0)
    expect(frames).toHaveLength(0)
  })

  it("keeps the landscape and the ground away from the message input", () => {
    document.body.innerHTML =
      '<div><div id="root"><div id="land"></div><canvas></canvas><canvas></canvas></div><div data-bottom-dock=""></div></div>'
    const root = document.querySelector<HTMLElement>("#root")!
    root.getBoundingClientRect = () => new DOMRect(0, 0, 1160, 800)
    const dock = document.querySelector<HTMLElement>("[data-bottom-dock]")!
    dock.getBoundingClientRect = () => new DOMRect(200, 300, 760, 120)
    const land = document.querySelector<HTMLElement>("#land")!
    const mask = vi.spyOn(land.style, "setProperty")
    const [piles, flakes] = document.querySelectorAll("canvas")
    running = startWelcomeStage(
      { root, land, piles, flakes, figure: null },
      welcome,
      { dot },
      { moving: true, failed }
    )
    expect(mask).toHaveBeenCalledWith(
      "-webkit-mask-image",
      expect.stringMatching(
        /#0000 200px, #0000 960px.*#0000 300px, #0000 420px/
      )
    )
  })

  it("is gone soon after the conversation starts", () => {
    const { stage } = start()
    pass(1)
    const done = vi.fn()
    stage.leave(done)
    expect(done).not.toHaveBeenCalled()
    vi.advanceTimersByTime(WELCOME_LEAVE_MS)
    expect(done).toHaveBeenCalledOnce()
  })

  it("lies on the new input when the conversation didn't start after all", () => {
    document.body.innerHTML =
      '<div><div id="root"><canvas></canvas><canvas></canvas></div><div data-bottom-dock="" id="old"></div></div>'
    const root = document.querySelector<HTMLElement>("#root")!
    root.getBoundingClientRect = () => new DOMRect(0, 0, 1160, 800)
    const watched = new Set<Element>()
    vi.stubGlobal(
      "ResizeObserver",
      class {
        observe = (element: Element) => watched.add(element)
        disconnect = () => watched.clear()
      }
    )
    const [piles, flakes] = document.querySelectorAll("canvas")
    running = startWelcomeStage(
      { root, piles, flakes, figure: null },
      welcome,
      { dot },
      { moving: true, failed }
    )
    const old = document.querySelector("#old")!
    expect(watched).toContain(old)
    pass(1)
    const done = vi.fn()
    running.leave(done)
    const dock = document.createElement("div")
    dock.dataset.bottomDock = ""
    old.replaceWith(dock)
    running.comeBack()
    expect(watched).toContain(dock)
    expect(watched).not.toContain(old)
    vi.advanceTimersByTime(WELCOME_LEAVE_MS * 2)
    expect(done).not.toHaveBeenCalled()
  })

  it("gives everything back", () => {
    const { stage, piles, flakes } = start()
    const off = vi.spyOn(window, "removeEventListener")
    stage.stop()
    expect([piles.width, flakes.width]).toEqual([0, 0])
    expect(off.mock.calls.map(([type]) => type)).toContain("pointermove")
    const { clock } = stage
    pass(1)
    expect(stage.clock).toBe(clock)
  })
})
