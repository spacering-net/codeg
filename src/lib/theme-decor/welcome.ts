/**
 * What happens on the new conversation page of a theme that dresses it
 * (`decor.welcome`): things fall, stay where they land and get thicker, and
 * the figure is put together part by part.
 *
 * The elements are `components/welcome-stage.tsx`'s and lie behind the page's
 * content, which this only measures. Everything that lies somewhere is one
 * height per column over the outline it lies on: the ground, the edge of what
 * stands on the page, the letters of the title. It is painted on one canvas a
 * few times a second while it grows and then not again; what falls is painted
 * on another at 30 frames a second. All of it stands still while the page is
 * out of sight, and where less motion is asked for there is only the picture
 * of the end.
 */

import {
  drawSprite,
  particleCount,
  seededRandom,
  type DecorRun,
} from "./particles"
import { guarded, onTick } from "./ticker"
import type {
  DecorArt,
  DecorFigurePart,
  DecorPile,
  DecorWelcome,
} from "./types"

/** How often what lies there is painted again while it grows. */
const GROW_MS = 125
/** The page the sizes are given for. */
const REFERENCE = { width: 1160, height: 800 }
/** How long the page takes to clear when the conversation starts. */
export const WELCOME_LEAVE_MS = 1100

const clamp = (value: number, low: number, high: number) =>
  Math.min(high, Math.max(low, value))

/** What the pixels of a theme are multiplied by on a page of this size. */
export function welcomeScale(width: number, height: number): number {
  return clamp(
    Math.min(width / REFERENCE.width, height / REFERENCE.height),
    0.5,
    1.4
  )
}

export interface Box {
  left: number
  top: number
  right: number
  bottom: number
}

const overlaps = (a: Box, b: Box) =>
  a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top

/**
 * Where the figure stands: as large as fits at its place or, further out, at
 * the page's edge, without touching anything in `taken`. `null` where it
 * would have to be too small to look at.
 */
export function placeFigure(
  size: readonly [number, number],
  at: number,
  scale: number,
  page: { width: number; ground: number },
  taken: readonly Box[]
): { left: number; top: number; scale: number } | null {
  const margin = 14
  for (const part of [1.12, 1, 0.88, 0.76, 0.66]) {
    const f = scale * part
    if (f < 0.42) break
    const width = size[0] * f
    const top = page.ground - size[1] * f
    if (top < margin || width + margin * 2 > page.width) continue
    const first = clamp(
      (page.width * at) / 100 - width / 2,
      margin,
      page.width - width - margin
    )
    const edge = at < 50 ? margin : page.width - width - margin
    for (let step = 0; step <= 6; step++) {
      const left = first + ((edge - first) * step) / 6
      const box = { left, top, right: left + width, bottom: page.ground }
      if (!taken.some((other) => overlaps(box, other))) {
        return { left, top, scale: f }
      }
    }
  }
  return null
}

/** Rolling, from 0 to 1, the same every time. */
function relief(seed: number): (x: number) => number {
  const random = seededRandom(seed)
  const waves = [1, 0.55, 0.3].map((height, index) => ({
    height,
    length: (0.8 + random() * 0.5) / 2.3 ** index,
    phase: random() * Math.PI * 2,
  }))
  const total = waves.reduce((sum, { height }) => sum + height, 0)
  return (x) =>
    0.5 +
    waves.reduce(
      (sum, { height, length, phase }) =>
        sum + height * Math.sin(x / length + phase),
      0
    ) /
      (2 * total)
}

/** An outline something can lie on, one value per column. */
export interface Ledge {
  id: string
  left: number
  /** The width of a column. */
  step: number
  /** The outline. */
  top: Float32Array
  /** How high it lies in the end; 0: nothing stays there. */
  most: Float32Array
  /** How high it lies now. */
  height: Float32Array
}

/** Stretches of neighboring columns where something can lie. */
export function runsOf(ledge: Ledge): [first: number, last: number][] {
  const runs: [number, number][] = []
  let first = -1
  for (let i = 0; i <= ledge.most.length; i++) {
    const on = i < ledge.most.length && ledge.most[i] > 0
    if (on && first < 0) first = i
    if (!on && first >= 0) {
      runs.push([first, i - 1])
      first = -1
    }
  }
  return runs
}

/** Something landed on the column at `x`. */
export function land(ledge: Ledge, x: number, amount: number, reach: number) {
  const center = (x - ledge.left) / ledge.step
  const columns = reach / ledge.step
  const from = Math.max(0, Math.ceil(center - columns))
  const to = Math.min(ledge.top.length - 1, Math.floor(center + columns))
  for (let i = from; i <= to; i++) {
    const far = (i - center) / columns
    ledge.height[i] = Math.min(
      ledge.most[i],
      ledge.height[i] + amount * (1 - far * far)
    )
  }
}

/** Brings every column to at least `part` of what it gets to. Answers whether
 *  there is still room. */
export function settle(ledge: Ledge, part: number): boolean {
  let room = false
  for (let i = 0; i < ledge.most.length; i++) {
    const most = ledge.most[i]
    const height = Math.min(most, Math.max(ledge.height[i], most * part))
    ledge.height[i] = height
    if (height < most - 0.05) room = true
  }
  return room
}

function emptyLedge(
  id: string,
  left: number,
  width: number,
  step: number
): Ledge {
  const columns = Math.max(2, Math.floor(width / step) + 1)
  return {
    id,
    left,
    step,
    top: new Float32Array(columns),
    most: new Float32Array(columns),
    height: new Float32Array(columns),
  }
}

/** The upper edge of a box with round corners. */
export function boxLedge(
  id: string,
  box: Box,
  radius: number,
  most: number
): Ledge {
  const round = Math.min(
    radius,
    (box.bottom - box.top) / 2,
    (box.right - box.left) / 2
  )
  // On the round of a corner it slides off.
  const inset = round * 0.42
  const width = box.right - box.left - inset * 2
  const ledge = emptyLedge(id, box.left + inset, width, 2)
  const hills = relief(id.length * 7 + 5)
  for (let i = 0; i < ledge.top.length; i++) {
    const x = i * ledge.step
    const inside = Math.min(x, width - x) + inset
    const down =
      inside >= round
        ? 0
        : round - Math.sqrt(Math.max(0, round ** 2 - (round - inside) ** 2))
    ledge.top[i] = box.top + down
    const ends = Math.min(1, Math.min(x, width - x) / (round + most * 2))
    ledge.most[i] =
      most <= 0
        ? 0
        : Math.max(0.01, most * Math.sqrt(ends) * (0.45 + 0.55 * hills(x / 58)))
  }
  return ledge
}

/**
 * The upper edges in a picture of the title: in each column the first
 * inked pixel, in stretches as level as something can lie on. `inked` is
 * asked for pixels, `scale` of them to one of the page's.
 */
export function inkLedge(
  id: string,
  at: { left: number; top: number; width: number; height: number },
  scale: number,
  inked: (x: number, y: number) => boolean,
  most: number
): Ledge {
  const ledge = emptyLedge(id, at.left, at.width, 1)
  const rows = Math.floor(at.height * scale)
  const columns = ledge.top.length
  for (let i = 0; i < columns; i++) {
    const x = Math.round((i + 0.5) * scale)
    ledge.top[i] = Infinity
    for (let y = 0; y < rows * 0.72; y++) {
      if (inked(x, y)) {
        ledge.top[i] = at.top + y / scale
        break
      }
    }
  }
  const hills = relief(41)
  let first = 0
  for (let i = 1; i <= columns; i++) {
    if (i < columns && Math.abs(ledge.top[i] - ledge.top[i - 1]) <= 1.6) {
      continue
    }
    const length = i - first
    if (length >= 3 && Number.isFinite(ledge.top[first])) {
      // Not as high on a short stroke as on a long one.
      const high = Math.min(most, 1.2 + length * 0.3)
      for (let j = first; j < i; j++) {
        const end = Math.min(j - first, i - 1 - j) + 0.5
        ledge.most[j] =
          high *
          Math.sqrt(Math.min(1, end / (high * 1.1))) *
          (0.6 + 0.4 * hills(j / 13))
      }
    }
    first = i
  }
  for (let i = 0; i < columns; i++) {
    if (!Number.isFinite(ledge.top[i])) ledge.top[i] = at.top + at.height
  }
  return ledge
}

/** Writing whose letters change with their neighbors can't be measured one
 *  by one. */
const JOINED_WRITING = /[\u0590-\u08ff]/

/** The title's letters, painted again to find where they begin. */
function textLedge(
  id: string,
  element: HTMLElement,
  origin: DOMRect,
  most: number
): Ledge | null {
  const text = element.textContent ?? ""
  const rect = element.getBoundingClientRect()
  if (most <= 0 || rect.width < 1 || JOINED_WRITING.test(text)) return null
  const range = document.createRange()
  range.selectNodeContents(element)
  const bounds = range.getBoundingClientRect()
  const scale = 2
  const canvas = document.createElement("canvas")
  canvas.width = Math.ceil(bounds.width * scale) + 2
  canvas.height = Math.ceil(bounds.height * scale) + 2
  const context = canvas.getContext("2d", { willReadFrequently: true })
  if (!context) return null
  context.scale(scale, scale)
  const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT)
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const style = getComputedStyle(node.parentElement ?? element)
    context.font = `${style.fontStyle} ${style.fontWeight} ${style.fontSize} ${style.fontFamily}`
    const metrics = context.measureText("x")
    const ascent = metrics.fontBoundingBoxAscent
    const line = ascent + metrics.fontBoundingBoxDescent
    let offset = 0
    for (const letter of node.textContent ?? "") {
      range.setStart(node, offset)
      offset += letter.length
      range.setEnd(node, offset)
      if (!letter.trim()) continue
      const box = range.getBoundingClientRect()
      context.fillText(
        letter,
        box.left - bounds.left,
        box.top - bounds.top + (ascent * box.height) / line
      )
    }
  }
  const { data, width } = context.getImageData(
    0,
    0,
    canvas.width,
    canvas.height
  )
  return inkLedge(
    id,
    {
      left: bounds.left - origin.left,
      top: bounds.top - origin.top,
      width: bounds.width,
      height: bounds.height,
    },
    scale,
    (x, y) => data[(y * width + Math.min(x, width - 1)) * 4 + 3] > 110,
    most
  )
}

/** The radius of a box's upper corners: its own, or that of what fills it. */
function cornerOf(element: HTMLElement): number {
  const { width } = element.getBoundingClientRect()
  for (const one of [element, ...element.querySelectorAll("*")]) {
    if (Math.abs(one.getBoundingClientRect().width - width) > 4) continue
    const radius = parseFloat(getComputedStyle(one).borderTopLeftRadius)
    if (radius > 0) return radius
  }
  return 0
}

/** Lets nothing of a picture show in a box, with soft edges. */
function clearing({ left, top, right, bottom }: Box, soft: number): string {
  const side = (to: string, from: number, end: number) =>
    `linear-gradient(to ${to}, #000 ${Math.round(from - soft)}px, #0000 ${Math.round(from)}px, #0000 ${Math.round(end)}px, #000 ${Math.round(end + soft)}px)`
  // Two layers add up: clear is only where both are.
  return `${side("right", left, right)}, ${side("bottom", top, bottom)}`
}

interface Flake {
  sprite: HTMLCanvasElement
  size: number
  x: number
  y: number
  speed: number
  sway: number
  rate: number
  phase: number
  angle: number
  spin: number
  opacity: number
  /** Whether it is as near as the page's content, or falls behind it. */
  near: boolean
}

/** A crumb of what lies there. */
interface Crumb {
  x: number
  y: number
  dx: number
  dy: number
  size: number
  life: number
}

export interface WelcomeStage {
  /** How long it has been in sight, in seconds. */
  readonly clock: number
  /** Whether the page is in sight. */
  setRunning: (running: boolean) => void
  /** The conversation starts: what lies on things comes off. Calls `done`
   *  when nothing is left to see. */
  leave: (done: () => void) => void
  /** It didn't start after all: takes back `leave`, whose `done` isn't called
   *  any more. The page may have other elements than before. */
  comeBack: () => void
  stop: () => void
}

export interface WelcomeElements {
  /** Covers the page; its parent holds the content. */
  root: HTMLElement
  /** Holds the landscape. */
  land?: HTMLElement | null
  piles: HTMLCanvasElement
  flakes: HTMLCanvasElement
  figure: HTMLElement | null
}

const EASE_OUT = "cubic-bezier(0.22, 0.7, 0.3, 1)"
const EASE_IN = "cubic-bezier(0.5, 0, 0.85, 0.5)"

/** Starts the page on `elements`, as it is after `since` seconds. */
export function startWelcomeStage(
  { root, land: scenery, piles, flakes: sky, figure }: WelcomeElements,
  welcome: DecorWelcome,
  art: Record<string, DecorArt>,
  { moving, failed }: DecorRun,
  since = 0
): WelcomeStage {
  const page = root.parentElement ?? root
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)")
  const pileContext = piles.getContext("2d")
  const skyContext = sky.getContext("2d")
  const { pile } = welcome
  const parts = welcome.figure?.parts ?? []
  const partElements = parts.map(
    (_, index) =>
      figure?.querySelector<HTMLElement>(`[data-welcome-part="${index}"]`) ??
      null
  )
  const random = seededRandom(9)
  const between = (low: number, high: number) => low + (high - low) * random()

  let width = 0
  let height = 0
  let scale = 1
  let ratio = 1
  let ledges: Ledge[] = []
  let ground: Ledge | null = null
  /** Less than 1 where the ground has to stay lower than it would like. */
  let low = 1
  let flakes: Flake[] = []
  let crumbs: Crumb[] = []
  let place: ReturnType<typeof placeFigure> = null
  let clock = since
  let last = 0
  let grown = 0
  let room = true
  let rest = () => {}
  let layoutFrame = 0
  let running = true
  let leaving = false
  let leaveTimer = 0
  let stopped = false
  let pointer: { x: number; y: number } | null = null
  let gaze = ""
  const shown = parts.map(() => false)
  const nextIdle = parts.map(() => Infinity)

  const still = () => !moving || reduced.matches
  const progress = () =>
    still() || !pile ? 1 : Math.min(1, clock / pile.seconds)

  // ------------------------------------------------------------ what is there

  const within = (element: Element, origin: DOMRect): Box => {
    const rect = element.getBoundingClientRect()
    return {
      left: rect.left - origin.left,
      top: rect.top - origin.top,
      right: rect.right - origin.left,
      bottom: rect.bottom - origin.top,
    }
  }

  const content = () => {
    const title = page.querySelector<HTMLElement>(
      '[data-welcome-ledge="title"]'
    )
    const tip = page.querySelector<HTMLElement>('[data-welcome-ledge="tip"]')
    const dock = page.querySelector<HTMLElement>("[data-bottom-dock]")
    return { title, tip, dock }
  }

  const makeGround = (pile: DecorPile): Ledge => {
    const made = emptyLedge("ground", 0, width + 4, 4)
    const [first, end] = pile.ground.map((value) => value * low)
    const flat = relief(3)
    const high = relief(17)
    const mound = place
      ? {
          x: place.left + ((welcome.figure?.size[0] ?? 0) * place.scale) / 2,
          reach: (welcome.figure?.size[0] ?? 0) * place.scale * 0.9,
        }
      : null
    for (let i = 0; i < made.top.length; i++) {
      const x = i * made.step
      const side = Math.abs(x / width - 0.5) * 2
      const base = first * (0.62 + 0.38 * flat(x / (230 * scale)) + side * 0.2)
      const near = mound
        ? Math.exp(-(((x - mound.x) / mound.reach) ** 2) * 2.2)
        : 0
      made.top[i] = height - base * scale
      made.most[i] =
        (end - first) *
        (0.45 + 0.4 * high(x / (170 * scale)) + side * 0.15 + near * 0.12) *
        scale
    }
    return made
  }

  /** What lay on the same thing lies there still. */
  const carry = (next: Ledge, before: Ledge | null | undefined) => {
    if (before) {
      const shift = before.left - next.left
      const columns = before.height.length
      // Something that grew or shrank did so around its middle or stayed.
      const stretch =
        Math.abs(columns - next.height.length) > 2 || Math.abs(shift) > 2
      for (let i = 0; i < next.height.length; i++) {
        const j = stretch ? Math.round((i / next.height.length) * columns) : i
        next.height[i] = Math.min(next.most[i], before.height[j] ?? 0)
      }
    }
    settle(next, progress())
    return next
  }

  const findLedges = (origin: DOMRect) => {
    if (!pile) return []
    const { title, tip, dock } = content()
    const found: Ledge[] = []
    const old = new Map(ledges.map((ledge) => [ledge.id, ledge]))
    const add = (ledge: Ledge | null) => {
      if (ledge) found.push(carry(ledge, old.get(ledge.id)))
    }
    const box = (id: string, element: HTMLElement, most: number) => {
      const at = within(element, origin)
      if (at.right - at.left < 24 || at.bottom <= at.top) return
      add(boxLedge(id, at, cornerOf(element), most))
    }
    if (title) add(textLedge("title", title, origin, pile.text))
    // Whatever is on top there: something said above the input, or the input.
    const top = dock?.querySelector<HTMLElement>(
      '[data-decor-part="notice"], [data-decor-part="composer-box"]'
    )
    if (dock && top) {
      let above: Element | null = dock.previousElementSibling
      while (above && above.getBoundingClientRect().height < 1) {
        above = above.previousElementSibling
      }
      const gap = above
        ? within(top, origin).top - within(above, origin).bottom
        : Infinity
      box(
        top.dataset.decorPart ?? "dock",
        top,
        Math.max(0, Math.min(pile.ledge, gap - 4))
      )
    }
    if (tip) box("tip", tip, pile.ledge * 0.5)
    return found
  }

  const layout = guarded(() => {
    layoutFrame = 0
    if (stopped || leaving) return
    const origin = root.getBoundingClientRect()
    if (origin.width < 1 || origin.height < 1) return
    const sharp = Math.min(window.devicePixelRatio || 1, 2)
    const resized =
      origin.width !== width || origin.height !== height || sharp !== ratio
    if (resized) {
      width = origin.width
      height = origin.height
      ratio = sharp
      scale = welcomeScale(width, height)
      root.style.setProperty("--welcome-scale", String(scale))
      for (const canvas of [piles, sky]) {
        canvas.width = Math.round(width * ratio)
        canvas.height = Math.round(height * ratio)
      }
      populate()
    }
    makeWay(origin)
    putFigure(origin)
    if (pile) ground = carry(makeGround(pile), ground)
    ledges = findLedges(origin)
    room = true
    paintPiles()
    if (resized || still()) paintSky()
  }, failed)

  const schedule = () => {
    if (!layoutFrame) layoutFrame = requestAnimationFrame(layout)
  }

  /** Keeps the landscape and the ground away from the message input and the
   *  small print under it. */
  const makeWay = (origin: DOMRect) => {
    const { dock } = content()
    const box = dock ? within(dock, origin) : null
    if (scenery) {
      // By the name every engine knows it under.
      scenery.style.setProperty(
        "-webkit-mask-image",
        box ? clearing(box, 36 * scale) : null
      )
    }
    const free = box ? height - box.bottom - 6 : height
    low = clamp(free / ((pile?.ground[1] ?? 1) * 1.15 * scale), 0, 1)
  }

  // --------------------------------------------------------------- the figure

  const putFigure = (origin: DOMRect) => {
    if (!figure || !welcome.figure) return
    const { title, tip, dock } = content()
    const taken: Box[] = []
    for (const [element, space] of [
      [title, 18],
      [dock, 14],
      [tip, 10],
    ] as const) {
      if (!element) continue
      const box = within(element, origin)
      taken.push({
        left: box.left - space,
        top: box.top - space,
        right: box.right + space,
        bottom: box.bottom + space,
      })
    }
    const lies = (pile?.ground[0] ?? 0) * low * scale
    place = placeFigure(
      welcome.figure.size,
      welcome.figure.at,
      scale,
      { width, ground: height - lies * 0.72 },
      taken
    )
    figure.toggleAttribute("data-away", !place)
    if (!place) return
    figure.style.setProperty("--welcome-figure", String(place.scale))
    figure.style.left = `${place.left}px`
    figure.style.top = `${place.top}px`
    gaze = ""
  }

  const animate = (
    element: HTMLElement,
    keyframes: Keyframe[],
    options: KeyframeAnimationOptions
  ) => (element.animate ? element.animate(keyframes, options) : null)

  const enter = (index: number, part: DecorFigurePart) => {
    const element = partElements[index]
    if (!element || !place || !welcome.figure) return
    const [, y, w, h] = part.box
    const [x] = part.box
    const f = place.scale
    const [figureWidth, figureHeight] = welcome.figure.size
    const duration = (part.seconds ?? 0.6) * 1000
    const toSide = x + w / 2 - figureWidth / 2
    if (part.enter === "roll") {
      const side = place.left + (figureWidth * f) / 2 > width / 2 ? 1 : -1
      const away =
        (side > 0 ? width - place.left : place.left + figureWidth * f) + w * f
      const down = Math.max(0, figureHeight - (y + h)) * f
      const hop = down > 4 ? w * f * 0.92 : 0
      const at = (dx: number, dy: number, size: number, turn = 0) =>
        `translate(${side * dx}px, ${dy}px) rotate(${turn}deg) scale(${size})`
      element.style.transformOrigin = "50% 100%"
      animate(
        element,
        [
          { transform: at(away, down, 0.2), easing: EASE_OUT },
          { transform: at(hop, down, 1), offset: hop ? 0.72 : 1 },
          ...(hop
            ? [
                {
                  transform: at(hop, down, 1),
                  offset: 0.76,
                  easing: EASE_OUT,
                },
                {
                  transform: at(hop * 0.4, -h * f * 0.3, 1),
                  offset: 0.89,
                  easing: EASE_IN,
                },
                { transform: at(0, 0, 1) },
              ]
            : []),
        ],
        { duration, fill: "backwards" }
      )?.finished.then(
        () => thud(x + w / 2, y + h * 0.94, w * 0.42, hop > 0),
        () => {}
      )
      const marks = element.querySelector<HTMLElement>("[data-welcome-marks]")
      if (marks) {
        const turns = (-side * away * 360) / (Math.PI * w * f * 0.72)
        animate(
          marks,
          [
            { transform: `rotate(${-turns}deg)`, opacity: 1, easing: EASE_OUT },
            { transform: "none", opacity: 1, offset: hop ? 0.72 : 0.94 },
            { transform: "none", opacity: 0 },
          ],
          { duration, fill: "both" }
        )
      }
      return
    }
    if (part.enter === "drop") {
      const from = -(y + h) * f - Math.max(40, place.top * 0.35)
      animate(
        element,
        [
          {
            transform: `translateY(${from}px) rotate(${toSide < 0 ? -14 : 14}deg)`,
            opacity: 0,
            easing: EASE_IN,
          },
          { opacity: 1, offset: 0.2 },
          { transform: "none", offset: 0.7, easing: EASE_OUT },
          { transform: `translateY(${-h * f * 0.1}px)`, offset: 0.84 },
          { transform: "none" },
        ],
        { duration, fill: "backwards" }
      )?.finished.then(
        () => thud(x + w / 2, y + h * 0.8, w * 0.3, w > 40),
        () => {}
      )
      return
    }
    if (part.enter === "grow") {
      // An arm grows out of the body, a button where it is.
      const middle = Math.abs(toSide) < figureWidth * 0.14
      element.style.transformOrigin = middle
        ? "50% 50%"
        : `${toSide < 0 ? 100 : 0}% 80%`
      animate(
        element,
        [
          { transform: "scale(0)", easing: EASE_OUT },
          { transform: "scale(1.12)", offset: 0.7 },
          { transform: "none" },
        ],
        { duration, fill: "backwards" }
      )
      return
    }
    animate(element, [{ opacity: 0 }, {}], { duration, fill: "backwards" })
  }

  /** Something heavy arrived: it gives a little, and some of it flies up. */
  const thud = (x: number, y: number, reach: number, squash: boolean) => {
    if (stopped || leaving || !place || !figure || still()) return
    const f = place.scale
    if (squash) {
      animate(
        figure,
        [
          { transform: "none" },
          { transform: "scale(1.02, 0.965)", offset: 0.35 },
          { transform: "none" },
        ],
        { duration: 260, easing: "ease-out" }
      )
    }
    if (!pile) return
    for (let i = 0; i < 16; i++) {
      const side = i % 2 ? 1 : -1
      crumbs.push({
        x: place.left + (x + side * reach * between(0.5, 1)) * f,
        y: place.top + y * f,
        dx: side * between(12, 70) * f,
        dy: -between(20, 95) * f,
        size: between(0.8, 2.6) * f,
        life: between(0.5, 1),
      })
    }
  }

  const IDLE: Record<
    NonNullable<DecorFigurePart["idle"]>,
    { every: [number, number]; play: (element: HTMLElement) => void }
  > = {
    blink: {
      every: [2.6, 6.5],
      play: (element) =>
        void animate(
          element,
          [
            { transform: "none" },
            { transform: "scaleY(0.08)", offset: 0.45 },
            { transform: "none" },
          ],
          { duration: 190, easing: "ease-in-out" }
        ),
    },
    puff: {
      every: [4.5, 8],
      play: (element) => {
        const away = element.offsetLeft < element.offsetWidth ? -1 : 1
        const far = element.offsetWidth
        animate(
          element,
          [
            { transform: "scale(0.35)", opacity: 0 },
            { opacity: 1, offset: 0.25 },
            {
              transform: `translate(${away * far * 0.5}px, ${-far * 0.3}px) scale(1.15)`,
              opacity: 0,
            },
          ],
          { duration: 2100, easing: "ease-out" }
        )
      },
    },
    hop: {
      every: [5, 11],
      play: (element) => {
        const up = `translateY(${-element.offsetHeight * 0.22}px)`
        animate(
          element,
          [
            { transform: "none" },
            { transform: up, offset: 0.22 },
            { transform: "none", offset: 0.45 },
            { transform: "none", offset: 0.55 },
            { transform: up, offset: 0.77 },
            { transform: "none" },
          ],
          { duration: 620, easing: "ease-in-out" }
        )
      },
    },
    swing: {
      every: [4, 9],
      play: (element) => {
        element.style.transformOrigin = "50% 0%"
        animate(
          element,
          [
            { transform: "none" },
            { transform: "rotate(5deg)", offset: 0.25 },
            { transform: "rotate(-3.5deg)", offset: 0.6 },
            { transform: "none" },
          ],
          { duration: 1900, easing: "ease-in-out" }
        )
      },
    },
  }

  const showDue = () => {
    parts.forEach((part, index) => {
      if (shown[index] || (!still() && (part.after ?? 0) > clock)) return
      shown[index] = true
      partElements[index]?.setAttribute("data-shown", "")
      // One that came while nobody looked is just there.
      if (!still() && clock - (part.after ?? 0) < 0.5) enter(index, part)
      if (part.idle) {
        nextIdle[index] =
          clock + (part.seconds ?? 0.6) + between(0.4, IDLE[part.idle].every[0])
      }
    })
  }

  const idle = () => {
    parts.forEach((part, index) => {
      const element = partElements[index]
      if (!part.idle || !element || clock < nextIdle[index]) return
      const { every, play } = IDLE[part.idle]
      nextIdle[index] = clock + between(...every)
      if (place) play(element)
    })
  }

  /** Eyes on the pointer when it is near, else on what is being written. */
  const look = () => {
    if (!place || !welcome.figure) return
    const following = parts.filter((part) => part.follow)
    if (following.length === 0) return
    const f = place.scale
    const mean = (pick: (part: DecorFigurePart) => number) =>
      following.reduce((sum, part) => sum + pick(part), 0) / following.length
    const x = place.left + mean(({ box }) => box[0] + box[2] / 2) * f
    const y = place.top + mean(({ box }) => box[1] + box[3] / 2) * f
    let dx = (width / 2 - x) / (width / 2)
    let dy = -0.25
    if (pointer) {
      const px = pointer.x - x
      const py = pointer.y - y
      const far = Math.hypot(px, py)
      if (far < 420) {
        dx = far > 1 ? (px / far) * Math.min(1, far / 60) : 0
        dy = far > 1 ? (py / far) * Math.min(1, far / 60) : 0
      } else {
        dx *= 0.7
      }
    } else {
      dx *= 0.7
    }
    const next = `${dx.toFixed(1)} ${dy.toFixed(1)}`
    if (next === gaze) return
    gaze = next
    parts.forEach((part, index) => {
      const element = partElements[index]
      if (!part.follow || !element) return
      const reach = part.follow * f
      element.style.translate = `${(dx * reach).toFixed(2)}px ${(dy * reach).toFixed(2)}px`
    })
  }

  // ---------------------------------------------------------- what lies there

  const surface = (
    context: CanvasRenderingContext2D,
    ledge: Ledge,
    [first, end]: [number, number],
    drop = 0
  ) => {
    const at = (i: number) =>
      [
        ledge.left + i * ledge.step,
        ledge.top[i] - ledge.height[i] + drop,
      ] as const
    context.moveTo(...at(first))
    for (let i = first + 1; i < end; i++) {
      const [x, y] = at(i)
      const [nx, ny] = at(i + 1)
      context.quadraticCurveTo(x, y, (x + nx) / 2, (y + ny) / 2)
    }
    context.lineTo(...at(end))
  }

  const paintLedge = (ledge: Ledge, pile: DecorPile) => {
    const context = pileContext
    if (!context) return
    for (const run of runsOf(ledge)) {
      const [first, end] = run
      let high = Infinity
      let low = -Infinity
      let thick = 0
      for (let i = first; i <= end; i++) {
        high = Math.min(high, ledge.top[i] - ledge.height[i])
        low = Math.max(low, ledge.top[i])
        thick = Math.max(thick, ledge.height[i])
      }
      if (thick < 0.35) continue
      // A line around it, or white on a pale page would not be seen.
      context.beginPath()
      surface(context, ledge, run)
      context.strokeStyle = pile.shade
      context.lineWidth = 1.8
      context.stroke()
      const fill = context.createLinearGradient(0, high, 0, low + 2)
      fill.addColorStop(0, pile.color)
      fill.addColorStop(0.45, pile.color)
      fill.addColorStop(1, pile.shade)
      context.beginPath()
      surface(context, ledge, run)
      // Its foot goes a little under what it lies on.
      const foot = Math.min(2, thick)
      for (let i = end; i >= first; i--) {
        context.lineTo(ledge.left + i * ledge.step, ledge.top[i] + foot)
      }
      context.closePath()
      context.fillStyle = fill
      context.fill()
      if (pile.light && thick > 1.5) {
        context.beginPath()
        surface(context, ledge, run, 0.5)
        context.strokeStyle = pile.light
        context.lineWidth = 0.9
        context.stroke()
      }
    }
  }

  const glints = Array.from({ length: 30 }, () => ({
    x: random(),
    down: 5 + random() * 46,
    size: 0.7 + random() * 1.1,
  }))

  const paintGround = (ledge: Ledge, pile: DecorPile) => {
    const context = pileContext
    if (!context) return
    const run: [number, number] = [0, ledge.top.length - 1]
    let high = height
    for (let i = 0; i < ledge.top.length; i++) {
      high = Math.min(high, ledge.top[i] - ledge.height[i])
    }
    const area = (drop: number) => {
      context.beginPath()
      surface(context, ledge, run, drop)
      context.lineTo(width + 8, height + 2)
      context.lineTo(-8, height + 2)
      context.closePath()
    }
    const fill = context.createLinearGradient(0, high, 0, height + 6)
    fill.addColorStop(0, pile.color)
    fill.addColorStop(0.3, pile.color)
    fill.addColorStop(1, pile.shade)
    area(0)
    context.fillStyle = fill
    context.fill()
    // Folds: the same line again, deeper and fainter.
    context.fillStyle = pile.shade
    for (const [drop, alpha] of [
      [9, 0.16],
      [21, 0.18],
      [36, 0.2],
    ]) {
      context.globalAlpha = alpha
      area(drop * scale)
      context.fill()
    }
    context.globalAlpha = 1
    if (!pile.light) return
    context.beginPath()
    surface(context, ledge, run, 0.7)
    context.strokeStyle = pile.light
    context.lineWidth = 1.4
    context.stroke()
    context.fillStyle = pile.light
    for (const { x, down, size } of glints) {
      const i = Math.floor(x * (ledge.top.length - 1))
      const y = ledge.top[i] - ledge.height[i] + down * scale
      if (y > height - 3) continue
      context.globalAlpha = 0.85
      context.beginPath()
      context.arc(x * width, y, size, 0, Math.PI * 2)
      context.fill()
    }
    context.globalAlpha = 1
  }

  const paintPiles = () => {
    if (!pileContext) return
    pileContext.setTransform(1, 0, 0, 1, 0, 0)
    pileContext.clearRect(0, 0, piles.width, piles.height)
    if (!pile) return
    pileContext.setTransform(ratio, 0, 0, ratio, 0, 0)
    if (ground) paintGround(ground, pile)
    for (const ledge of ledges) paintLedge(ledge, pile)
  }

  // --------------------------------------------------------------- what falls

  const populate = () => {
    const seeded = seededRandom(33)
    const pick = (low: number, high: number) => low + (high - low) * seeded()
    flakes = []
    for (const group of welcome.particles ?? []) {
      const sprites = group.art
        .map(
          (name) =>
            art[name] &&
            drawSprite(
              art[name],
              group.color ?? "#ffffff",
              group.size[1] * ratio
            )
        )
        .filter((sprite) => sprite !== null && sprite !== undefined)
      if (sprites.length === 0) continue
      const total = particleCount(group.count, width * height)
      for (let index = 0; index < total; index++) {
        const size = seeded() ** 1.6
        const spin = group.spin ?? 0
        flakes.push({
          sprite: sprites[Math.floor(seeded() * sprites.length)],
          size: group.size[0] + (group.size[1] - group.size[0]) * size,
          x: seeded() * width,
          y: seeded() * height * 0.94,
          speed: group.speed[0] + (group.speed[1] - group.speed[0]) * size,
          sway: (group.sway ?? 0) * pick(0.4, 1),
          rate: pick(0.2, 0.6),
          phase: seeded() * Math.PI * 2,
          angle: seeded() * Math.PI * 2,
          spin: (pick(-spin, spin) * Math.PI) / 180,
          opacity: pick(group.opacity[0], group.opacity[1]),
          near: seeded() < 0.5,
        })
      }
    }
  }

  /** The surface under `x`, or `Infinity` beside it. */
  const under = (ledge: Ledge, x: number) => {
    const i = Math.round((x - ledge.left) / ledge.step)
    if (i < 0 || i >= ledge.top.length || ledge.most[i] <= 0) return Infinity
    return ledge.top[i] - ledge.height[i]
  }

  const fall = (elapsed: number) => {
    // A breath of wind, now this way, now that.
    const wind =
      (Math.sin(clock * 0.13) + Math.sin(clock * 0.31 + 2)) * 7 * scale
    for (const flake of flakes) {
      const before = flake.y
      flake.y += flake.speed * elapsed
      flake.x += wind * elapsed * (0.5 + flake.size / 16)
      const x =
        flake.x + Math.sin(clock * flake.rate + flake.phase) * flake.sway
      let landed: Ledge | null = null
      if (flake.near) {
        for (const ledge of ledges) {
          const y = under(ledge, x)
          if (before <= y && flake.y > y) landed = ledge
        }
      }
      if (!landed && ground && flake.y > under(ground, x)) landed = ground
      if (!landed && flake.y < height + flake.size) continue
      if (landed && !leaving) {
        const onGround = landed === ground
        land(
          landed,
          x,
          (onGround ? 2.4 : 1.5) * scale,
          (onGround ? 26 : 9) * scale
        )
      }
      flake.y = -flake.size - random() * 30
      flake.x = random() * width
    }
    if (crumbs.length > 0) {
      for (const crumb of crumbs) {
        crumb.dy += 260 * elapsed
        crumb.x += crumb.dx * elapsed
        crumb.y += crumb.dy * elapsed
        crumb.life -= elapsed
      }
      crumbs = crumbs.filter(
        ({ life, y }) => life > 0 && y < height - 4 * scale
      )
    }
  }

  const paintSky = () => {
    if (!skyContext) return
    skyContext.setTransform(1, 0, 0, 1, 0, 0)
    skyContext.clearRect(0, 0, sky.width, sky.height)
    for (const flake of flakes) {
      const { size } = flake
      const x =
        flake.x + Math.sin(clock * flake.rate + flake.phase) * flake.sway
      const turn = flake.angle + clock * flake.spin
      const cos = Math.cos(turn) * ratio
      const sin = Math.sin(turn) * ratio
      skyContext.setTransform(cos, sin, -sin, cos, x * ratio, flake.y * ratio)
      skyContext.globalAlpha = flake.opacity
      skyContext.drawImage(flake.sprite, -size / 2, -size / 2, size, size)
    }
    if (pile && crumbs.length > 0) {
      skyContext.setTransform(ratio, 0, 0, ratio, 0, 0)
      skyContext.fillStyle = pile.color
      for (const { x, y, size, life } of crumbs) {
        skyContext.globalAlpha = Math.min(1, life * 2.5)
        skyContext.beginPath()
        skyContext.arc(x, y, size, 0, Math.PI * 2)
        skyContext.fill()
      }
    }
    skyContext.globalAlpha = 1
  }

  // --------------------------------------------------------------- the clock

  const step = guarded((now: number) => {
    const since = now - last
    last = now
    // After a pause they go on from where they were.
    const elapsed = Math.min(since, 100) / 1000
    clock += elapsed
    fall(elapsed)
    if (!leaving) {
      showDue()
      idle()
      look()
      if (room && now - grown > GROW_MS) {
        grown = now
        const part = progress()
        room = false
        for (const ledge of ground ? [ground, ...ledges] : ledges) {
          if (settle(ledge, part)) room = true
        }
        paintPiles()
      }
    }
    paintSky()
  }, failed)

  const update = guarded(() => {
    rest()
    rest = () => {}
    if (stopped || document.hidden || !running) return
    if (still()) {
      showDue()
      schedule()
      return
    }
    last = performance.now()
    rest = onTick(step)
  }, failed)

  const onPointer = (event: PointerEvent) => {
    const origin = root.getBoundingClientRect()
    pointer = {
      x: event.clientX - origin.left,
      y: event.clientY - origin.top,
    }
  }

  const observer =
    typeof ResizeObserver === "undefined" ? null : new ResizeObserver(schedule)
  const watch = () => {
    observer?.disconnect()
    const { title, tip, dock } = content()
    for (const element of [root, title, tip, dock, dock?.parentElement]) {
      if (element) observer?.observe(element)
    }
  }
  watch()
  for (const element of partElements) element?.removeAttribute("data-shown")
  layout()
  update()
  // The title is measured by its letters, so in the font it ends up in.
  void document.fonts?.ready.then(schedule)
  page.addEventListener("scroll", schedule, { capture: true, passive: true })
  document.addEventListener("visibilitychange", update)
  reduced.addEventListener("change", update)
  if (parts.some((part) => part.follow)) {
    window.addEventListener("pointermove", onPointer, { passive: true })
  }

  const stop = () => {
    stopped = true
    rest()
    window.clearTimeout(leaveTimer)
    cancelAnimationFrame(layoutFrame)
    observer?.disconnect()
    page.removeEventListener("scroll", schedule, { capture: true })
    document.removeEventListener("visibilitychange", update)
    reduced.removeEventListener("change", update)
    window.removeEventListener("pointermove", onPointer)
    // The memory of a canvas is given back with its size.
    for (const canvas of [piles, sky]) canvas.width = canvas.height = 0
    flakes = []
    ledges = []
    ground = null
  }

  return {
    get clock() {
      return clock
    },
    setRunning(next) {
      if (next === running) return
      running = next
      if (running) schedule()
      update()
    },
    leave: guarded((done) => {
      if (leaving || stopped) return
      leaving = true
      if (still() || !running || document.hidden) {
        done()
        return
      }
      for (const ledge of ledges) {
        // As much as lay there, in lumps.
        for (const [first, end] of runsOf(ledge)) {
          for (let i = first; i <= end; i += 5 / ledge.step) {
            const at = Math.round(i)
            const lump = ledge.height[at]
            if (!(lump > 0.8)) continue
            crumbs.push({
              x: ledge.left + at * ledge.step + between(-2, 2),
              y: ledge.top[at] - lump * random(),
              dx: between(-26, 26),
              dy: between(-46, 20),
              size: between(0.9, Math.min(4.4, 1.2 + lump * 0.3)),
              life: between(0.6, 1.1),
            })
          }
        }
      }
      ledges = []
      paintPiles()
      leaveTimer = window.setTimeout(done, WELCOME_LEAVE_MS)
    }, failed),
    comeBack() {
      if (!leaving || stopped) return
      leaving = false
      window.clearTimeout(leaveTimer)
      watch()
      layout()
    },
    stop,
  }
}
