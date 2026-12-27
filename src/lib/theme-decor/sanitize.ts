/**
 * Checks a theme's `decor` before any of it is used: the same rules as the
 * manifest's (`codeg_extension::manifest::theme_decor`), again here because
 * the first-paint cache and an older or remote backend are also sources.
 *
 * All or nothing for what is known: one value outside the rules and the decor
 * is refused, so the theme shows its plain colors rather than half a look. A
 * field or a part this Codeg does not know is left out and told, so a pack
 * made for a newer one still shows the rest.
 */

import { EXTENSION_THEME_VALUE_MAX_LEN } from "@/lib/appearance-script"
import { byteLengthOf } from "@/lib/custom-style"
import {
  DECOR_COLOR_SOURCE,
  DECOR_LIMITS,
  DECOR_PARTS,
  type ThemeDecor,
} from "./types"

/** Why a decor is refused: where, and the rule. */
export class DecorError extends Error {
  constructor(
    readonly pointer: string,
    readonly reason: string
  ) {
    super(`${pointer || "/"}: ${reason}`)
    this.name = "DecorError"
  }
}

/** `ignored` takes the places of the fields nobody knows. */
type Check = (value: unknown, at: string, ignored: string[]) => void
type Field = { check: Check; required?: boolean }

const COLOR_RE = new RegExp(DECOR_COLOR_SOURCE)
const ID_RE = /^[a-z0-9][a-z0-9-]{0,63}$/
/** Path commands, numbers and separators: nothing that could end the
 *  attribute it is written into. */
const PATH_RE = /^[Mm][MmLlHhVvCcSsQqTtAaZz0-9., +-]*$/

function fail(at: string, reason: string): never {
  throw new DecorError(at, reason)
}

const color: Check = (value, at) => {
  if (
    typeof value !== "string" ||
    value.length > EXTENSION_THEME_VALUE_MAX_LEN ||
    !COLOR_RE.test(value)
  ) {
    fail(
      at,
      "expected a color: #rgb, #rrggbb, #rrggbbaa, or a complete rgb(), hsl() or oklch() of numbers"
    )
  }
}

const number =
  (min: number, max: number): Check =>
  (value, at) => {
    if (
      typeof value !== "number" ||
      !Number.isFinite(value) ||
      value < min ||
      value > max
    ) {
      fail(at, `expected a number from ${min} to ${max}`)
    }
  }

const oneOf =
  (values: readonly string[]): Check =>
  (value, at) => {
    if (typeof value !== "string" || !values.includes(value)) {
      fail(at, `expected one of ${values.join(", ")}`)
    }
  }

const flag: Check = (value, at) => {
  if (typeof value !== "boolean") fail(at, "expected true or false")
}

const pathData: Check = (value, at) => {
  if (
    typeof value !== "string" ||
    value.length > DECOR_LIMITS.pathLength ||
    !PATH_RE.test(value)
  ) {
    fail(at, "expected SVG path data")
  }
}

const list =
  (item: Check, min: number, max: number): Check =>
  (value, at, ignored) => {
    if (!Array.isArray(value) || value.length < min || value.length > max) {
      fail(at, `expected a list of ${min} to ${max} items`)
    }
    value.forEach((entry, index) => item(entry, `${at}/${index}`, ignored))
  }

const tuple =
  (...items: Check[]): Check =>
  (value, at, ignored) => {
    if (!Array.isArray(value) || value.length !== items.length) {
      fail(at, `expected a list of ${items.length} items`)
    }
    items.forEach((item, index) =>
      item(value[index], `${at}/${index}`, ignored)
    )
  }

/** `[min, max]`, in order. */
const range =
  (min: number, max: number): Check =>
  (value, at, ignored) => {
    tuple(number(min, max), number(min, max))(value, at, ignored)
    const [low, high] = value as [number, number]
    if (low > high) fail(at, "expected the smaller number first")
  }

function record(value: unknown, at: string): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    fail(at, "expected an object")
  }
  return value as Record<string, unknown>
}

function ignore(at: string, key: string, ignored: string[]) {
  if (ignored.length >= DECOR_LIMITS.ignored) return
  const segment = key.slice(0, 64).replace(/~/g, "~0").replace(/\//g, "~1")
  ignored.push(`${at}/${segment}`)
}

const object =
  (fields: Record<string, Field>): Check =>
  (value, at, ignored) => {
    const source = record(value, at)
    for (const key of Object.keys(source)) {
      if (Object.prototype.hasOwnProperty.call(fields, key)) {
        fields[key].check(source[key], `${at}/${key}`, ignored)
      } else {
        ignore(at, key, ignored)
      }
    }
    for (const [key, field] of Object.entries(fields)) {
      if (
        field.required &&
        !Object.prototype.hasOwnProperty.call(source, key)
      ) {
        fail(`${at}/${key}`, "missing field")
      }
    }
  }

const need = (check: Check): Field => ({ check, required: true })
const may = (check: Check): Field => ({ check })

const stops = list(
  object({ color: need(color), at: need(number(0, 100)) }),
  2,
  DECOR_LIMITS.stops
)

const unit = number(-4096, 8192)
const linearInk = object({
  type: need(oneOf(["linear"])),
  from: need(tuple(unit, unit)),
  to: need(tuple(unit, unit)),
  stops: need(stops),
})
const radialInk = object({
  type: need(oneOf(["radial"])),
  at: need(tuple(unit, unit)),
  radius: need(number(0.1, 8192)),
  stops: need(stops),
})
/** A color, or a gradient in the drawing's own units. */
const ink: Check = (value, at, ignored) => {
  if (!value || typeof value !== "object") return color(value, at, ignored)
  const type = record(value, at).type
  if (type === "linear") linearInk(value, at, ignored)
  else if (type === "radial") radialInk(value, at, ignored)
  else fail(`${at}/type`, "expected one of linear, radial")
}

/** The checks that depend on which drawings there are. */
function grammar(drawings: ReadonlySet<string>) {
  const artRef: Check = (value, at) => {
    if (typeof value !== "string" || !drawings.has(value)) {
      fail(at, "expected the name of a drawing in art")
    }
  }
  const percent = number(-50, 150)
  const linear = object({
    type: need(oneOf(["linear"])),
    angle: need(number(0, 360)),
    stops: need(stops),
  })
  const radial = object({
    type: need(oneOf(["radial"])),
    at: need(tuple(percent, percent)),
    size: need(tuple(number(1, 200), number(1, 200))),
    stops: need(stops),
  })
  const artPaint = (maxSize: number) =>
    object({
      type: need(oneOf(["art"])),
      art: need(artRef),
      at: need(tuple(number(0, 100), number(0, 100))),
      size: need(tuple(number(1, maxSize), number(1, maxSize))),
      color: may(color),
      repeat: may(oneOf(["x", "y", "both"])),
      flip: may(oneOf(["x", "y", "both"])),
    })
  const paint =
    (maxSize: number): Check =>
    (value, at, ignored) => {
      const type = record(value, at).type
      if (type === "linear") linear(value, at, ignored)
      else if (type === "radial") radial(value, at, ignored)
      else if (type === "art") artPaint(maxSize)(value, at, ignored)
      else fail(`${at}/type`, "expected one of linear, radial, art")
    }
  const look: Record<string, Field> = {
    paint: may(list(paint(320), 0, DECOR_LIMITS.paints)),
    shadow: may(
      list(
        object({
          color: need(color),
          x: may(number(-24, 24)),
          y: may(number(-24, 24)),
          blur: may(number(0, 64)),
          spread: may(number(-24, 12)),
          inset: may(flag),
        }),
        0,
        DECOR_LIMITS.shadows
      )
    ),
  }
  const states: Record<string, Field> = {
    ...look,
    hover: may(object(look)),
    active: may(object(look)),
  }
  const edge = may(
    object({
      color: need(color),
      gradient: may(linear),
      width: may(number(0.5, 3)),
    })
  )
  const cap = may(
    object({
      art: need(artRef),
      color: may(color),
      size: need(tuple(number(8, 1280), number(2, 24))),
      overlap: may(number(0, 12)),
      behind: may(object({ art: need(artRef), width: need(number(8, 1280)) })),
      end: may(object({ art: need(artRef), width: need(number(4, 160)) })),
    })
  )
  const parts: Record<string, Field> = {}
  for (const part of DECOR_PARTS) {
    parts[part] = may(
      object(
        part === "composer" || part === "island"
          ? { ...states, edge, cap }
          : states
      )
    )
  }
  const particles = object({
    art: need(list(artRef, 1, 8)),
    color: may(color),
    count: need(number(1, DECOR_LIMITS.particles)),
    size: need(range(1, 48)),
    speed: need(range(2, 160)),
    sway: may(number(0, 80)),
    spin: may(number(0, 120)),
    opacity: need(range(0, 1)),
  })
  const scene = object({
    layers: need(
      list(
        object({
          paint: need(list(paint(3200), 1, DECOR_LIMITS.paints)),
          opacity: may(number(0, 1)),
          motion: may(oneOf(["sway", "glow"])),
          period: may(number(4, 120)),
        }),
        0,
        DECOR_LIMITS.sceneLayers
      )
    ),
    particles: may(list(particles, 0, DECOR_LIMITS.particleGroups)),
    islandOpacity: may(number(0.6, 1)),
  })
  const pixels = number(-480, 480)
  const welcome = object({
    sky: may(list(paint(3200), 0, DECOR_LIMITS.paints)),
    backdrop: may(
      list(
        object({
          art: need(artRef),
          color: may(color),
          height: need(number(8, 800)),
          bottom: may(number(-200, 400)),
          opacity: may(number(0, 1)),
        }),
        0,
        DECOR_LIMITS.backdrops
      )
    ),
    pile: may(
      object({
        color: need(color),
        shade: need(color),
        light: may(color),
        ground: need(range(0, 160)),
        ledge: need(number(0, 24)),
        text: need(number(0, 12)),
        seconds: need(number(5, 180)),
      })
    ),
    particles: may(list(particles, 0, DECOR_LIMITS.particleGroups)),
    figure: may(
      object({
        size: need(tuple(number(16, 480), number(16, 480))),
        at: need(number(0, 100)),
        parts: need(
          list(
            object({
              art: need(artRef),
              box: need(tuple(pixels, pixels, number(1, 480), number(1, 480))),
              after: may(number(0, 120)),
              enter: may(oneOf(["roll", "drop", "grow", "fade"])),
              seconds: may(number(0.1, 20)),
              marks: may(artRef),
              idle: may(oneOf(["blink", "puff", "hop", "swing"])),
              follow: may(number(0, 12)),
            }),
            1,
            DECOR_LIMITS.figureParts
          )
        ),
      })
    ),
  })
  const mode = object({
    scene: may(scene),
    welcome: may(welcome),
    parts: may(object(parts)),
  })
  type Counted = { particles?: { count: number }[] }
  return (value: unknown, at: string, ignored: string[]) => {
    mode(value, at, ignored)
    for (const where of ["scene", "welcome"] as const) {
      const groups =
        (value as Partial<Record<string, Counted>>)[where]?.particles ?? []
      if (
        groups.reduce((sum, { count }) => sum + count, 0) >
        DECOR_LIMITS.particles
      ) {
        fail(
          `${at}/${where}/particles`,
          `more than ${DECOR_LIMITS.particles} particles`
        )
      }
    }
  }
}

/**
 * Throws a {@link DecorError} for the first value outside the rules. Answers
 * the places of what this Codeg does not know and leaves out
 * (`check_theme_decor`), as JSON pointers.
 */
export function checkThemeDecor(value: unknown): string[] {
  const ignored: string[] = []
  const source = record(value, "")
  const text = JSON.stringify(source)
  if (byteLengthOf(text) > DECOR_LIMITS.bytes) {
    fail("", `larger than ${DECOR_LIMITS.bytes} bytes`)
  }
  for (const key of Object.keys(source)) {
    if (!["art", "light", "dark"].includes(key)) {
      ignore("", key, ignored)
    }
  }
  const art = source.art === undefined ? {} : record(source.art, "/art")
  const names = Object.keys(art)
  if (names.length > DECOR_LIMITS.drawings) {
    fail("/art", `more than ${DECOR_LIMITS.drawings} drawings`)
  }
  const drawing = object({
    box: need(tuple(number(1, 4096), number(1, 4096))),
    shapes: need(
      list(
        object({
          d: need(pathData),
          fill: may(ink),
          stroke: may(color),
          strokeWidth: may(number(0, 64)),
          opacity: may(number(0, 1)),
        }),
        1,
        DECOR_LIMITS.shapes
      )
    ),
  })
  for (const name of names) {
    if (!ID_RE.test(name)) {
      fail(`/art/${name}`, "expected a name like snow-flake")
    }
    drawing(art[name], `/art/${name}`, ignored)
  }
  const mode = grammar(new Set(names))
  if (source.light !== undefined) mode(source.light, "/light", ignored)
  if (source.dark !== undefined) mode(source.dark, "/dark", ignored)
  return ignored
}

/** The decor when all of it that is known is within the rules, else `null`.
 *  Nothing reads the rest. */
export function sanitizeThemeDecor(value: unknown): ThemeDecor | null {
  if (value === undefined || value === null) return null
  try {
    const ignored = checkThemeDecor(value)
    if (ignored.length > 0) {
      console.warn(
        "[Theme] decor: left out what this Codeg does not know:",
        ignored.join(", ")
      )
    }
    return value as ThemeDecor
  } catch (error) {
    if (error instanceof DecorError) {
      console.warn("[Theme] decor refused:", error.message)
      return null
    }
    throw error
  }
}
