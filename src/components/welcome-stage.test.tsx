import { readFileSync } from "node:fs"
import path from "node:path"
import { act, render } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { DecorWelcome } from "@/lib/theme-decor"

const mocks = vi.hoisted(() => ({
  theme: null as unknown,
  failed: vi.fn(),
  run: { moving: true, failed: () => {} },
  stage: {
    clock: 7,
    setRunning: vi.fn(),
    leave: vi.fn(),
    comeBack: vi.fn(),
    stop: vi.fn(),
  },
  start: vi.fn(),
}))
vi.mock("@/hooks/use-appearance", () => ({
  useThemeWelcome: () => mocks.theme,
  useThemeDecorFailed: () => mocks.failed,
  useThemeDecorRun: () => mocks.run,
}))
vi.mock("@/lib/theme-decor", () => ({ startWelcomeStage: mocks.start }))

import { WelcomeStage } from "./welcome-stage"

const welcome: DecorWelcome = {
  sky: [],
  backdrop: [{ art: "hill", height: 100, bottom: -10 }],
  figure: {
    size: [100, 120],
    at: 80,
    parts: [{ art: "hill", box: [1, 2, 3, 4], marks: "hill", idle: "blink" }],
  },
}
const theme = { welcome, art: { hill: { box: [400, 100], shapes: [] } } }

beforeEach(() => {
  mocks.theme = theme
  mocks.start.mockReset().mockReturnValue(mocks.stage)
  mocks.stage.leave.mockReset()
  mocks.stage.setRunning.mockReset()
  mocks.stage.stop.mockReset()
})
afterEach(() => vi.restoreAllMocks())

describe("WelcomeStage", () => {
  it("adds nothing without a theme that has such a page", () => {
    mocks.theme = null
    const { container } = render(<WelcomeStage active visible />)
    expect(container.innerHTML).toBe("")
    expect(mocks.start).not.toHaveBeenCalled()
  })

  it("adds nothing to a conversation that was there already", () => {
    const { container } = render(<WelcomeStage active={false} visible />)
    expect(container.innerHTML).toBe("")
  })

  it("is hidden from assistive technology and holds nothing to focus", () => {
    const { container } = render(<WelcomeStage active visible />)
    const root = container.firstElementChild!
    expect(root).toHaveAttribute("aria-hidden", "true")
    expect(root.querySelector("a,button,input,[tabindex]")).toBeNull()
    expect(root.querySelectorAll("[data-welcome-backdrop]")).toHaveLength(1)
    expect(root.querySelector("[data-welcome-part] > *")).toHaveAttribute(
      "data-welcome-marks",
      "0"
    )
  })

  it("takes the page's decor away when it cannot be shown", () => {
    const wrong = new Error("no canvas")
    vi.spyOn(console, "error").mockImplementation(() => {})
    mocks.start.mockImplementation(() => {
      throw wrong
    })
    const { container } = render(<WelcomeStage active visible />)
    expect(container.innerHTML).toBe("")
    expect(mocks.failed).toHaveBeenCalledWith(wrong)
  })

  it("rests while out of sight", () => {
    const { rerender } = render(<WelcomeStage active visible />)
    rerender(<WelcomeStage active visible={false} />)
    expect(mocks.stage.setRunning).toHaveBeenLastCalledWith(false)
  })

  it("clears when the conversation starts and then is gone", () => {
    const { container, rerender } = render(<WelcomeStage active visible />)
    let done = () => {}
    mocks.stage.leave.mockImplementation((run: () => void) => (done = run))
    rerender(<WelcomeStage active={false} visible />)
    expect(container.firstElementChild).toHaveAttribute("data-leaving")
    done()
    rerender(<WelcomeStage active={false} visible />)
    expect(container.innerHTML).toBe("")
    expect(mocks.stage.stop).toHaveBeenCalledOnce()
  })

  it("is there again, as far as it was, when the message fails after that", () => {
    const { container, rerender } = render(<WelcomeStage active visible />)
    mocks.stage.leave.mockImplementation((done: () => void) => done())
    rerender(<WelcomeStage active={false} visible />)
    expect(container.innerHTML).toBe("")
    rerender(<WelcomeStage active visible />)
    expect(container.firstElementChild).not.toHaveAttribute("data-leaving")
    expect(mocks.start).toHaveBeenCalledTimes(2)
    expect(mocks.start.mock.calls[1][4]).toBe(7)
  })

  it("shows nothing of a tab that is hidden", () => {
    const css = readFileSync(
      path.join(process.cwd(), "src/app/globals.css"),
      "utf8"
    )
    const rules = css.match(
      /^\.welcome-figure > \[data-welcome-part\][^{]*\{[^}]*\}/gm
    )
    expect(rules).toHaveLength(2)
    const style = document.createElement("style")
    style.textContent = rules!.join("\n")
    document.head.append(style)
    try {
      const { container } = render(<WelcomeStage active visible />)
      const part = container.querySelector("[data-welcome-part]")!
      expect(getComputedStyle(part).visibility).toBe("hidden")
      part.setAttribute("data-shown", "")
      expect(getComputedStyle(part).visibility).toBe("visible")
      // How an unselected tab is hidden (`invisible`).
      container.style.visibility = "hidden"
      expect(getComputedStyle(part).visibility).toBe("hidden")
    } finally {
      style.remove()
    }
  })

  it("goes on where it was when the theme's mode changes", () => {
    const { rerender } = render(<WelcomeStage active visible />)
    mocks.theme = { ...theme, welcome: { ...welcome } }
    rerender(<WelcomeStage active visible />)
    expect(mocks.start).toHaveBeenCalledTimes(2)
    expect(mocks.start.mock.calls[1][4]).toBe(7)
  })
})

describe("WelcomeStage, when the first message fails while it is clearing", () => {
  const parts = () =>
    [...document.querySelectorAll("[data-welcome-part]")].map((part) =>
      part.hasAttribute("data-shown")
    )
  let frames: FrameRequestCallback[]
  let now: number
  /** Runs the frames, and the timers, of so many seconds. */
  const pass = (seconds: number) =>
    act(() => {
      for (let i = 0; i < seconds * 25; i++) {
        now += 40
        vi.advanceTimersByTime(40)
        const due = frames
        frames = []
        for (const run of due) run(now)
      }
    })

  beforeEach(async () => {
    const real =
      await vi.importActual<typeof import("@/lib/theme-decor")>(
        "@/lib/theme-decor"
      )
    mocks.start.mockImplementation(real.startWelcomeStage)
    vi.useFakeTimers()
    frames = []
    now = performance.now()
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null)
    vi.spyOn(Element.prototype, "getBoundingClientRect").mockReturnValue(
      new DOMRect(0, 0, 1160, 800)
    )
    vi.stubGlobal("matchMedia", () => ({
      matches: false,
      addEventListener() {},
      removeEventListener() {},
    }))
    vi.stubGlobal("requestAnimationFrame", (run: FrameRequestCallback) =>
      frames.push(run)
    )
    vi.stubGlobal("cancelAnimationFrame", (id: number) => {
      if (id) frames[id - 1] = () => {}
    })
    const part = { art: "hill", box: [1, 2, 3, 4] }
    mocks.theme = {
      ...theme,
      welcome: {
        figure: {
          size: [100, 120],
          at: 80,
          parts: [part, { ...part, after: 3 }, { ...part, after: 5 }],
        },
      },
    }
  })
  afterEach(() => {
    vi.useRealTimers()
    vi.unstubAllGlobals()
  })

  it("goes on with what it was doing", () => {
    const { container, rerender } = render(<WelcomeStage active visible />)
    pass(1)
    rerender(<WelcomeStage active={false} visible />)
    pass(0.4)
    rerender(<WelcomeStage active visible />)
    const root = container.firstElementChild!
    expect(root).not.toHaveAttribute("data-leaving")
    pass(5)
    expect(container.firstElementChild).toBe(root)
    expect(parts()).toEqual([true, true, true])
    expect(mocks.start).toHaveBeenCalledOnce()
  })

  it("takes its whole time to clear when the message is sent again", () => {
    const { container, rerender } = render(<WelcomeStage active visible />)
    pass(1)
    rerender(<WelcomeStage active={false} visible />)
    pass(0.8)
    rerender(<WelcomeStage active visible />)
    rerender(<WelcomeStage active={false} visible />)
    pass(0.8)
    expect(container.firstElementChild).toHaveAttribute("data-leaving")
    pass(0.6)
    expect(container.innerHTML).toBe("")
  })

  it("is back with what was built when it had cleared already", () => {
    const { container, rerender } = render(<WelcomeStage active visible />)
    pass(4)
    rerender(<WelcomeStage active={false} visible />)
    pass(1.3)
    expect(container.innerHTML).toBe("")
    rerender(<WelcomeStage active visible />)
    pass(0.1)
    expect(parts()).toEqual([true, true, true])
    pass(3)
    expect(container.firstElementChild).not.toHaveAttribute("data-leaving")
  })
})
