/**
 * The falling particles of a theme's scene, on one canvas.
 *
 * Cheap on purpose: every drawing is rendered once into a small sprite and
 * then only copied, at 30 frames a second, on a canvas of at most 1.5 device
 * pixels a pixel, and nothing here causes layout. It stops while the page is
 * hidden and, where less motion is asked for, stands still.
 */

import { guarded, onTick } from "./ticker"
import type { DecorArt, DecorInk, DecorParticles } from "./types"

const MAX_PIXEL_RATIO = 1.5
/** The window the counts are given for. */
const REFERENCE_AREA = 1600 * 1000

interface Particle {
  sprite: HTMLCanvasElement
  /** Of the window's width; the sway is added when drawn. */
  x: number
  y: number
  size: number
  speed: number
  sway: number
  swayRate: number
  phase: number
  angle: number
  spin: number
  opacity: number
}

/** A pseudo-random source with a fixed seed, so the still picture is the
 *  same every time. */
export function seededRandom(seed: number): () => number {
  let state = seed >>> 0
  return () => {
    state = (state + 0x6d2b79f5) >>> 0
    let t = state
    t = Math.imul(t ^ (t >>> 15), t | 1)
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

/** A shape's fill on a canvas. */
function fillStyle(
  context: CanvasRenderingContext2D,
  fill: string | DecorInk
): string | CanvasGradient {
  if (typeof fill === "string") return fill
  const gradient =
    fill.type === "linear"
      ? context.createLinearGradient(...fill.from, ...fill.to)
      : context.createRadialGradient(...fill.at, 0, ...fill.at, fill.radius)
  for (const { color, at } of fill.stops) gradient.addColorStop(at / 100, color)
  return gradient
}

export function drawSprite(
  art: DecorArt,
  ink: string,
  pixels: number
): HTMLCanvasElement | null {
  const [width, height] = art.box
  const scale = pixels / Math.max(width, height)
  const canvas = document.createElement("canvas")
  canvas.width = canvas.height = Math.max(1, Math.ceil(pixels))
  const context = canvas.getContext("2d")
  if (!context) return null
  context.translate(
    (canvas.width - width * scale) / 2,
    (canvas.height - height * scale) / 2
  )
  context.scale(scale, scale)
  context.lineCap = context.lineJoin = "round"
  for (const shape of art.shapes) {
    const path = new Path2D(shape.d)
    const stroked = shape.stroke !== undefined || shape.strokeWidth
    context.globalAlpha = shape.opacity ?? 1
    if (shape.fill !== undefined || !stroked) {
      context.fillStyle = fillStyle(context, shape.fill ?? ink)
      context.fill(path)
    }
    if (stroked) {
      context.strokeStyle = shape.stroke ?? ink
      context.lineWidth = shape.strokeWidth ?? 1
      context.stroke(path)
    }
  }
  return canvas
}

/** How many of a group to show in a window of this area. */
export function particleCount(count: number, area: number): number {
  // Never more than half as many again as the theme says, however large the
  // window.
  return Math.round(count * Math.min(1.5, Math.max(0.2, area / REFERENCE_AREA)))
}

/** How something of a theme runs. */
export interface DecorRun {
  /** `false`: the user turned a theme's motion off. It stands still then, as
   *  where the system asks for less motion. */
  moving: boolean
  /** Gets what goes wrong painting it; the caller does not. */
  failed: (error: unknown) => void
}

/** Starts the particles on `canvas`; the answer stops them. */
export function startParticles(
  canvas: HTMLCanvasElement,
  groups: DecorParticles[],
  art: Record<string, DecorArt>,
  { moving, failed }: DecorRun
): () => void {
  const context = canvas.getContext("2d")
  if (!context) return () => {}
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)")
  let width = 0
  let height = 0
  let ratio = 1
  let particles: Particle[] = []
  let rest = () => {}
  let last = 0
  let clock = 0

  const populate = () => {
    const random = seededRandom(20)
    const between = (low: number, high: number) => low + (high - low) * random()
    particles = []
    for (const group of groups) {
      const sprites: HTMLCanvasElement[] = []
      for (const name of group.art) {
        const sprite =
          art[name] &&
          drawSprite(art[name], group.color ?? "#ffffff", group.size[1] * ratio)
        if (sprite) sprites.push(sprite)
      }
      if (sprites.length === 0) continue
      const total = particleCount(group.count, width * height)
      for (let index = 0; index < total; index++) {
        // Squared: more small ones, far away, than large ones.
        const near = random() ** 2
        const spin = group.spin ?? 0
        particles.push({
          sprite: sprites[Math.floor(random() * sprites.length)],
          x: random(),
          y: random(),
          size: group.size[0] + (group.size[1] - group.size[0]) * near,
          speed: group.speed[0] + (group.speed[1] - group.speed[0]) * near,
          sway: (group.sway ?? 0) * between(0.4, 1),
          swayRate: between(0.15, 0.45),
          phase: random() * Math.PI * 2,
          angle: random() * Math.PI * 2,
          spin: (between(-spin, spin) * Math.PI) / 180,
          opacity: between(group.opacity[0], group.opacity[1]),
        })
      }
    }
  }

  const draw = () => {
    context.setTransform(1, 0, 0, 1, 0, 0)
    context.clearRect(0, 0, canvas.width, canvas.height)
    for (const particle of particles) {
      const { size } = particle
      const travel = height + size * 2
      const y = ((particle.y * travel + clock * particle.speed) % travel) - size
      const x =
        particle.x * width +
        Math.sin(clock * particle.swayRate + particle.phase) * particle.sway
      const turn = particle.angle + clock * particle.spin
      const cos = Math.cos(turn) * ratio
      const sin = Math.sin(turn) * ratio
      context.setTransform(cos, sin, -sin, cos, x * ratio, y * ratio)
      context.globalAlpha = particle.opacity
      context.drawImage(particle.sprite, -size / 2, -size / 2, size, size)
    }
  }

  const step = guarded((now: number) => {
    const elapsed = now - last
    last = now
    // After a pause (a hidden page, a busy window) they go on from where
    // they were instead of jumping.
    clock += Math.min(elapsed, 100) / 1000
    draw()
  }, failed)

  const update = guarded(() => {
    rest()
    rest = () => {}
    if (document.hidden) return
    if (!moving || reduced.matches) {
      draw()
      return
    }
    last = performance.now()
    rest = onTick(step)
  }, failed)

  const resize = guarded(() => {
    const rect = canvas.getBoundingClientRect()
    const nextRatio = Math.min(window.devicePixelRatio || 1, MAX_PIXEL_RATIO)
    if (rect.width === width && rect.height === height && nextRatio === ratio) {
      return
    }
    const first = particles.length === 0
    const grown = rect.width * rect.height
    const before = width * height
    width = rect.width
    height = rect.height
    const sharper = nextRatio !== ratio
    ratio = nextRatio
    canvas.width = Math.max(1, Math.round(width * ratio))
    canvas.height = Math.max(1, Math.round(height * ratio))
    // Positions are fractions of the window, so a small change keeps them.
    if (
      first ||
      sharper ||
      before === 0 ||
      grown / before > 1.2 ||
      grown / before < 0.8
    ) {
      populate()
    }
    draw()
  }, failed)

  resize()
  update()
  const observer =
    typeof ResizeObserver === "undefined" ? null : new ResizeObserver(resize)
  observer?.observe(canvas)
  document.addEventListener("visibilitychange", update)
  reduced.addEventListener("change", update)
  return () => {
    rest()
    observer?.disconnect()
    document.removeEventListener("visibilitychange", update)
    reduced.removeEventListener("change", update)
  }
}
