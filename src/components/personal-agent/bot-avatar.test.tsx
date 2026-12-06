import { readFileSync } from "node:fs"
import { resolve } from "node:path"

import { act, cleanup, render } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const motion = vi.hoisted(() => ({ reduced: false }))
vi.mock("@/hooks/use-chat-motion", () => ({
  useReducedMotion: () => motion.reduced,
}))

import { syncedDelay } from "@/lib/motion/synced-spin"
import type { BotAvatar as BotAvatarValue } from "@/lib/types"

import { BotAvatar, faceColorOf } from "./bot-avatar"
import {
  __activeFacesForTests,
  __resetFaceMotionForTests,
} from "./bot-face-motion"

const face: BotAvatarValue = { kind: "face", shape: "ring", color: "teal" }

function root(container: HTMLElement): HTMLElement {
  return container.querySelector("[data-slot='bot-avatar']") as HTMLElement
}

/** The group its drawing is in. */
function art(el: Element): SVGGElement {
  return el.querySelector(".pa-face-art") as SVGGElement
}

beforeEach(() => {
  motion.reduced = false
  vi.useFakeTimers()
  __resetFaceMotionForTests()
})

afterEach(() => {
  cleanup()
  vi.useRealTimers()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  // A test that had the window hidden leaves none.
  delete (document as { visibilityState?: string }).visibilityState
})

describe("an assistant's face", () => {
  it("says who and how it is, and wears its dot", () => {
    const { container } = render(
      <BotAvatar
        avatar={face}
        name="Dev"
        size={28}
        look="working"
        dot="waiting"
        label="Dev, working"
      />
    )
    const el = root(container)
    expect(el.getAttribute("role")).toBe("img")
    expect(el.getAttribute("aria-label")).toBe("Dev, working")
    expect(el.getAttribute("data-bot-look")).toBe("working")
    const dot = el.querySelector("[data-bot-dot]") as HTMLElement
    expect(dot.getAttribute("data-bot-dot")).toBe("waiting")
    expect(dot.className).toContain("bg-orange-500")
    expect(dot.className).toContain("-bottom-0.5")
  })

  it("puts the dot at the top on the primary, its star at the foot", () => {
    const { container } = render(
      <BotAvatar avatar={face} name="Nova" size={56} star dot="unread" />
    )
    const dot = root(container).querySelector("[data-bot-dot]") as HTMLElement
    expect(dot.className).toContain("-top-0.5")
    expect(dot.className).toContain("bg-blue-500")
  })

  it("comes to a new look through a blink", () => {
    const { container, rerender } = render(
      <BotAvatar avatar={face} name="Dev" size={28} look="thinking" />
    )
    rerender(<BotAvatar avatar={face} name="Dev" size={28} look="done" />)
    const el = root(container)
    expect(el.hasAttribute("data-blink")).toBe(true)
    expect(el.getAttribute("data-bot-look")).toBe("thinking")
    act(() => vi.advanceTimersByTime(90))
    expect(el.getAttribute("data-bot-look")).toBe("done")
    expect(el.hasAttribute("data-blink")).toBe(true)
    act(() => vi.advanceTimersByTime(120))
    expect(el.hasAttribute("data-blink")).toBe(false)
  })

  it("blinks and glances at rest, now and then", () => {
    // A blink, then a glance up.
    const rolls = [0, 0.9, 0.9, 0, 0, 0, 0]
    vi.spyOn(Math, "random").mockImplementation(() => rolls.shift() ?? 0.9)
    const { container } = render(
      <BotAvatar avatar={face} name="Dev" size={28} look="idle" />
    )
    const el = root(container)
    act(() => vi.advanceTimersByTime(2799))
    expect(el.hasAttribute("data-blink")).toBe(false)
    act(() => vi.advanceTimersByTime(1))
    expect(el.hasAttribute("data-blink")).toBe(true)
    act(() => vi.advanceTimersByTime(120))
    expect(el.hasAttribute("data-blink")).toBe(false)
    const still = art(el).innerHTML
    act(() => vi.advanceTimersByTime(2800))
    expect(el.getAttribute("data-glance")).toBe("left")
    // Its eyes moved, over its drawing at rest.
    act(() => vi.advanceTimersByTime(300))
    expect(art(el).innerHTML).not.toBe(still)
    expect(art(el).innerHTML.startsWith("<use ")).toBe(true)
    act(() => vi.advanceTimersByTime(200))
    expect(el.hasAttribute("data-glance")).toBe(false)
    act(() => vi.advanceTimersByTime(1000))
    expect(art(el).innerHTML).toBe(still)
  })

  it("stays still when given no look, and under reduced motion", () => {
    const { container, rerender } = render(
      <BotAvatar avatar={face} name="Dev" size={28} />
    )
    act(() => vi.advanceTimersByTime(20_000))
    expect(root(container).hasAttribute("data-blink")).toBe(false)
    expect(root(container).hasAttribute("data-bot-look")).toBe(false)
    motion.reduced = true
    rerender(<BotAvatar avatar={face} name="Dev" size={28} look="idle" />)
    rerender(<BotAvatar avatar={face} name="Dev" size={28} look="working" />)
    expect(root(container).getAttribute("data-bot-look")).toBe("working")
    expect(root(container).hasAttribute("data-blink")).toBe(false)
    act(() => vi.advanceTimersByTime(20_000))
    expect(root(container).hasAttribute("data-blink")).toBe(false)
  })

  it("sleeps with z z z over it, but not when too small to read", () => {
    const { container, rerender } = render(
      <BotAvatar avatar={face} name="Dev" size={28} look="sleeping" />
    )
    expect(container.querySelectorAll(".pa-face-z")).toHaveLength(3)
    rerender(<BotAvatar avatar={face} name="Dev" size={16} look="sleeping" />)
    expect(container.querySelectorAll(".pa-face-z")).toHaveLength(0)
  })

  // The z's are spans in the face's own box, where the SVG drew them: its
  // 0–100 is the face's box (the room lies outside it), so the first z,
  // at 76 with its baseline at 14, is 76 units in, its top above the face.
  it("puts the z's where the drawing had them, out of the pointer's way", () => {
    const { container } = render(
      <BotAvatar avatar={face} name="Dev" size={100} look="sleeping" />
    )
    const [first] = Array.from(
      container.querySelectorAll<HTMLElement>(".pa-face-z")
    )
    expect(first!.style.left).toBe(`${76 / 16}rem`)
    expect(first!.style.top).toBe(`${(14 - 18 * 0.78) / 16}rem`)
    expect(first!.style.fontSize).toBe(`${18 / 16}rem`)
    expect(first!.className).toContain("pointer-events-none")
    expect(first!.closest(".pa-face-move")).toBeNull()
  })

  // What a look moves is the box round the drawing; the dot and the star
  // stay where they are, and so does the face's own box.
  it("moves the drawing's box, never the dot, the star or the face", () => {
    const { container } = render(
      <BotAvatar
        avatar={face}
        name="Dev"
        size={28}
        look="working"
        dot="unread"
        star
      />
    )
    const el = root(container)
    const move = el.querySelector(":scope > .pa-face-move")!
    expect(move.querySelector(":scope > svg .pa-face-art")).not.toBeNull()
    expect(el.querySelector("[data-bot-dot]")!.closest(".pa-face-move")).toBe(
      null
    )
    expect(
      el.querySelector("svg.fill-amber-400")!.closest(".pa-face-move")
    ).toBe(null)
  })

  // WebKit cuts an animated SVG off at its own edges on screen: its box has
  // room round the face on every side, the face drawn where it always was,
  // and set inline so an icon rule of a parent (a card head's
  // `[&_svg]:size-3.5`) cannot shrink it.
  it("draws in a box with room round it, laid over the face as it sits", () => {
    const { container } = render(
      <BotAvatar avatar={face} name="Dev" size={28} look="idle" />
    )
    const svg = root(container).querySelector("svg")!
    expect(svg.getAttribute("viewBox")).toBe("-60 -60 220 220")
    expect(svg.style.left).toBe("-60%")
    expect(svg.style.top).toBe("-60%")
    expect(svg.style.width).toBe("220%")
    expect(svg.style.height).toBe("220%")
    expect(svg.getAttribute("class")).toContain("pointer-events-none")
  })

  it("draws each look's eyes", () => {
    for (const look of [
      "idle",
      "thinking",
      "working",
      "waiting",
      "stuck",
      "done",
      "failed",
      "sleeping",
    ] as const) {
      motion.reduced = true
      const { container, unmount } = render(
        <BotAvatar avatar={face} name="Dev" size={28} look={look} />
      )
      const lids = container.querySelector(".pa-face-lids") as SVGGElement
      expect(lids.children.length, look).toBe(2)
      unmount()
    }
  })
})

/** jsdom lays nothing out: the face's box, as a browser would have it. */
function boxed(el: Element, left = 100, top = 100, size = 28) {
  ;(el as HTMLElement).getBoundingClientRect = () =>
    ({
      left,
      top,
      x: left,
      y: top,
      width: size,
      height: size,
      right: left + size,
      bottom: top + size,
      toJSON: () => ({}),
    }) as DOMRect
}

/** A pointer event (jsdom has no PointerEvent: a MouseEvent of its type,
 *  its pointer's kind added). */
function pointer(
  type: "pointerenter" | "pointermove" | "pointerleave",
  target: Element,
  clientX = 0,
  clientY = 0,
  pointerType = "mouse"
) {
  const event = new MouseEvent(type, {
    bubbles: type === "pointermove",
    clientX,
    clientY,
  })
  Object.defineProperty(event, "pointerType", { value: pointerType })
  act(() => {
    target.dispatchEvent(event)
  })
}

/** `n` frames go by. */
function frames(n: number) {
  for (let i = 0; i < n; i++) act(() => vi.advanceTimersByTime(17))
}

/** An IntersectionObserver a test reports for: jsdom lays nothing out, so
 *  what is on screen is what a test says. */
function watching() {
  const all: { cb: IntersectionObserverCallback; targets: Element[] }[] = []
  class Driven {
    readonly targets: Element[] = []
    constructor(cb: IntersectionObserverCallback) {
      all.push({ cb, targets: this.targets })
    }
    observe(target: Element) {
      this.targets.push(target)
    }
    unobserve() {}
    disconnect() {}
  }
  vi.stubGlobal("IntersectionObserver", Driven)
  return {
    /** Everything watched, by all of them. */
    watched: () => all.flatMap((o) => o.targets),
    /** It goes out of sight, or comes back. */
    seen(target: Element, isIntersecting: boolean) {
      for (const o of all) {
        if (!o.targets.includes(target)) continue
        o.cb(
          [{ target, isIntersecting } as IntersectionObserverEntry],
          {} as IntersectionObserver
        )
      }
    },
  }
}

/** The window hidden (a background tab, a minimised one), or shown. */
function windowShown(shown: boolean) {
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    get: () => (shown ? "visible" : "hidden"),
  })
  act(() => {
    document.dispatchEvent(new Event("visibilitychange"))
  })
}

describe("the pointer over a face", () => {
  it("perks it up each time it comes, turning it toward it while it stays", () => {
    const { container } = render(
      <BotAvatar avatar={face} name="Dev" size={28} look="idle" />
    )
    const el = root(container)
    const still = art(el).innerHTML
    boxed(el)
    expect(el.hasAttribute("data-perk")).toBe(false)
    // In over its right edge: a perk, and it turns that way — drawn whole.
    pointer("pointerenter", el, 128, 114)
    frames(10)
    expect(el.getAttribute("data-perk")).toBe("a")
    expect(el.hasAttribute("data-hover")).toBe(true)
    const right = art(el).innerHTML
    expect(right.startsWith("<use ")).toBe(false)
    // Off to the top left: it turns again.
    pointer("pointermove", el, 0, 0)
    frames(10)
    expect(art(el).innerHTML).not.toBe(right)
    // Gone: it settles back to its rest, the page's drawing again.
    pointer("pointerleave", el)
    expect(el.hasAttribute("data-hover")).toBe(false)
    frames(120)
    expect(art(el).innerHTML).toBe(still)
    expect(__activeFacesForTests()).toBe(0)
    // Back again: the perk again, under its other name so it plays.
    pointer("pointerenter", el, 114, 128)
    frames(2)
    expect(el.getAttribute("data-perk")).toBe("b")
  })

  it("notices it over the row it is the face of", () => {
    const { container } = render(
      <button type="button" data-pa-face-host>
        <BotAvatar avatar={face} name="Dev" size={28} look="idle" />
        Dev
      </button>
    )
    const row = container.querySelector("button")!
    const el = root(container)
    const still = art(el).innerHTML
    boxed(el)
    // At the row's far end: it turns that way.
    pointer("pointerenter", row, 300, 114)
    frames(10)
    expect(el.getAttribute("data-perk")).toBe("a")
    expect(art(el).innerHTML).not.toBe(still)
    pointer("pointerleave", row)
    expect(el.hasAttribute("data-hover")).toBe(false)
  })

  it("follows it onto its hint and back, without a perk on return", () => {
    const { container } = render(
      <div data-pa-face-host>
        <BotAvatar avatar={face} name="Dev" size={28} look="idle" />
      </div>
    )
    // The hint, as a tooltip's: in a portal, outside the host.
    const hint = document.createElement("div")
    hint.setAttribute("data-pa-face-hint", "")
    hint.textContent = "Edit avatar"
    document.body.appendChild(hint)
    const host = container.querySelector("[data-pa-face-host]")!
    const el = root(container)
    boxed(el)
    const send = (
      type: string,
      target: EventTarget,
      relatedTarget: EventTarget | null,
      clientX = 0,
      clientY = 0
    ) => {
      const event = new MouseEvent(type, {
        bubbles: type !== "pointerenter" && type !== "pointerleave",
        clientX,
        clientY,
        relatedTarget,
      })
      Object.defineProperty(event, "pointerType", { value: "mouse" })
      act(() => {
        target.dispatchEvent(event)
      })
    }
    try {
      send("pointerenter", host, null, 114, 114)
      frames(10)
      expect(el.getAttribute("data-perk")).toBe("a")
      // Off the host onto the hint: still over, and it looks down at it.
      send("pointerleave", host, hint)
      expect(el.hasAttribute("data-hover")).toBe(true)
      send("pointermove", hint, null, 114, 300)
      frames(10)
      const down = art(el).innerHTML
      send("pointermove", hint, null, 114, -300)
      frames(10)
      expect(art(el).innerHTML).not.toBe(down)
      // Back on the host: no second perk.
      send("pointerenter", host, hint, 114, 130)
      frames(2)
      expect(el.getAttribute("data-perk")).toBe("a")
      expect(el.hasAttribute("data-hover")).toBe(true)
      // Onto the hint again, then out of the window from it: gone.
      send("pointerleave", host, hint)
      send("pointerout", hint, null)
      expect(el.hasAttribute("data-hover")).toBe(false)
      // Onto the hint, then somewhere else on the page: gone too.
      send("pointerenter", host, null, 114, 114)
      expect(el.getAttribute("data-perk")).toBe("b")
      send("pointerleave", host, hint)
      send("pointermove", document.body, null, 500, 500)
      expect(el.hasAttribute("data-hover")).toBe(false)
      // Onto the hint, which goes from under the still pointer: the hover
      // moving on to what is there now says it is gone.
      send("pointerenter", host, null, 114, 114)
      send("pointerleave", host, hint)
      send("pointerover", document.body, null, 114, 140)
      expect(el.hasAttribute("data-hover")).toBe(false)
      // Off the host elsewhere: gone at once.
      send("pointerenter", host, null, 114, 114)
      send("pointerleave", host, document.body)
      expect(el.hasAttribute("data-hover")).toBe(false)
    } finally {
      hint.remove()
    }
  })

  it("turns to it where WebKit never sees a group inside an SVG on screen", () => {
    // WebKit's IntersectionObserver: an element inside an SVG (the `<g>` a
    // face is drawn into) has an empty box and never intersects; the `<svg>`
    // itself, and any other box, does.
    const watched: Element[] = []
    class WebKitObserver {
      constructor(private readonly cb: IntersectionObserverCallback) {}
      observe(target: Element) {
        watched.push(target)
        const inSvg = target.parentElement instanceof SVGElement
        // Its first report comes later, as a real one's does.
        setTimeout(() =>
          this.cb(
            [{ target, isIntersecting: !inSvg } as IntersectionObserverEntry],
            this as unknown as IntersectionObserver
          )
        )
      }
      unobserve() {}
      disconnect() {}
    }
    vi.stubGlobal("IntersectionObserver", WebKitObserver)
    try {
      const { container } = render(
        <BotAvatar avatar={face} name="Dev" size={28} look="idle" />
      )
      const el = root(container)
      const still = art(el).innerHTML
      boxed(el)
      frames(1)
      // The drawing is watched at its `<svg>`, never at the `<g>` inside it
      // (`holdFaceWhenUnseen` watches the face itself, which has a box).
      const drawn = watched.filter((t) => t.tagName.toLowerCase() === "svg")
      expect(drawn).toHaveLength(1)
      expect(watched.some((t) => t.tagName.toLowerCase() === "g")).toBe(false)
      pointer("pointerenter", el, 128, 114)
      // Settled on it, so what follows is its answer to the move alone.
      frames(120)
      const right = art(el).innerHTML
      expect(right).not.toBe(still)
      pointer("pointermove", el, 0, 0)
      frames(10)
      expect(art(el).innerHTML).not.toBe(right)
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it("wakes it up when asleep, and lets it sleep again once it leaves", () => {
    const { container } = render(
      <BotAvatar avatar={face} name="Dev" size={28} look="sleeping" />
    )
    const el = root(container)
    boxed(el)
    pointer("pointerenter", el, 128, 114)
    // Its eyes open through a blink, then it turns to the pointer.
    expect(el.hasAttribute("data-blink")).toBe(true)
    act(() => vi.advanceTimersByTime(90))
    expect(el.getAttribute("data-bot-look")).toBe("idle")
    expect(el.querySelectorAll(".pa-face-z")).toHaveLength(0)
    frames(10)
    expect(el.hasAttribute("data-hover")).toBe(true)
    pointer("pointerleave", el)
    act(() => vi.advanceTimersByTime(90))
    expect(el.getAttribute("data-bot-look")).toBe("sleeping")
  })

  it("is not noticed by a face that is still, under reduced motion, or as a touch", () => {
    // Still: no look given.
    const { container, rerender } = render(
      <BotAvatar avatar={face} name="Dev" size={28} />
    )
    boxed(root(container))
    pointer("pointerenter", root(container), 128, 114)
    frames(2)
    expect(root(container).hasAttribute("data-perk")).toBe(false)
    expect(root(container).hasAttribute("data-hover")).toBe(false)
    // A touch.
    rerender(<BotAvatar avatar={face} name="Dev" size={28} look="idle" />)
    pointer("pointerenter", root(container), 128, 114, "touch")
    frames(2)
    expect(root(container).hasAttribute("data-perk")).toBe(false)
    // Reduced motion.
    motion.reduced = true
    rerender(<BotAvatar avatar={face} name="Dev" size={28} look="waiting" />)
    pointer("pointerenter", root(container), 128, 114)
    frames(2)
    expect(root(container).hasAttribute("data-perk")).toBe(false)
    expect(root(container).hasAttribute("data-hover")).toBe(false)
  })

  it("keeps its eyes in the ring's hole: at rest the page's, turned its own", () => {
    const { container } = render(
      <>
        <BotAvatar avatar={face} name="Dev" size={48} look="idle" />
        <BotAvatar avatar={face} name="Ops" size={48} look="idle" />
      </>
    )
    const faces = [
      ...container.querySelectorAll<HTMLElement>("[data-slot='bot-avatar']"),
    ]
    // At rest: both use the page's drawing, their eyes seen through its hole.
    const def = "pa-face-def-ring-idle-f"
    for (const f of faces) {
      expect(f.querySelector("use")!.getAttribute("href")).toBe(`#${def}`)
      const eyes = f.querySelector(".pa-face-lids")!
      expect(eyes.closest("[clip-path]")!.getAttribute("clip-path")).toBe(
        `url(#${def}-h)`
      )
    }
    expect(document.getElementById(def)).not.toBeNull()
    expect(document.getElementById(`${def}-h`)!.tagName).toBe("clipPath")
    // Turned: each its own drawing, its own clips.
    const ids = faces.map((f) => {
      boxed(f)
      pointer("pointerenter", f, 300, 100)
      frames(6)
      const hole = [...f.querySelectorAll("clipPath")].find((c) =>
        c.id.endsWith("-h")
      )!
      const eyes = f.querySelector(".pa-face-lids")!
      expect(eyes.closest("[clip-path]")!.getAttribute("clip-path")).toBe(
        `url(#${hole.id})`
      )
      return hole.id
    })
    expect(new Set(ids).size).toBe(2)
    for (const id of ids) expect(id).toMatch(/^pa-face-[\w-]+-h$/)
    expect(ids).not.toContain(`${def}-h`)
  })
})

describe("what moves a face", () => {
  it("draws it only while its pose changes", () => {
    const { container, rerender, unmount } = render(
      <BotAvatar avatar={face} name="Dev" size={28} look="idle" />
    )
    const el = root(container)
    frames(3)
    // At rest: nothing to draw.
    expect(__activeFacesForTests()).toBe(0)
    const still = art(el).innerHTML
    // Working: it nods over its work.
    rerender(<BotAvatar avatar={face} name="Dev" size={28} look="working" />)
    act(() => vi.advanceTimersByTime(90))
    frames(10)
    expect(__activeFacesForTests()).toBe(1)
    expect(art(el).innerHTML).not.toBe(still)
    const a = art(el).innerHTML
    frames(10)
    expect(art(el).innerHTML).not.toBe(a)
    // Gone: out of the loop.
    unmount()
    frames(2)
    expect(__activeFacesForTests()).toBe(0)
  })

  it("puts a turned face back at rest once it no longer moves", () => {
    const { container, rerender } = render(
      <BotAvatar avatar={face} name="Dev" size={28} look="idle" />
    )
    const el = root(container)
    boxed(el)
    pointer("pointerenter", el, 300, 114)
    frames(6)
    expect(art(el).innerHTML.startsWith("<use ")).toBe(false)
    motion.reduced = true
    rerender(<BotAvatar avatar={face} name="Dev" size={28} look="idle" />)
    expect(art(el).innerHTML.startsWith("<use ")).toBe(true)
  })

  it("turns a done face round once, then rests", () => {
    const { container, rerender } = render(
      <BotAvatar avatar={face} name="Dev" size={28} look="idle" />
    )
    const el = root(container)
    rerender(<BotAvatar avatar={face} name="Dev" size={28} look="done" />)
    act(() => vi.advanceTimersByTime(90))
    frames(20)
    expect(__activeFacesForTests()).toBe(1)
    frames(120)
    expect(__activeFacesForTests()).toBe(0)
    expect(art(el).innerHTML.startsWith("<use ")).toBe(true)
  })
})

describe("what a face is drawn as", () => {
  function drawn(avatar: BotAvatarValue, size = 48) {
    const { container } = render(
      <BotAvatar avatar={avatar} name="Dev" size={size} />
    )
    return root(container)
  }

  /** The page's drawing a face at rest uses. */
  function body(f: HTMLElement): Element {
    const href = f.querySelector("use")!.getAttribute("href")!.slice(1)
    return document.getElementById(href)!
  }

  it("paints with its colour's tones, in either theme", () => {
    const f = drawn({ kind: "face", shape: "mug", color: "gray" })
    expect(f.querySelector("svg")!.getAttribute("data-pa-tone")).toBe("gray")
    const css = document.getElementById("pa-face-tones")!.textContent!
    expect(css).toContain('[data-pa-tone="gray"]{--pa-k-body:')
    expect(css).toContain('.dark [data-pa-tone="gray"]{--pa-k-body:')
    expect(body(f).querySelector(".pa-f-body")).not.toBeNull()
  })

  it("puts its eyes in the paint that reads where they are", () => {
    const eyes = (shape: string) => {
      cleanup()
      return drawn({ kind: "face", shape: shape as never, color: "teal" })
        .querySelector(".pa-face-lids path")!
        .getAttribute("class")
    }
    expect(eyes("mug")).toBe("pa-f-eye-body")
    expect(eyes("terminal")).toBe("pa-f-eye-screen")
    expect(eyes("ring")).toBe("pa-f-eye-hole")
    expect(eyes("braces")).toBe("pa-f-eye-float")
  })

  it("is drawn small under 32px: no edges", () => {
    const big = drawn({ kind: "face", shape: "gear", color: "red" }, 32)
    expect(big.hasAttribute("data-bot-small")).toBe(false)
    expect(body(big).querySelector(".pa-s-edge")).not.toBeNull()
    cleanup()
    const small = drawn({ kind: "face", shape: "gear", color: "red" }, 28)
    expect(small.hasAttribute("data-bot-small")).toBe(true)
    expect(body(small).querySelector(".pa-s-edge")).toBeNull()
  })

  it("draws a shape since renamed as the one it became, one never drawn as the terminal", () => {
    const shapeOf = (name: string) => {
      cleanup()
      return drawn({
        kind: "face",
        shape: name as never,
        color: "red",
      }).getAttribute("data-bot-shape")
    }
    expect(shapeOf("donut")).toBe("braces")
    expect(shapeOf("pebble")).toBe("terminal")
  })
})

describe("a face nobody can see", () => {
  it("holds its motion still out of sight, and goes on once it is back", () => {
    const io = watching()
    const { container } = render(
      <BotAvatar avatar={face} name="Dev" size={28} look="sleeping" />
    )
    const el = root(container)
    expect(el.querySelectorAll(".pa-face-z")).toHaveLength(3)
    expect(el.hasAttribute("data-offscreen")).toBe(false)
    act(() => io.seen(el, false))
    expect(el.hasAttribute("data-offscreen")).toBe(true)
    act(() => io.seen(el, true))
    expect(el.hasAttribute("data-offscreen")).toBe(false)
  })

  it("tells the two apart: out of sight, and the window hidden", () => {
    const io = watching()
    const { container } = render(
      <BotAvatar avatar={face} name="Dev" size={28} look="idle" />
    )
    const el = root(container)
    act(() => io.seen(el, false))
    windowShown(false)
    expect(el.hasAttribute("data-offscreen")).toBe(true)
    expect(el.hasAttribute("data-hidden")).toBe(true)
    // The window back, the face still scrolled away: still held still.
    windowShown(true)
    expect(el.hasAttribute("data-offscreen")).toBe(true)
    expect(el.hasAttribute("data-hidden")).toBe(false)
    act(() => io.seen(el, true))
    expect(el.hasAttribute("data-offscreen")).toBe(false)
  })

  it("marks a face made while the window is hidden, and unmarks it gone", () => {
    watching()
    windowShown(false)
    const { container, unmount } = render(
      <BotAvatar avatar={face} name="Dev" size={28} look="working" />
    )
    const el = root(container)
    expect(el.hasAttribute("data-hidden")).toBe(true)
    unmount()
    expect(el.hasAttribute("data-hidden")).toBe(false)
  })

  it("holds a picture or a monogram still the same way", () => {
    const io = watching()
    const { container } = render(
      <BotAvatar
        avatar={{ kind: "monogram", text: "D", color: "blue" } as never}
        name="Dev"
        size={28}
        look="working"
      />
    )
    const el = root(container)
    act(() => io.seen(el, false))
    expect(el.hasAttribute("data-offscreen")).toBe(true)
    act(() => io.seen(el, true))
    expect(el.hasAttribute("data-offscreen")).toBe(false)
  })

  it("watches nothing for a face with nothing moving", () => {
    const io = watching()
    const { container } = render(
      <BotAvatar avatar={face} name="Dev" size={28} />
    )
    expect(io.watched()).toEqual([])
    windowShown(false)
    expect(root(container).hasAttribute("data-hidden")).toBe(false)
  })
})

describe("a picture or a monogram for a face", () => {
  it("shows its state in a ring and the dot", () => {
    const { container } = render(
      <BotAvatar
        avatar={{ kind: "monogram", text: "D", color: "blue" } as never}
        name="Dev"
        size={28}
        look="working"
        dot="unread"
      />
    )
    const el = root(container)
    expect(el.querySelector(".pa-face-ring")).not.toBeNull()
    expect(el.querySelector("[data-bot-dot='unread']")).not.toBeNull()
  })

  it("moves whole with its look, the ring and the dot staying put", () => {
    const { container } = render(
      <BotAvatar
        avatar={{ kind: "monogram", text: "D", color: "blue" } as never}
        name="Dev"
        size={16}
        look="thinking"
        dot="unread"
      />
    )
    const el = root(container)
    expect(el.getAttribute("data-bot-look")).toBe("thinking")
    const pic = el.querySelector(":scope > .pa-face-pic")!
    expect(pic.querySelector("[data-slot='assistant-avatar']")).not.toBeNull()
    expect(pic.querySelector(".pa-face-ring")).toBeNull()
    expect(pic.querySelector("[data-bot-dot]")).toBeNull()
  })

  it("is drawn as it always was when it has nothing to show", () => {
    const { container } = render(
      <BotAvatar
        avatar={{ kind: "monogram", text: "D", color: "blue" } as never}
        name="Dev"
        size={28}
      />
    )
    expect(root(container)).toBeNull()
    expect(
      container.querySelector("[data-slot='assistant-avatar']")
    ).not.toBeNull()
  })
})

describe("the motion of a reply (globals.css)", () => {
  const css = readFileSync(
    resolve(process.cwd(), "src/app/globals.css"),
    "utf8"
  ).replace(/\/\*[\s\S]*?\*\//g, "")
  const animated = (selector: string): string | null => {
    const at = css.indexOf(`${selector} {`)
    if (at < 0) return null
    const body = css.slice(at, css.indexOf("}", at))
    return /animation:\s*([\w-]+)/.exec(body)?.[1] ?? null
  }

  it("moves a face's body all the while it replies, thinking too", () => {
    // The motion is on the box round its SVG (an HTML layer the compositor
    // moves whole), never on the drawing inside the SVG: moved there, every
    // frame of the loop lays out and paints the SVG again.
    const moved = (look: string) =>
      animated(`.pa-face[data-bot-look="${look}"] > .pa-face-move`)
    expect(moved("thinking")).toBe("pa-face-ponder")
    expect(moved("working")).toBe("pa-face-bob")
    expect(moved("done")).toBe("pa-face-hop")
    expect(css).not.toMatch(/\.pa-face-body\s*\{[^}]*animation:/)
  })

  it("moves nothing that reduced motion does not stop", () => {
    // Under reduced motion `.pa-face *` stops every animation in a face; one
    // on the face's own box would go on.
    expect(css).not.toMatch(
      /\.pa-face(\[[^\]]*\])+(:not\([^{]*\))?\s*\{[^}]*animation:/
    )
    expect(css).toMatch(
      /\.pa-face \*,\s*\.pa-face-ring\s*\{\s*animation: none !important;/
    )
  })

  it("moves a picture's too, and hops it once done", () => {
    for (const [look, name] of [
      ["thinking", "pa-pic-ponder"],
      ["working", "pa-pic-bob"],
      ["done", "pa-pic-hop"],
      ["failed", "pa-pic-shake"],
    ]) {
      expect(animated(`.pa-face[data-bot-look="${look}"] > .pa-face-pic`)).toBe(
        name
      )
      expect(css).toContain(`@keyframes ${name} {`)
    }
  })

  it("holds it still, not away, out of sight or with the window hidden", () => {
    // What `holdFaceWhenUnseen` marks: the animations stay as they are —
    // same names, same times — and only their playing stops, so a face that
    // comes back carries on from the pose it held.
    const rule =
      /\.pa-face\[data-offscreen\],\s*\.pa-face\[data-offscreen\] \*,\s*\.pa-face\[data-hidden\],\s*\.pa-face\[data-hidden\] \*\s*\{([^}]*)\}/.exec(
        css
      )
    expect(rule, "the rule pausing a face out of sight").not.toBeNull()
    // Important: a look's motion (`.pa-face[data-bot-look] > .pa-face-move`)
    // is more specific than this rule, and its `animation` shorthand would
    // set the play state back to running.
    expect(rule![1]).toContain("animation-play-state: paused !important")
    // And nothing of a face's motion was retimed to do it.
    for (const name of [
      "pa-face-sleep",
      "pa-face-breathe",
      "pa-face-z",
      "pa-pic-bob",
    ]) {
      expect(css).toContain(`@keyframes ${name} {`)
    }
  })
})

describe("the colour an assistant's conversation takes", () => {
  it("is its face's, or its text avatar's — the nearest face colour for an old one", () => {
    expect(faceColorOf(face)).toBe("teal")
    expect(faceColorOf({ kind: "monogram", color: "magenta" })).toBe("magenta")
    expect(faceColorOf({ kind: "emoji", emoji: "🦊", color: "yellow" })).toBe(
      "yellow"
    )
    expect(faceColorOf({ kind: "monogram", color: "red" })).toBe("red")
    expect(faceColorOf({ kind: "monogram", color: "violet" })).toBe("purple")
    expect(faceColorOf({ kind: "emoji", emoji: "🦊", color: "sky" })).toBe(
      "blue"
    )
    expect(faceColorOf({ kind: "monogram", color: "slate" })).toBe("gray")
  })

  it("is none for a picture or no avatar", () => {
    expect(
      faceColorOf({ kind: "image", data_url: "data:image/png;base64,AA" })
    ).toBeNull()
    expect(faceColorOf(null)).toBeNull()
  })
})

describe("spinners on one phase", () => {
  it("start as far into their turn as the clock is", () => {
    expect(syncedDelay(1200, 10_000)).toBe("-400ms")
    expect(syncedDelay(700, 700)).toBe("-0ms")
  })
})
