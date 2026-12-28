import { execFileSync } from "node:child_process"
import { readFileSync } from "node:fs"
import path from "node:path"
import { afterEach, describe, expect, it, vi } from "vitest"

import { CUSTOM_CSS_ELEMENT_ID, applyCustomCss } from "@/lib/custom-style"
import {
  applyThemeDecor,
  checkThemeDecor,
  compileFrameDecor,
  compileThemeDecor,
  DecorError,
  sanitizeThemeDecor,
  THEME_DECOR_ELEMENT_ID,
  type ThemeDecor,
} from "."
import { artImage } from "./compile"
import { particleCount, seededRandom, startParticles } from "./particles"
import {
  DECOR_COLOR_SOURCE,
  DECOR_PARTS,
  type DecorPaint,
  type DecorPartStyle,
} from "./types"

const read = (file: string) =>
  JSON.parse(readFileSync(path.join(process.cwd(), file), "utf8"))
const vectors: {
  colors: { valid: string[]; invalid: string[] }
  valid: { name: string; decor: unknown; ignored?: string[] }[]
  invalid: { name: string; decor: unknown; pointer: string }[]
} = read("src-tauri/crates/codeg-extension/schema/theme-decor-vectors.json")
/** The pack in this repository, its drawings in their places. */
const winter: ThemeDecor = (() => {
  const pack = "extensions/theme-winter"
  const { decor } = read(`${pack}/codeg-extension.json`).contributes.themes[0]
  const art = Object.entries<string>(decor.art).map(([name, file]) => [
    name,
    read(`${pack}/${file}`),
  ])
  return { ...decor, art: Object.fromEntries(art) }
})()

afterEach(() => {
  applyThemeDecor("")
  document.getElementById(CUSTOM_CSS_ELEMENT_ID)?.remove()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe("checkThemeDecor", () => {
  it.each(vectors.valid)("accepts $name", ({ decor, ignored }) => {
    expect(checkThemeDecor(decor).sort()).toEqual(ignored ?? [])
  })

  it.each(vectors.invalid)("refuses $name", ({ decor, pointer }) => {
    let error: unknown
    try {
      checkThemeDecor(decor)
    } catch (thrown) {
      error = thrown
    }
    expect(error).toBeInstanceOf(DecorError)
    expect((error as DecorError).pointer).toBe(pointer)
  })

  it("takes only colors that can be painted, like the schema", () => {
    const { pattern } = read(
      "src-tauri/crates/codeg-extension/src/manifest/theme_decor.schema.json"
    ).ThemeDecorColor
    expect(DECOR_COLOR_SOURCE).toBe(pattern)
    const check = (color: string) => () =>
      checkThemeDecor({ light: { parts: { menu: { shadow: [{ color }] } } } })
    for (const color of vectors.colors.valid) {
      expect(check(color), color).not.toThrow()
    }
    for (const color of vectors.colors.invalid) {
      expect(check(color), color).toThrow(DecorError)
    }
  })

  it("refuses a decor larger than the limit", () => {
    const d = `M0 0${"L1 1".repeat(2000)}`
    const shapes = Array.from({ length: 25 }, () => ({ d }))
    const big = { box: [8, 8], shapes }
    expect(() => checkThemeDecor({ art: { big } })).not.toThrow()
    expect(() => checkThemeDecor({ art: { big, bigger: big } })).toThrow(
      "larger than"
    )
  })

  it("accepts the winter pack", () => {
    expect(checkThemeDecor(winter)).toEqual([])
  })

  it("finds the winter pack as its script makes it", () => {
    // Says which files differ, and what to run.
    expect(() =>
      execFileSync(
        process.execPath,
        ["extensions/scripts/theme-winter.mjs", "--check"],
        { stdio: "pipe" }
      )
    ).not.toThrow()
  })

  it("casts no shadow outside the islands, whose panels would cut it off", () => {
    for (const mode of [winter.light, winter.dark]) {
      const shadows = mode?.parts?.island?.shadow ?? []
      expect(shadows.filter(({ inset }) => !inset)).toEqual([])
    }
  })
})

describe("sanitizeThemeDecor", () => {
  it("answers null for none and, with a warning, for a bad one", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    expect(sanitizeThemeDecor(undefined)).toBeNull()
    expect(sanitizeThemeDecor(null)).toBeNull()
    expect(warn).not.toHaveBeenCalled()
    expect(sanitizeThemeDecor({ light: [] })).toBeNull()
    expect(warn).toHaveBeenCalledOnce()
  })

  it("keeps the rest of a decor with something it does not know", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    const { decor, ignored } = vectors.valid.find(
      ({ name }) => name === "a newer pack"
    )!
    const kept = sanitizeThemeDecor(decor)
    expect(kept).toBe(decor)
    expect(warn).toHaveBeenCalledWith(
      expect.anything(),
      expect.stringContaining(ignored![0])
    )
    const css = compileThemeDecor(kept!, false)
    expect(css).toContain("dropdown-menu-content")
    expect(css).not.toContain("url(x)")
  })
})

/** Every selector of a sheet, read back by the engine. */
function rulesOf(css: string): CSSStyleRule[] {
  const style = document.createElement("style")
  style.textContent = css
  document.head.append(style)
  const out: CSSStyleRule[] = []
  const walk = (rules: CSSRuleList) => {
    for (const rule of Array.from(rules)) {
      if ("selectorText" in rule) out.push(rule as CSSStyleRule)
      else if ("cssRules" in rule) walk((rule as CSSMediaRule).cssRules)
    }
  }
  walk(style.sheet!.cssRules)
  style.remove()
  return out
}

describe("compileThemeDecor", () => {
  it.each([false, true])("scopes every rule and loads nothing (%s)", (dark) => {
    const css = compileThemeDecor(winter, dark)
    const rules = rulesOf(css)
    expect(rules.length).toBeGreaterThan(30)
    for (const rule of rules) {
      expect(rule.selectorText).toMatch(/^:root\[data-theme-decor\]/)
    }
    for (const [, target] of css.matchAll(/url\(([^)]{0,24})/g)) {
      // A drawing, or inside of one a gradient of its own.
      expect(target).toMatch(/^("data:image\/svg\+xml,|%23g\d+$)/)
    }
    expect(css).not.toContain("@import")
    expect(css).not.toMatch(/undefined|NaN/)
  })

  it("has something for every part in the winter pack", () => {
    for (const dark of [false, true]) {
      const mode = dark ? winter.dark : winter.light
      expect(Object.keys(mode?.parts ?? {}).sort()).toEqual(
        [...DECOR_PARTS].sort()
      )
    }
  })

  it("is empty for a mode without a decor", () => {
    expect(compileThemeDecor({ light: { parts: {} } }, true)).toBe("")
  })

  it("keeps the focus ring above a part's shadows", () => {
    const css = compileThemeDecor(
      {
        light: { parts: { button: { shadow: [{ color: "#fff", blur: 8 }] } } },
      },
      false
    )
    expect(css).toContain(
      "box-shadow:var(--tw-ring-offset-shadow, 0 0 #0000),var(--tw-ring-shadow, 0 0 #0000),0px 0px 0.5rem 0px #fff;"
    )
  })

  it("keeps a chosen row's second line readable on its paint", () => {
    const muted =
      "--muted-foreground:color-mix(in srgb,var(--accent-foreground)"
    const css = (menuItem: DecorPartStyle) =>
      compileThemeDecor({ dark: { parts: { menuItem } } }, true)
    const paint: DecorPaint[] = [
      {
        type: "linear",
        angle: 180,
        stops: [
          { color: "#3c5e95", at: 0 },
          { color: "#345", at: 100 },
        ],
      },
    ]
    expect(css({ active: { paint } })).toContain(muted)
    // Its own color under it: what goes with that stays.
    expect(css({ hover: { paint } })).not.toContain(muted)
  })

  it("writes a drawing once, however often it is used", () => {
    const paint = [
      {
        type: "art" as const,
        art: "dot",
        at: [0, 0] as [number, number],
        size: [8, 8] as [number, number],
      },
    ]
    const css = compileThemeDecor(
      {
        art: { dot: { box: [8, 8], shapes: [{ d: "M0 0L8 8" }] } },
        light: { parts: { menu: { paint }, dialog: { paint } } },
      },
      false
    )
    expect(css.match(/data:image/g)).toHaveLength(1)
    expect(css.match(/var\(--decor-art-0\)/g)).toHaveLength(2)
  })

  it("lays a cap over the border, its tiles between two ends", () => {
    const css = compileThemeDecor(
      {
        art: { dot: { box: [8, 8], shapes: [{ d: "M0 0L8 8" }] } },
        light: {
          parts: {
            island: {
              cap: {
                art: "dot",
                size: [320, 10],
                overlap: 4,
                behind: { art: "dot", width: 240 },
                end: { art: "dot", width: 64 },
              },
            },
          },
        },
      },
      false
    )
    expect(css).toContain("[data-island-rim]::before{")
    expect(css).toContain("margin-bottom:-0.25rem;height:0.625rem;")
    // The right end is the left one mirrored: a second drawing.
    expect(css).toContain(
      "background-image:var(--decor-art-0),var(--decor-art-1),var(--decor-art-0),var(--decor-art-0);"
    )
    expect(css).toContain("20rem 100%,15rem 100%;")
    expect(css).toContain("round no-repeat,round no-repeat;")
    // No room for a tile where two ends fill the border.
    expect(css).toContain("padding-inline:min(calc(4rem - 0.5px), 50%);")
    // By the selected tab it thins out; over a round corner it droops.
    expect(css).toContain(
      '[data-island-rim="start"]::before{-webkit-mask-image:linear-gradient(270deg,'
    )
    expect(css).toContain(
      '[data-island-rim="end"]::before{-webkit-mask-image:linear-gradient(90deg,'
    )
    expect(css).not.toContain('[data-island-rim="tab"]')
  })

  it("draws an island's inner lines in the color of its edge", () => {
    const css = compileThemeDecor(
      {
        light: { parts: { island: { edge: { color: "rgb(1 2 3)" } } } },
      },
      false
    )
    expect(css).toContain("--island-edge:rgb(1 2 3);")
    expect(css).toContain(
      "--ws-island-line:color-mix(in srgb,rgb(1 2 3) 75%,transparent);"
    )
  })

  it("dresses a notification's buttons and the browser's own scrollbars", () => {
    const css = compileThemeDecor(winter, false)
    expect(css).toContain("[data-sonner-toast] [data-button][data-cancel]")
    expect(css).toContain('[data-decor-part="button"]')
    expect(css).toContain("color:var(--primary-foreground)")
    expect(css).toContain(
      "[data-sonner-toast]{background-color:var(--popover);border-color:var(--border);color:var(--popover-foreground);}"
    )
    // Over the library's own colors, which name the toaster and its theme.
    expect(css).toContain(
      "[data-sonner-toaster][data-sonner-theme] [data-sonner-toast] [data-close-button]{background-color:var(--secondary);"
    )
    expect(css).toMatch(
      /\.scrollbar-thin[^{]*\{scrollbar-color:rgb\([^)]*\) transparent;\}/
    )
    // A theme that leaves buttons alone leaves these alone too.
    expect(compileThemeDecor({ light: { parts: {} } }, false)).not.toContain(
      "sonner"
    )
  })

  it("stops a layer's motion where less is asked for", () => {
    const css = compileThemeDecor(winter, true)
    expect(css).toContain("animation:theme-scene-sway")
    expect(
      css.match(/@media \(prefers-reduced-motion: reduce\)/g)
    ).toHaveLength(
      winter.dark!.scene!.layers.filter((layer) => layer.motion).length
    )
  })
})

describe("compileFrameDecor", () => {
  it.each([false, true])("has the components, not the windows (%s)", (dark) => {
    const css = compileFrameDecor(winter, dark)
    const selectors = rulesOf(css).map((rule) => rule.selectorText)
    for (const selector of selectors) {
      expect(selector).toMatch(/^:root\[data-theme-decor\]/)
      expect(selector).not.toMatch(/island|composer|sidebar|scene|welcome/)
    }
    const all = selectors.join("\n")
    for (const slot of ["input", "select-trigger", "card", "dialog-content"]) {
      expect(all).toContain(`[data-slot="${slot}"]`)
    }
    expect(all).toContain('[data-decor-part="card"]')
    expect(css).not.toMatch(/undefined|NaN/)
    // It goes over with every change of what a frame is told.
    expect(css.length).toBeLessThan(96 * 1024)
  })

  it("paints the kit's scrollbars without turning them off", () => {
    const css = compileFrameDecor(winter, false)
    const [painted, others] = css.split(
      "@supports not selector(::-webkit-scrollbar)"
    )
    expect(painted).toContain(" ::-webkit-scrollbar-thumb{")
    expect(painted).not.toContain("scrollbar-color")
    expect(others).toContain("scrollbar-color:")
  })

  it("is empty for a mode without looks", () => {
    expect(compileFrameDecor({ light: { parts: {} } }, false)).toBe("")
    expect(compileFrameDecor({ light: { parts: {} } }, true)).toBe("")
  })
})

describe("artImage", () => {
  it("encodes what a url() or its string could misread", () => {
    const image = artImage(
      { box: [8, 8], shapes: [{ d: "M0 0L8 8", fill: "rgb(1 2 3 / 50%)" }] },
      "#ffffff",
      "x"
    )
    const [, body] = /^url\("data:image\/svg\+xml,(.*)"\)$/.exec(image)!
    expect(body).not.toMatch(/["#<>]|%(?![0-9A-F]{2})/)
    const svg = new DOMParser().parseFromString(
      decodeURIComponent(body),
      "image/svg+xml"
    )
    expect(svg.querySelector("parsererror")).toBeNull()
    expect(svg.querySelector("path")?.getAttribute("fill")).toBe(
      "rgb(1 2 3 / 50%)"
    )
    expect(svg.querySelector("g")?.getAttribute("transform")).toBe(
      "matrix(-1 0 0 1 8 0)"
    )
  })
})

describe("a gradient in a drawing", () => {
  it("is defined once per shape and in the drawing's own units", () => {
    const image = decodeURIComponent(
      artImage({
        box: [10, 20],
        shapes: [
          { d: "M0 0H4" },
          {
            d: "M0 0H8",
            fill: {
              type: "radial",
              at: [3, 4],
              radius: 6,
              stops: [
                { color: "#fff", at: 0 },
                { color: "#abc", at: 100 },
              ],
            },
          },
        ],
      })
    )
    expect(image).toContain("<radialGradient id='g1'")
    expect(image).toContain("gradientUnits='userSpaceOnUse'")
    expect(image).toContain("cx='3' cy='4' r='6'")
    expect(image).toContain("fill='url(#g1)'")
  })
})

describe("applyThemeDecor", () => {
  it("leaves nothing behind", () => {
    const head = document.head.innerHTML
    applyThemeDecor("a{}")
    applyThemeDecor("b{}")
    expect(document.getElementById(THEME_DECOR_ELEMENT_ID)?.textContent).toBe(
      "b{}"
    )
    expect(document.documentElement.hasAttribute("data-theme-decor")).toBe(true)
    applyThemeDecor("")
    expect(document.head.innerHTML).toBe(head)
    expect(document.documentElement.hasAttribute("data-theme-decor")).toBe(
      false
    )
  })

  it("goes before the user's own CSS", () => {
    applyCustomCss("a{color:red}")
    applyThemeDecor("b{}")
    expect(
      document.getElementById(THEME_DECOR_ELEMENT_ID)?.nextElementSibling?.id
    ).toBe(CUSTOM_CSS_ELEMENT_ID)
  })
})

describe("startParticles", () => {
  const groups = winter.dark!.scene!.particles!
  const failed = vi.fn()
  const run = { moving: true, failed }
  afterEach(() => failed.mockReset())

  function stage(reduced: boolean) {
    const drawn = vi.fn()
    const context = new Proxy({} as Record<string, unknown>, {
      get: (target, key: string) =>
        key === "drawImage" ? drawn : (target[key] ?? (() => {})),
      set: (target, key: string, value) => {
        target[key] = value
        return true
      },
    })
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(
      context as never
    )
    vi.stubGlobal("Path2D", class {})
    vi.stubGlobal("ResizeObserver", undefined)
    vi.stubGlobal("matchMedia", () => ({
      matches: reduced,
      addEventListener() {},
      removeEventListener() {},
    }))
    const frames: FrameRequestCallback[] = []
    vi.stubGlobal("requestAnimationFrame", (run: FrameRequestCallback) =>
      frames.push(run)
    )
    const cancel = vi.fn()
    vi.stubGlobal("cancelAnimationFrame", cancel)
    const canvas = document.createElement("canvas")
    canvas.getBoundingClientRect = () =>
      ({ width: 1600, height: 1000 }) as DOMRect
    return { canvas, drawn, frames, cancel }
  }

  it("runs, and stops when told to", () => {
    const { canvas, drawn, frames, cancel } = stage(false)
    const stop = startParticles(canvas, groups, winter.art!, run)
    expect(frames).toHaveLength(1)
    const first = drawn.mock.calls.length
    frames[0](performance.now() + 40)
    expect(drawn.mock.calls.length).toBeGreaterThan(first)
    cancel.mockClear()
    stop()
    expect(cancel).toHaveBeenCalled()
  })

  it("hands on what goes wrong, at the start and in a frame", () => {
    const { canvas, drawn, frames } = stage(false)
    const wrong = new Error("no such color")
    startParticles(canvas, groups, winter.art!, run)
    expect(failed).not.toHaveBeenCalled()
    drawn.mockImplementation(() => {
      throw wrong
    })
    expect(() => frames[0](performance.now() + 40)).not.toThrow()
    expect(failed).toHaveBeenLastCalledWith(wrong)
    failed.mockReset()
    startParticles(canvas, groups, winter.art!, run)()
    expect(failed).toHaveBeenCalledWith(wrong)
  })

  it("draws a still picture where less motion is asked for", () => {
    const { canvas, drawn, frames } = stage(true)
    startParticles(canvas, groups, winter.art!, run)()
    expect(drawn).toHaveBeenCalled()
    expect(frames).toHaveLength(0)
  })

  it("draws a still picture with a theme's motion turned off", () => {
    const { canvas, drawn, frames } = stage(false)
    startParticles(canvas, groups, winter.art!, { moving: false, failed })()
    expect(drawn).toHaveBeenCalled()
    expect(frames).toHaveLength(0)
  })

  it("pauses while the page is hidden", () => {
    const { canvas, frames } = stage(false)
    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true)
    const stop = startParticles(canvas, groups, winter.art!, run)
    expect(frames).toHaveLength(0)
    hidden.mockReturnValue(false)
    document.dispatchEvent(new Event("visibilitychange"))
    expect(frames).toHaveLength(1)
    stop()
  })

  it("scales the count with the window, within bounds", () => {
    expect(particleCount(100, 1600 * 1000)).toBe(100)
    expect(particleCount(100, 800 * 1000)).toBe(50)
    expect(particleCount(100, 6000 * 4000)).toBe(150)
  })

  it("repeats its randomness for a seed", () => {
    const one = seededRandom(5)
    const two = seededRandom(5)
    expect([one(), one()]).toEqual([two(), two()])
  })
})
