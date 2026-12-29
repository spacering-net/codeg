// Writes extensions/theme-winter: its manifest, and its drawings, which are
// made here (snowflakes, frost, drifts, ice), all of them original geometry.
//
//   node extensions/scripts/theme-winter.mjs
//   node extensions/scripts/theme-winter.mjs --check   # writes nothing, fails
//                                                      # if the files differ
//
// Same input, same files: the randomness is seeded.

import {
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs"
import { welcomePage } from "./theme-winter-welcome.mjs"

const PACK = new URL("../theme-winter/", import.meta.url)
const DRAWINGS = new URL("drawings/", PACK)

// ---------------------------------------------------------------- geometry

function seeded(seed) {
  let state = seed >>> 0
  return () => {
    state = (state + 0x6d2b79f5) >>> 0
    let t = state
    t = Math.imul(t ^ (t >>> 15), t | 1)
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}
const r1 = (n) => String(Math.round(n * 10) / 10 + 0)
const line = (x1, y1, x2, y2) => `M${r1(x1)} ${r1(y1)}L${r1(x2)} ${r1(y2)}`
const rad = (deg) => (deg * Math.PI) / 180

/** Six arms alike. `arm(draw)` draws one along +x from the center; `draw`
 *  takes a segment in the arm's own coordinates. */
function sixfold(center, arm) {
  let d = ""
  for (let k = 0; k < 6; k++) {
    const cos = Math.cos(rad(k * 60 - 90))
    const sin = Math.sin(rad(k * 60 - 90))
    const at = (x, y) => [
      center + x * cos - y * sin,
      center + x * sin + y * cos,
    ]
    arm((x1, y1, x2, y2) => {
      d += line(...at(x1, y1), ...at(x2, y2))
      if (y1 !== 0 || y2 !== 0) d += line(...at(x1, -y1), ...at(x2, -y2))
    })
  }
  return d
}
/** A twig at 60° from the arm, both sides. */
const twig = (draw, x, length) =>
  draw(x, 0, x + length * Math.cos(rad(60)), length * Math.sin(rad(60)))

const starFlake = {
  box: [64, 64],
  shapes: [
    {
      d: sixfold(32, (draw) => {
        draw(0, 0, 29, 0)
        twig(draw, 9, 6)
        twig(draw, 15, 10)
        twig(draw, 21, 6)
      }),
      strokeWidth: 2.2,
    },
  ],
}
const fernFlake = {
  box: [64, 64],
  shapes: [
    {
      d: sixfold(32, (draw) => {
        draw(6, 0, 30, 0)
        for (const [x, l] of [
          [10, 5],
          [14, 9],
          [18, 11],
          [22, 7],
          [26, 4],
        ])
          twig(draw, x, l)
      }),
      strokeWidth: 1.5,
    },
    {
      d: sixfold(32, (draw) => draw(7, 0, 3.5, 6.06)),
      strokeWidth: 1.6,
    },
  ],
}
/** A plate with short arms. */
const plateFlake = {
  box: [64, 64],
  shapes: [
    {
      d: sixfold(32, (draw) => {
        draw(0, 0, 28, 0)
        twig(draw, 20, 8)
      }),
      strokeWidth: 2,
    },
    {
      d: sixfold(32, (draw) => draw(15, 0, 7.5, 12.99)),
      strokeWidth: 1.6,
      opacity: 0.8,
    },
  ],
}
const circle = (x, y, r) =>
  `M${r1(x - r)} ${r1(y)}a${r1(r)} ${r1(r)} 0 1 0 ${r1(r * 2)} 0a${r1(r)} ${r1(r)} 0 1 0 ${r1(-r * 2)} 0Z`
/** Snow too far away to have a shape: a soft dot. */
const powder = {
  box: [16, 16],
  shapes: [
    { d: circle(8, 8, 7.5), opacity: 0.18 },
    { d: circle(8, 8, 5), opacity: 0.35 },
    { d: circle(8, 8, 2.8), opacity: 0.9 },
  ],
}
/** A four-pointed glint. */
const glintPath = (x, y, r) => {
  const w = r * 0.12
  return (
    `M${r1(x)} ${r1(y - r)}Q${r1(x + w)} ${r1(y - w)} ${r1(x + r)} ${r1(y)}` +
    `Q${r1(x + w)} ${r1(y + w)} ${r1(x)} ${r1(y + r)}` +
    `Q${r1(x - w)} ${r1(y + w)} ${r1(x - r)} ${r1(y)}` +
    `Q${r1(x - w)} ${r1(y - w)} ${r1(x)} ${r1(y - r)}Z`
  )
}

/** Frost growing out of the top left corner, as on a window pane: plumes that
 *  curl away from each other, each feathered on both sides, thinner and
 *  fainter outwards. */
function frost(seed) {
  const random = seeded(seed)
  const size = 200
  const at = (x, y) => `${r1(x)} ${r1(y)}`
  const stems = ["", "", ""]
  const barbs = ["", "", ""]
  const plume = (x, y, angle, curl, length, order) => {
    const steps = Math.round(length / (order === 0 ? 5 : 4))
    const stride = length / steps
    let bend = angle
    for (let i = 1; i <= steps; i++) {
      const left = 1 - i / (steps + 1)
      // How far out this is, in three steps of faintness.
      const band = Math.min(2, Math.floor(Math.hypot(x, y) / 62))
      bend += curl * (0.4 + (1 - left) * 2.2)
      const nx = x + stride * Math.cos(rad(bend))
      const ny = y + stride * Math.sin(rad(bend))
      stems[band] += `M${at(x, y)}L${at(nx, ny)}`
      for (const side of [-1, 1]) {
        const reach =
          (order === 0 ? 15 : 7) *
          Math.sin(Math.PI * (0.16 + left * 0.8)) *
          (0.75 + random() * 0.4)
        const out = bend + side * 46
        const mx = nx + reach * 0.55 * Math.cos(rad(out))
        const my = ny + reach * 0.55 * Math.sin(rad(out))
        const tip = out - side * 12
        const tx = mx + reach * 0.5 * Math.cos(rad(tip))
        const ty = my + reach * 0.5 * Math.sin(rad(tip))
        if (tx < -2 || ty < -2) continue
        barbs[band] += `M${at(nx, ny)}Q${at(mx, my)} ${at(tx, ty)}`
        if (order === 0 && i % 6 === 4 && left > 0.2)
          plume(nx, ny, bend + side * 34, side * 5, length * 0.3 * left + 10, 1)
      }
      x = nx
      y = ny
    }
  }
  plume(0, 4, 4, 0.55, 172, 0)
  plume(0, 0, 27, 0.9, 112, 0)
  plume(0, 0, 58, -1, 104, 0)
  plume(4, 0, 86, -0.6, 150, 0)
  let haze = ""
  for (let i = 0; i < 34; i++) {
    const a = rad(4 + random() * 82)
    const l = 40 + random() * 140 * (1 - Math.sin(a * 2) * 0.5)
    haze += circle(l * Math.cos(a), l * Math.sin(a), 0.5 + random() * 1.1)
  }
  const opacity = [1, 0.7, 0.42]
  return {
    box: [size, size],
    shapes: [
      ...stems.map((d, i) => ({ d, strokeWidth: 1.1, opacity: opacity[i] })),
      ...barbs.map((d, i) => ({
        d,
        strokeWidth: 0.6,
        opacity: r2(opacity[i] * 0.72),
      })),
      { d: haze, opacity: 0.55 },
    ].filter((shape) => shape.d),
  }
}
const r2 = (n) => Math.round(n * 100) / 100

/** A line of snow lying on something, seamless side by side. `heights`: the
 *  tops of the mounds, in box units from the bottom. */
function drift(width, height, heights, base) {
  const step = width / heights.length
  let d = `M0 ${height}V${r1(height - (heights.at(-1) + heights[0]) / 2)}`
  heights.forEach((top, i) => {
    const next = heights[(i + 1) % heights.length]
    d += `Q${r1((i + 0.5) * step)} ${r1(height - top * 1.25)} ${r1((i + 1) * step)} ${r1(height - (top + next) / 2)}`
  })
  d += `V${height}Z`
  const shapes = [{ d }]
  if (base)
    shapes.push({ d: `M0 ${height}V${height - base}H${width}V${height}Z` })
  return { box: [width, height], shapes }
}

/** A smooth line through points, as path data without its first move. */
function through(points) {
  let d = ""
  for (let i = 0; i < points.length - 1; i++) {
    const [p0, p1, p2, p3] = [
      points[Math.max(0, i - 1)],
      points[i],
      points[i + 1],
      points[Math.min(points.length - 1, i + 2)],
    ]
    d +=
      `C${r1(p1[0] + (p2[0] - p0[0]) / 6)} ${r1(p1[1] + (p2[1] - p0[1]) / 6)}` +
      ` ${r1(p2[0] - (p3[0] - p1[0]) / 6)} ${r1(p2[1] - (p3[1] - p1[1]) / 6)}` +
      ` ${r1(p2[0])} ${r1(p2[1])}`
  }
  return d
}
/** Snow lying on an edge that runs at `SNOW_EDGE`: its surface, the lip that
 *  hangs a little over the edge, and a shade that deepens towards the lip.
 *  `points`: `[x, height above the edge, lip below it]`. */
const SNOW_HEIGHT = 14
const SNOW_EDGE = 10
function snow(width, points, shaded = true) {
  const lip = points.map(([x, , l]) => [x, SNOW_EDGE + l]).reverse()
  const down = ([first, ...rest]) =>
    `L${r1(first[0])} ${r1(first[1])}${through([first, ...rest])}Z`
  const from = (top) =>
    `M${r1(top[0][0])} ${r1(top[0][1])}${through(top)}${down(lip)}`
  const body = (up) => from(points.map(([x, h]) => [x, SNOW_EDGE - h - up]))
  const shade = (part) =>
    from(
      points.map(([x, h, l]) => [
        x,
        SNOW_EDGE + l - Math.min((h + l) * part, 7 * part),
      ])
    )
  return {
    box: [width, SNOW_HEIGHT],
    shapes: [
      { d: body(0.6), fill: "rgb(112 158 218)", opacity: 0.3 },
      { d: body(0) },
      ...(shaded ? [0.9, 0.7, 0.5, 0.32, 0.16] : [1]).map((part) => ({
        d: shade(part),
        fill: "rgb(112 156 220)",
        opacity: shaded ? 0.1 : 0.16,
      })),
    ],
  }
}
/** Where a tile joins the next one and the two ends. */
const JOINT = [2.8, 1.8]
const drifts = snow(340, [
  [0, ...JOINT],
  [26, 5.2, 1],
  [61, 3.1, 2.3],
  [84, 1.9, 2.9],
  [128, 6.6, 0.8],
  [171, 4.4, 1.5],
  [198, 1.7, 3],
  [236, 2.6, 2.4],
  [281, 5.6, 0.9],
  [340, ...JOINT],
])
/** A row of rounder heaps behind them, in their shade. */
const heaps = snow(
  230,
  [
    [0, 1.2, 0.4],
    [34, 2.4, 0.4],
    [72, 7.8, 0.4],
    [112, 3.4, 0.4],
    [146, 1.6, 0.4],
    [186, 5.8, 0.4],
    [230, 1.2, 0.4],
  ],
  false
)
const SNOW_END = 64
const drifted = snow(SNOW_END, [
  [0, -3.3, 3.6],
  [6, -1.6, 3.2],
  [16, 1.2, 2.2],
  [30, 4.3, 1.2],
  [46, 3.6, 1.6],
  [SNOW_END, ...JOINT],
])

/** Rolling snow, seamless, one hill range. */
function hills(width, height, seed, rough) {
  const random = seeded(seed)
  const n = 7
  const tops = Array.from(
    { length: n },
    () => height * (0.45 + random() * rough)
  )
  return drift(width, height, tops, 0)
}
const farHills = hills(1600, 180, 7, 0.32)
const nearHills = hills(1900, 130, 21, 0.3)

/** A cluster of ice columns: each a prism of a lit and a shaded face with a
 *  bevelled tip. */
function crystals(seed) {
  const random = seeded(seed)
  const width = 520
  const height = 400
  const lit = []
  const shade = []
  const top = []
  const edge = []
  const columns = [
    [30, 300, 44, -7],
    [96, 380, 50, -3],
    [168, 268, 40, 4],
    [226, 318, 40, 7],
    [292, 200, 34, 10],
    [344, 236, 30, 13],
    [398, 132, 26, 16],
    [440, 150, 22, 20],
    [482, 78, 18, 24],
  ]
  for (const [cx, tall, w, lean] of columns) {
    const h = tall * (0.94 + random() * 0.1)
    const shift = Math.tan(rad(lean)) * h
    const base = height + 10
    const crown = w * 0.95
    const split = w * 0.12
    const p = (dx, up) => {
      const k = up / h
      return `${r1(cx + dx + shift * k)} ${r1(base - up)}`
    }
    lit.push(
      `M${p(-w / 2, 0)}L${p(-w / 2, h - crown)}L${p(split, h - crown * 0.72)}L${p(split, 0)}Z`
    )
    shade.push(
      `M${p(split, 0)}L${p(split, h - crown * 0.72)}L${p(w / 2, h - crown * 1.15)}L${p(w / 2, 0)}Z`
    )
    top.push(
      `M${p(-w / 2, h - crown)}L${p(split * 0.4, h)}L${p(w / 2, h - crown * 1.15)}L${p(split, h - crown * 0.72)}Z`
    )
    edge.push(
      `M${p(split * 0.4, h)}L${p(split, h - crown * 0.72)}L${p(split, h * 0.2)}`
    )
  }
  return {
    box: [width, height],
    shapes: [
      { d: shade.join(""), opacity: 0.3 },
      { d: lit.join(""), opacity: 0.55 },
      { d: top.join(""), opacity: 0.9 },
      { d: edge.join(""), strokeWidth: 1.4, opacity: 0.9 },
    ],
  }
}

/** A tile of stars, some of them glints. */
function stars(seed, dots, glints) {
  const random = seeded(seed)
  const size = 480
  const d = []
  for (let i = 0; i < dots; i++)
    d.push(circle(6 + random() * 468, 6 + random() * 468, 0.6 + random() * 0.9))
  const g = []
  for (let i = 0; i < glints; i++)
    g.push(
      glintPath(16 + random() * 448, 16 + random() * 448, 4 + random() * 5)
    )
  return {
    box: [size, size],
    shapes: [
      { d: d.join(""), opacity: 0.8 },
      { d: g.join(""), opacity: 0.95 },
    ],
  }
}

// The new conversation page, with the drawings only it uses.
const welcome = welcomePage()

const art = {
  ...welcome.art,
  star: starFlake,
  fern: fernFlake,
  plate: plateFlake,
  powder,
  frost: frost(3),
  drifts,
  heaps,
  drifted,
  "far-hills": farHills,
  "near-hills": nearHills,
  crystals: crystals(4),
  stars: stars(31, 46, 2),
  "stars-few": stars(77, 12, 4),
}

// ------------------------------------------------------------------- looks

/** `[color, percent]` pairs. */
const stopsOf = (pairs) => pairs.map(([color, at]) => ({ color, at }))
const linear = (angle, ...stops) => ({
  type: "linear",
  angle,
  stops: stopsOf(stops),
})
const radial = (at, size, ...stops) => ({
  type: "radial",
  at,
  size,
  stops: stopsOf(stops),
})
const draw = (name, at, size, color, repeat) => ({
  type: "art",
  art: name,
  at,
  size,
  color,
  ...(repeat && { repeat }),
})
/** Frost in one of the four corners. */
const corner = (which, at, size, color) => ({
  ...draw("frost", at, size, color),
  ...{ tl: {}, tr: { flip: "x" }, bl: { flip: "y" }, br: { flip: "both" } }[
    which
  ],
})
const rgb = (r, g, b, a = 100) =>
  a === 100 ? `rgb(${r} ${g} ${b})` : `rgb(${r} ${g} ${b} / ${a}%)`

/** The two modes differ in light, not in shape. */
function mode(c) {
  return {
    scene: {
      islandOpacity: c.islandOpacity,
      layers: [
        { paint: c.sky },
        { paint: c.auroraA, motion: "sway", period: 38 },
        { paint: c.auroraB, motion: "sway", period: 26 },
        {
          paint: [draw("stars", [0, 0], [480, 480], c.star, "both")],
          opacity: c.starOpacity,
          motion: "glow",
          period: 7,
        },
        {
          paint: [draw("stars-few", [40, 20], [480, 480], c.star, "both")],
          opacity: c.starOpacity,
          motion: "glow",
          period: 11,
        },
        {
          paint: [
            draw("crystals", [0, 100], [520, 400], c.crystal),
            {
              ...draw("crystals", [100, 100], [440, 340], c.crystal),
              flip: "x",
            },
          ],
          opacity: c.crystalOpacity,
        },
        { paint: [draw("far-hills", [30, 100], [1600, 180], c.farHill, "x")] },
        {
          paint: [draw("near-hills", [70, 100], [1900, 130], c.nearHill, "x")],
        },
      ],
      particles: [
        {
          art: ["powder"],
          color: c.snow,
          count: 36,
          size: [3, 9],
          speed: [14, 44],
          sway: 22,
          opacity: c.powderOpacity,
        },
        {
          art: ["powder"],
          color: c.powder,
          count: 46,
          size: [3, 8],
          speed: [12, 38],
          sway: 20,
          opacity: c.powderOpacity,
        },
        {
          art: ["star", "fern", "plate"],
          color: c.flake,
          count: 38,
          size: [10, 27],
          speed: [16, 42],
          sway: 34,
          spin: 28,
          opacity: c.flakeOpacity,
        },
      ],
    },
    welcome: c.welcome,
    parts: c.parts,
  }
}

/** Snow on a border: `height` of its drifts, `overlap` over the border. */
const cap = (color, height, overlap) => ({
  art: "drifts",
  color,
  size: [340, height],
  overlap,
  behind: { art: "heaps", width: 230 },
  end: { art: "drifted", width: SNOW_END },
})

/**
 * How things stand out from what they are on: few steps of each, the same
 * for every part. What a new part needs is here already; a step more is one
 * to weigh against these.
 *
 * `shade`, `glow` and `light` are functions of a step, from the faintest up.
 */
const depth = ({ shade, glow, light, rim, bright }) => ({
  /** Cast on what is below. `low` for what is pressed or picked, `mid` for a
   *  card, `wide` for a large plate, `high` and `top` for what floats. */
  drop: {
    low: { y: 4, blur: 10, spread: -5, color: shade(1) },
    mid: { y: 7, blur: 16, spread: -9, color: shade(1) },
    wide: { y: 13, blur: 24, spread: -12, color: shade(1) },
    high: { y: 14, blur: 34, spread: -10, color: shade(2) },
    top: { y: 24, blur: 58, spread: -14, color: shade(3) },
  },
  /** Below the surface around it, whose lower lip then takes the light. */
  sunken: [
    { inset: true, y: 1, blur: 3, color: shade(0) },
    { y: 1, color: light(0) },
  ],
  pressed: { inset: true, y: 2, blur: 5, color: shade(0) },
  /** The light along the upper edge, on ice of the mode and on bright ice. */
  lit: (step) => ({ inset: true, y: 1, color: light(step) }),
  litBright: { inset: true, y: 1, color: bright(1) },
  /** A line of light all round, inside the edge. */
  inner: (step) => ({ inset: true, spread: 1, color: light(step) }),
  innerBright: { inset: true, spread: 1, color: bright(0) },
  /** A line of ice all round, inside the edge. */
  rim: (step) => ({ inset: true, spread: 1, color: glow(step) }),
  /** Light from within, along the foot of a large plate. */
  foot: (step, blur) => ({
    inset: true,
    y: -blur / 2,
    blur,
    spread: -blur / 2 + 2,
    color: glow(step),
  }),
  /** A shine around something: under the pointer, with the focus, on. */
  shine: {
    near: { blur: 8, spread: -1, color: glow(1) },
    focus: { blur: 15, spread: -1, color: glow(2) },
    under: { y: 4, blur: 14, spread: -4, color: glow(3) },
  },
  /** The outline of what floats: menus, dialogs and notifications. */
  frame: [
    { inset: true, spread: 1, color: rim },
    { inset: true, y: 2, color: light(1) },
  ],
})
/** A color in steps of opacity. */
const steps =
  (color, ...opacities) =>
  (step) =>
    color(opacities[step])

const L = {
  snow: rgb(255, 255, 255),
  /** The outline of everything that stands out. */
  line: rgb(158, 196, 236),
  ice: (a) => rgb(96, 165, 226, a),
  frost: (a) => rgb(120, 178, 232, a),
  lilac: (a) => rgb(168, 150, 236, a),
  mint: (a) => rgb(120, 214, 214, a),
  deep: (a) => rgb(40, 92, 160, a),
  white: (a) => rgb(255, 255, 255, a),
}
/** The sheet of what floats: white above, a breath of ice below. */
const lightSheet = linear(180, [L.snow, 0], [rgb(236, 243, 254), 100])
const l = depth({
  shade: steps(L.deep, 20, 40, 50, 64),
  glow: steps(L.ice, 28, 36, 48, 68),
  light: steps(L.white, 90, 100),
  bright: steps(L.white, 20, 50),
  rim: L.line,
})
const light = mode({
  welcome: welcome.light,
  islandOpacity: 0.74,
  sky: [
    linear(
      180,
      [rgb(196, 220, 246), 0],
      [rgb(214, 222, 248), 38],
      [rgb(232, 232, 250), 68],
      [rgb(238, 245, 253), 100]
    ),
  ],
  auroraA: [
    radial([22, 6], [52, 34], [L.mint(48), 0], [L.mint(0), 100]),
    radial([78, 0], [46, 40], [L.lilac(46), 0], [L.lilac(0), 100]),
  ],
  auroraB: [
    radial([54, 14], [44, 26], [L.ice(36), 0], [L.ice(0), 100]),
    radial(
      [96, 46],
      [30, 34],
      [rgb(246, 190, 226, 40), 0],
      [rgb(246, 190, 226, 0), 100]
    ),
  ],
  star: L.snow,
  starOpacity: 0.9,
  crystal: rgb(132, 182, 232),
  crystalOpacity: 0.62,
  farHill: rgb(222, 235, 251),
  nearHill: rgb(248, 251, 255),
  snow: L.snow,
  powder: rgb(96, 150, 220),
  powderOpacity: [0.6, 1],
  flake: rgb(48, 108, 190),
  flakeOpacity: [0.6, 1],
  parts: {
    island: {
      paint: [
        corner("bl", [0, 100], [160, 160], L.frost(38)),
        corner("br", [100, 100], [116, 116], L.frost(30)),
        radial([0, 100], [26, 24], [L.white(70), 0], [L.white(0), 100]),
        linear(0, [L.lilac(14), 0], [L.lilac(0), 22]),
      ],
      // None outside it: the panel an island fills cuts that off square, and
      // what is left of it shows behind the round corners.
      shadow: [l.foot(0, 24)],
      edge: {
        color: L.line,
        width: 1,
        gradient: linear(
          180,
          [L.line, 0],
          [L.line, 6],
          [rgb(186, 184, 240), 46],
          [rgb(148, 196, 240), 78],
          [rgb(196, 220, 248), 100]
        ),
      },
      cap: cap(L.snow, 10, 3),
    },
    // Its foot is the island's plain color, so the two run into each other.
    tab: {
      paint: [linear(180, [L.white(70), 0], [L.white(0), 70])],
    },
    composer: {
      paint: [
        linear(
          112,
          [L.ice(0), 8],
          [L.ice(14), 28],
          [L.ice(0), 50],
          [L.lilac(0), 52],
          [L.lilac(14), 76],
          [L.lilac(0), 98]
        ),
        linear(180, [L.white(96), 0], [rgb(234, 243, 254, 90), 100]),
      ],
      shadow: [
        l.inner(0),
        l.foot(1, 16),
        { y: 1, blur: 2, color: L.deep(20) },
        l.drop.wide,
      ],
      active: {
        shadow: [
          l.inner(1),
          l.foot(2, 16),
          { spread: 1, blur: 3, color: L.ice(48) },
          { y: 6, blur: 28, spread: -6, color: L.ice(68) },
        ],
      },
      edge: {
        color: rgb(164, 200, 240),
        width: 1,
        gradient: linear(
          168,
          [rgb(190, 216, 246), 0],
          [rgb(142, 186, 236), 52],
          [rgb(170, 166, 236), 78],
          [rgb(130, 188, 232), 100]
        ),
      },
      cap: cap(L.snow, 14, 4),
    },
    notice: {
      paint: [linear(180, [L.white(96), 0], [rgb(234, 243, 254, 90), 100])],
      shadow: [l.inner(0), l.drop.mid],
    },
    message: {
      paint: [linear(180, [rgb(214, 232, 252), 0], [rgb(222, 224, 251), 100])],
      shadow: [l.lit(0), l.rim(0), l.drop.mid],
    },
    buttonPrimary: {
      paint: [
        // The gloss stays above the text, which has 4.5:1 all over.
        linear(
          180,
          [L.white(36), 0],
          [L.white(6), 18],
          [L.white(3), 46],
          [L.white(0), 47]
        ),
        linear(
          180,
          [rgb(46, 112, 192), 0],
          [rgb(36, 94, 178), 60],
          [rgb(60, 86, 180), 100]
        ),
      ],
      shadow: [l.litBright, l.innerBright, l.drop.low, l.shine.near],
      hover: {
        paint: [
          linear(
            180,
            [L.white(50), 0],
            [L.white(6), 17],
            [L.white(3), 46],
            [L.white(0), 47]
          ),
          linear(
            180,
            [rgb(48, 114, 194), 0],
            [rgb(38, 98, 184), 60],
            [rgb(64, 90, 190), 100]
          ),
        ],
        shadow: [l.litBright, l.innerBright, l.drop.low, l.shine.under],
      },
      active: {
        shadow: [
          { ...l.pressed, color: L.deep(64) },
          { spread: 1, color: L.ice(36) },
        ],
      },
    },
    button: {
      paint: [linear(180, [L.snow, 0], [rgb(224, 237, 252), 100])],
      shadow: [l.lit(1), l.rim(1), l.drop.low],
      hover: {
        paint: [
          linear(180, [rgb(244, 250, 255), 0], [rgb(208, 228, 251), 100]),
        ],
        shadow: [l.lit(1), l.rim(3), l.shine.under],
      },
      active: { shadow: [l.rim(3), l.pressed] },
    },
    field: {
      paint: [
        linear(180, [rgb(230, 240, 252, 92), 0], [rgb(250, 253, 255, 92), 60]),
      ],
      shadow: l.sunken,
      hover: { shadow: [l.sunken[0], l.shine.near] },
      active: {
        shadow: [
          { inset: true, y: 1, blur: 4, color: L.ice(36) },
          l.shine.focus,
        ],
      },
    },
    menu: {
      paint: [corner("br", [100, 100], [72, 72], L.frost(38)), lightSheet],
      shadow: [
        ...l.frame,
        l.drop.high,
        { blur: 12, spread: -2, color: L.ice(28) },
      ],
    },
    menuItem: {
      active: {
        paint: [
          linear(180, [rgb(222, 236, 253), 0], [rgb(206, 226, 250), 100]),
        ],
        shadow: [l.lit(0), l.rim(1)],
      },
    },
    dialog: {
      paint: [
        corner("bl", [0, 100], [168, 168], L.frost(38)),
        draw("stars-few", [60, 0], [320, 320], L.ice(28)),
        radial([84, 0], [70, 46], [L.lilac(22), 0], [L.lilac(0), 100]),
        radial([10, 0], [66, 40], [L.mint(22), 0], [L.mint(0), 100]),
        lightSheet,
      ],
      shadow: [
        ...l.frame,
        l.drop.top,
        { blur: 30, spread: -4, color: L.ice(36) },
      ],
    },
    toggle: {
      shadow: l.sunken,
      hover: { shadow: [l.sunken[0], l.shine.near] },
      active: {
        paint: [
          draw("star", [14, 50], [11, 11], L.white(80)),
          linear(180, [rgb(70, 140, 216), 0], [rgb(66, 122, 204), 100]),
        ],
        shadow: [l.litBright, { y: 2, blur: 8, spread: -2, color: L.ice(68) }],
      },
    },
    tabs: {
      paint: [
        linear(180, [rgb(210, 226, 245, 80), 0], [rgb(226, 236, 250, 80), 100]),
      ],
      shadow: l.sunken,
      active: {
        paint: [lightSheet],
        shadow: [l.lit(1), l.rim(1), l.drop.low],
      },
    },
    row: {
      paint: [
        linear(180, [rgb(214, 232, 253, 92), 0], [rgb(200, 221, 249, 92), 100]),
      ],
      shadow: [l.lit(0), l.rim(1)],
    },
    card: {
      paint: [linear(180, [L.white(90), 0], [rgb(238, 245, 254, 80), 100])],
      shadow: [l.lit(1), l.drop.mid],
    },
    toast: { paint: [lightSheet], shadow: [...l.frame, l.drop.high] },
    tooltip: {
      paint: [linear(180, [rgb(50, 90, 148), 0], [rgb(38, 60, 110), 100])],
      shadow: [l.litBright, l.drop.mid],
    },
    scrollbar: {
      paint: [linear(180, [rgb(150, 194, 238), 0], [rgb(178, 172, 232), 100])],
      hover: {
        paint: [
          linear(180, [rgb(112, 174, 232), 0], [rgb(150, 140, 222), 100]),
        ],
      },
    },
    progress: {
      paint: [
        linear(180, [L.white(36), 0], [L.white(0), 60]),
        linear(90, [rgb(70, 140, 216), 0], [rgb(116, 190, 230), 100]),
      ],
      shadow: [l.shine.near],
    },
  },
})

const D = {
  snow: rgb(228, 240, 255),
  line: rgb(88, 128, 182),
  ice: (a) => rgb(142, 206, 255, a),
  frost: (a) => rgb(176, 220, 255, a),
  lilac: (a) => rgb(172, 146, 255, a),
  mint: (a) => rgb(92, 238, 214, a),
  night: (a) => rgb(4, 10, 28, a),
  white: (a) => rgb(236, 247, 255, a),
  bright: (a) => rgb(255, 255, 255, a),
}
/** The sheet of what floats. */
const darkSheet = linear(180, [rgb(44, 66, 118), 0], [rgb(30, 45, 90), 100])
const d = depth({
  shade: steps(D.night, 64, 80, 92, 100),
  glow: steps(D.ice, 20, 30, 42, 58),
  light: steps(D.white, 10, 17, 26, 36),
  bright: steps(D.bright, 26, 80),
  rim: D.ice(24),
})
const dark = mode({
  welcome: welcome.dark,
  islandOpacity: 0.78,
  sky: [
    linear(
      180,
      [rgb(10, 18, 46), 0],
      [rgb(16, 30, 70), 45],
      [rgb(30, 50, 98), 78],
      [rgb(48, 74, 126), 100]
    ),
  ],
  auroraA: [
    radial(
      [24, 2],
      [54, 38],
      [D.mint(44), 0],
      [D.mint(12), 55],
      [D.mint(0), 100]
    ),
    radial(
      [80, 0],
      [44, 44],
      [D.lilac(48), 0],
      [D.lilac(12), 55],
      [D.lilac(0), 100]
    ),
  ],
  auroraB: [
    radial([52, 10], [48, 24], [D.ice(36), 0], [D.ice(0), 100]),
    radial(
      [98, 40],
      [26, 40],
      [rgb(236, 130, 214, 24), 0],
      [rgb(236, 130, 214, 0), 100]
    ),
  ],
  star: D.white(),
  starOpacity: 0.7,
  crystal: rgb(128, 190, 246),
  crystalOpacity: 0.55,
  farHill: rgb(60, 88, 146),
  nearHill: rgb(92, 124, 184),
  snow: D.white(),
  powder: rgb(166, 206, 252),
  powderOpacity: [0.45, 0.95],
  flake: rgb(204, 232, 255),
  flakeOpacity: [0.35, 0.9],
  parts: {
    island: {
      paint: [
        corner("bl", [0, 100], [160, 160], D.frost(23)),
        corner("br", [100, 100], [116, 116], D.frost(17)),
        radial([0, 100], [26, 24], [D.ice(12), 0], [D.ice(0), 100]),
        linear(0, [D.lilac(12), 0], [D.lilac(0), 22]),
      ],
      shadow: [d.foot(0, 24)],
      edge: {
        color: D.line,
        width: 1,
        gradient: linear(
          180,
          [D.line, 0],
          [D.line, 6],
          [rgb(108, 100, 178), 46],
          [rgb(78, 132, 188), 78],
          [rgb(150, 196, 238), 100]
        ),
      },
      cap: cap(D.snow, 10, 3),
    },
    // Its foot is the island's plain color, so the two run into each other.
    tab: {
      paint: [linear(180, [D.ice(20), 0], [D.ice(0), 74])],
    },
    composer: {
      paint: [
        linear(
          112,
          [D.ice(0), 8],
          [D.ice(12), 28],
          [D.ice(0), 50],
          [D.lilac(0), 52],
          [D.lilac(12), 76],
          [D.lilac(0), 98]
        ),
        linear(180, [rgb(46, 72, 124, 84), 0], [rgb(28, 43, 88, 88), 100]),
      ],
      shadow: [d.inner(0), d.foot(1, 16), d.drop.wide],
      active: {
        shadow: [
          d.inner(1),
          d.foot(2, 16),
          { spread: 1, blur: 3, color: D.ice(30) },
          { y: 4, blur: 28, spread: -5, color: D.ice(42) },
        ],
      },
      edge: {
        color: rgb(100, 146, 204),
        width: 1,
        gradient: linear(
          168,
          [rgb(126, 170, 220), 0],
          [rgb(90, 138, 200), 52],
          [rgb(134, 122, 214), 78],
          [rgb(112, 184, 226), 100]
        ),
      },
      cap: cap(D.snow, 14, 4),
    },
    notice: {
      paint: [
        linear(180, [rgb(42, 64, 112, 90), 0], [rgb(28, 43, 88, 88), 100]),
      ],
      shadow: [d.lit(0), d.drop.mid],
    },
    message: {
      paint: [linear(180, [rgb(48, 80, 138), 0], [rgb(52, 62, 126), 100])],
      shadow: [d.lit(2), d.rim(0), d.drop.mid],
    },
    buttonPrimary: {
      paint: [
        linear(180, [D.bright(50), 0], [D.bright(14), 46], [D.bright(0), 47]),
        linear(
          180,
          [rgb(178, 222, 255), 0],
          [rgb(134, 196, 248), 60],
          [rgb(156, 176, 250), 100]
        ),
      ],
      shadow: [d.litBright, d.innerBright, d.shine.under],
      hover: {
        paint: [
          linear(180, [D.bright(60), 0], [D.bright(20), 46], [D.bright(0), 47]),
          linear(
            180,
            [rgb(198, 232, 255), 0],
            [rgb(152, 208, 252), 60],
            [rgb(176, 188, 255), 100]
          ),
        ],
        shadow: [d.litBright, d.innerBright, { ...d.shine.under, blur: 22 }],
      },
      active: {
        shadow: [
          { ...d.pressed, color: rgb(20, 60, 120, 50) },
          { spread: 1, color: D.ice(42) },
        ],
      },
    },
    button: {
      paint: [
        linear(180, [rgb(66, 98, 156, 84), 0], [rgb(42, 64, 116, 84), 100]),
      ],
      shadow: [d.lit(2), d.rim(0), d.drop.low],
      hover: {
        paint: [
          linear(180, [rgb(80, 118, 182, 90), 0], [rgb(52, 78, 138, 90), 100]),
        ],
        shadow: [d.lit(3), d.rim(2), { ...d.shine.under, color: D.ice(42) }],
      },
      active: { shadow: [d.rim(2), d.pressed] },
    },
    field: {
      paint: [
        linear(180, [rgb(16, 27, 60, 72), 0], [rgb(30, 47, 92, 64), 100]),
      ],
      shadow: d.sunken,
      hover: { shadow: [d.sunken[0], d.shine.near] },
      active: {
        shadow: [
          { inset: true, y: 1, blur: 4, color: D.ice(20) },
          d.shine.focus,
        ],
      },
    },
    menu: {
      paint: [corner("br", [100, 100], [72, 72], D.frost(23)), darkSheet],
      shadow: [
        ...d.frame,
        d.drop.high,
        { blur: 16, spread: -4, color: D.ice(20) },
      ],
    },
    menuItem: {
      active: {
        paint: [
          linear(180, [rgb(88, 134, 200, 62), 0], [rgb(70, 108, 176, 62), 100]),
        ],
        shadow: [d.lit(1), d.rim(0)],
      },
    },
    dialog: {
      paint: [
        corner("bl", [0, 100], [168, 168], D.frost(23)),
        draw("stars-few", [60, 0], [320, 320], D.white(36)),
        radial([84, 0], [70, 46], [D.lilac(22), 0], [D.lilac(0), 100]),
        radial([10, 0], [66, 40], [D.mint(12), 0], [D.mint(0), 100]),
        linear(180, [rgb(34, 50, 98), 0], [rgb(23, 35, 74), 100]),
      ],
      shadow: [
        ...d.frame,
        d.drop.top,
        { blur: 34, spread: -4, color: D.ice(20) },
      ],
    },
    toggle: {
      shadow: d.sunken,
      hover: { shadow: [d.sunken[0], d.shine.near] },
      active: {
        paint: [
          draw("star", [14, 50], [11, 11], rgb(20, 44, 92, 80)),
          linear(180, [rgb(156, 212, 255), 0], [rgb(126, 190, 246), 100]),
        ],
        shadow: [d.litBright, { y: 2, blur: 10, spread: -2, color: D.ice(58) }],
      },
    },
    tabs: {
      paint: [
        linear(180, [rgb(14, 23, 52, 70), 0], [rgb(28, 42, 84, 70), 100]),
      ],
      shadow: d.sunken,
      active: {
        paint: [linear(180, [rgb(78, 116, 178), 0], [rgb(52, 80, 140), 100])],
        shadow: [d.lit(3), d.rim(0), d.drop.low],
      },
    },
    row: {
      // Opaque: the frost and hills behind it would take its text's contrast.
      paint: [linear(180, [rgb(46, 74, 118), 0], [rgb(40, 65, 105), 100])],
      shadow: [d.lit(1), d.rim(0)],
    },
    card: {
      paint: [
        linear(180, [rgb(40, 61, 110, 72), 0], [rgb(27, 41, 82, 62), 100]),
      ],
      shadow: [d.lit(1), d.drop.mid],
    },
    toast: { paint: [darkSheet], shadow: [...d.frame, d.drop.high] },
    tooltip: {
      paint: [linear(180, [rgb(228, 241, 255), 0], [rgb(200, 216, 247), 100])],
      shadow: [d.litBright, d.drop.mid],
    },
    scrollbar: {
      paint: [linear(180, [rgb(96, 148, 206), 0], [rgb(112, 104, 184), 100])],
      hover: {
        paint: [
          linear(180, [rgb(150, 206, 252), 0], [rgb(156, 142, 230), 100]),
        ],
      },
    },
    progress: {
      paint: [
        linear(180, [D.bright(40), 0], [D.bright(0), 60]),
        linear(90, [rgb(116, 188, 248), 0], [rgb(144, 226, 238), 100]),
      ],
      shadow: [d.shine.near],
    },
  },
})

// ---------------------------------------------------------------- manifest

const ok = (l, c, h, a) => `oklch(${l} ${c} ${h}${a ? ` / ${a}%` : ""})`

const manifest = {
  format: 1,
  id: "codeg.theme-winter",
  version: "0.1.0",
  codeg: ">=0.61.0",
  api: 1,
  title: { en: "Winter Fairytale", "zh-CN": "冰雪奇境" },
  description: {
    en: "A fairytale winter: falling snow, an aurora and ice crystals behind the workspace, frost on its islands and snow on the message input, with ice on buttons, menus, switches and the rest. Light and dark, with a matching terminal color scheme.",
    "zh-CN":
      "童话般的冬天：工作区背后有飘雪、极光和冰晶，岛屿边缘结霜，输入框上积雪，按钮、下拉框、开关等组件都覆着冰。浅色、深色都有，附带配套的终端配色。",
  },
  icon: "snowflake",
  contributes: {
    themes: [
      {
        id: "winter",
        title: { en: "Winter Fairytale", "zh-CN": "冰雪奇境" },
        light: {
          // Also the title of an open conversation, which has to read on the
          // selected row's ice (5:1 where it is deepest).
          primary: ok(0.455, 0.14, 253),
          "primary-foreground": ok(0.99, 0.005, 240),
          background: ok(0.985, 0.009, 245),
          foreground: ok(0.27, 0.05, 258),
          accent: ok(0.925, 0.035, 245),
          border: ok(0.88, 0.032, 245),
          sidebar: ok(0.965, 0.016, 245),
          radius: "0.625rem",
          card: ok(0.99, 0.007, 240),
          "card-foreground": ok(0.27, 0.05, 258),
          popover: ok(0.985, 0.01, 245),
          "popover-foreground": ok(0.27, 0.05, 258),
          secondary: ok(0.935, 0.028, 250),
          "secondary-foreground": ok(0.33, 0.07, 256),
          muted: ok(0.945, 0.022, 248),
          "muted-foreground": ok(0.48, 0.05, 254),
          "accent-foreground": ok(0.33, 0.09, 254),
          destructive: ok(0.55, 0.19, 18),
          input: ok(0.85, 0.042, 245),
          // 3:1 on a card, where a field is.
          ring: ok(0.58, 0.14, 245, 85),
          "chart-1": ok(0.58, 0.14, 248),
          "chart-2": ok(0.66, 0.1, 200),
          "chart-3": ok(0.6, 0.14, 295),
          "chart-4": ok(0.68, 0.13, 345),
          "chart-5": ok(0.7, 0.11, 170),
          "sidebar-foreground": ok(0.3, 0.05, 256),
          "sidebar-primary": ok(0.46, 0.14, 254),
          "sidebar-primary-foreground": ok(0.99, 0.005, 240),
          "sidebar-accent": ok(0.92, 0.035, 246),
          "sidebar-accent-foreground": ok(0.32, 0.08, 254),
          "sidebar-border": ok(0.88, 0.032, 245),
          "sidebar-ring": ok(0.58, 0.14, 245, 85),
        },
        dark: {
          primary: ok(0.82, 0.09, 236),
          "primary-foreground": ok(0.22, 0.06, 262),
          background: ok(0.185, 0.045, 266),
          foreground: ok(0.94, 0.02, 240),
          accent: ok(0.34, 0.06, 256),
          border: ok(0.8, 0.07, 240, 16),
          sidebar: ok(0.2, 0.045, 264),
          radius: "0.625rem",
          card: ok(0.235, 0.05, 264),
          "card-foreground": ok(0.94, 0.02, 240),
          popover: ok(0.27, 0.055, 264),
          "popover-foreground": ok(0.94, 0.02, 240),
          secondary: ok(0.32, 0.055, 260),
          "secondary-foreground": ok(0.93, 0.025, 240),
          muted: ok(0.29, 0.05, 262),
          "muted-foreground": ok(0.77, 0.045, 246),
          "accent-foreground": ok(0.96, 0.02, 235),
          destructive: ok(0.7, 0.17, 16),
          input: ok(0.8, 0.07, 240, 22),
          ring: ok(0.82, 0.1, 230, 60),
          "chart-1": ok(0.8, 0.1, 236),
          "chart-2": ok(0.83, 0.11, 190),
          "chart-3": ok(0.74, 0.13, 296),
          "chart-4": ok(0.78, 0.12, 345),
          "chart-5": ok(0.83, 0.12, 165),
          "sidebar-foreground": ok(0.92, 0.022, 242),
          "sidebar-primary": ok(0.82, 0.09, 236),
          "sidebar-primary-foreground": ok(0.22, 0.06, 262),
          "sidebar-accent": ok(0.32, 0.055, 258),
          "sidebar-accent-foreground": ok(0.95, 0.02, 236),
          "sidebar-border": ok(0.8, 0.07, 240, 14),
          "sidebar-ring": ok(0.82, 0.1, 230, 60),
        },
        decor: {
          art: Object.fromEntries(
            Object.keys(art).map((name) => [name, `drawings/${name}.json`])
          ),
          light,
          dark,
        },
      },
    ],
    terminalThemes: [
      {
        id: "winter",
        title: { en: "Winter Fairytale", "zh-CN": "冰雪奇境" },
        light: {
          foreground: "#22355a",
          background: "#f5f9ff",
          cursor: "#2f74c4",
          cursorAccent: "#f5f9ff",
          selectionBackground: "#5aa2e640",
          black: "#22355a",
          red: "#b8324f",
          green: "#1f7a63",
          yellow: "#8a6410",
          blue: "#2767b8",
          magenta: "#7c4fc0",
          cyan: "#12768f",
          white: "#c6d6ea",
          brightBlack: "#5b7194",
          brightRed: "#cf4663",
          brightGreen: "#2b8d73",
          brightYellow: "#9c7420",
          brightBlue: "#3b80d6",
          brightMagenta: "#9365d6",
          brightCyan: "#1e8aa6",
          brightWhite: "#e6eff9",
        },
        dark: {
          foreground: "#e2efff",
          background: "#131d3b",
          cursor: "#a6dcff",
          cursorAccent: "#131d3b",
          selectionBackground: "#7ec4ff40",
          black: "#1d2a50",
          red: "#ff8fa6",
          green: "#8df0cf",
          yellow: "#ffe3a3",
          blue: "#8cc4ff",
          magenta: "#c6a9ff",
          cyan: "#86ecf4",
          white: "#cfe0f6",
          brightBlack: "#7288b4",
          brightRed: "#ffb0c0",
          brightGreen: "#b2f8e0",
          brightYellow: "#fff0c6",
          brightBlue: "#b4daff",
          brightMagenta: "#dcc9ff",
          brightCyan: "#b4f6fb",
          brightWhite: "#f5faff",
        },
      },
    ],
  },
}

/** The file as Prettier writes JSON: short lists on one line. */
function print(value, indent = "") {
  const flat = JSON.stringify(value)
  const inner = `${indent}  `
  if (Array.isArray(value)) {
    if (value.every((v) => typeof v !== "object")) {
      const short = `[${value.map((v) => JSON.stringify(v)).join(", ")}]`
      if (short.length < 60) return short
    }
    return `[\n${value.map((v) => inner + print(v, inner)).join(",\n")}\n${indent}]`
  }
  if (value && typeof value === "object") {
    const lines = Object.entries(value).map(
      ([k, v]) => `${inner}${JSON.stringify(k)}: ${print(v, inner)}`
    )
    return `{\n${lines.join(",\n")}\n${indent}}`
  }
  return flat
}

/** `undefined` (an absent color) is dropped before printing. */
const text = (value) => `${print(JSON.parse(JSON.stringify(value)))}\n`
const files = new Map([
  ["codeg-extension.json", text(manifest)],
  ...Object.entries(art).map(([name, drawing]) => [
    `drawings/${name}.json`,
    text(drawing),
  ]),
])
/** Files of drawings there are no more. */
const stale = (existsSync(DRAWINGS) ? readdirSync(DRAWINGS) : [])
  .map((name) => `drawings/${name}`)
  .filter((name) => !files.has(name))

if (process.argv.includes("--check")) {
  const differs = [...files].flatMap(([name, content]) => {
    const file = new URL(name, PACK)
    return existsSync(file) && readFileSync(file, "utf8") === content
      ? []
      : [name]
  })
  if (differs.length + stale.length > 0) {
    console.error(
      `not what this script makes: ${[...differs, ...stale].join(", ")}\n` +
        "run node extensions/scripts/theme-winter.mjs"
    )
    process.exit(1)
  }
} else {
  mkdirSync(DRAWINGS, { recursive: true })
  for (const [name, content] of files)
    writeFileSync(new URL(name, PACK), content)
  for (const name of stale) rmSync(new URL(name, PACK))
  const colors = new Set(
    JSON.stringify([light, dark]).match(/"(#|rgb|hsl|oklch)[^"]*"/g)
  )
  console.log(
    `decor with drawings: ${JSON.stringify({ art, light, dark }).length} bytes, ` +
      `${Object.keys(art).length} drawings, ${colors.size} colors outside of them`
  )
}
