// The new conversation page of the winter pack: a valley with an ice palace
// and a cabin, and a snowman built part by part. All of it original geometry,
// drawn here by numbers; `theme-winter.mjs` puts it into the manifest.
//
// Light and dark differ in their colors only, so every drawing is a function
// of a palette.

const r1 = (n) => String(Math.round(n * 10) / 10 + 0)
const p = (x, y) => `${r1(x)} ${r1(y)}`
const rgb = (r, g, b, a = 100) =>
  a === 100 ? `rgb(${r} ${g} ${b})` : `rgb(${r} ${g} ${b} / ${a}%)`
const stopsOf = (pairs) => pairs.map(([color, at]) => ({ color, at }))
/** A gradient from one point to another, in the drawing's units. */
const lin = (from, to, ...stops) => ({
  type: "linear",
  from,
  to,
  stops: stopsOf(stops),
})
const rad = (at, radius, ...stops) => ({
  type: "radial",
  at,
  radius,
  stops: stopsOf(stops),
})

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

const poly = (...points) => `M${points.map(([x, y]) => p(x, y)).join("L")}Z`
const oval = (x, y, rx, ry = rx) =>
  `M${p(x - rx, y)}a${r1(rx)} ${r1(ry)} 0 1 0 ${r1(rx * 2)} 0a${r1(rx)} ${r1(ry)} 0 1 0 ${r1(-rx * 2)} 0Z`

/** A smooth line through points; `closed` joins its ends. */
function curve(points, closed = false) {
  const n = points.length
  const at = (i) =>
    closed ? points[(i + n) % n] : points[Math.min(n - 1, Math.max(0, i))]
  let d = `M${p(...points[0])}`
  for (let i = 0; i < (closed ? n : n - 1); i++) {
    const [a, b, c, e] = [at(i - 1), at(i), at(i + 1), at(i + 2)]
    d += `C${p(b[0] + (c[0] - a[0]) / 6, b[1] + (c[1] - a[1]) / 6)} ${p(c[0] - (e[0] - b[0]) / 6, c[1] - (e[1] - b[1]) / 6)} ${p(...c)}`
  }
  return closed ? `${d}Z` : d
}

// ---------------------------------------------------------------- palettes

const DAY = {
  peak: rgb(238, 245, 255),
  peakFoot: rgb(226, 236, 251, 0),
  peakShade: rgb(168, 194, 232),
  peakShadeFoot: rgb(196, 214, 242, 0),
  far: rgb(204, 221, 246),
  farFoot: rgb(222, 233, 250, 0),
  mist: (a) => rgb(255, 255, 255, a),
  ice: rgb(236, 246, 255),
  iceMid: rgb(196, 220, 248),
  iceShade: rgb(146, 180, 230),
  iceDeep: rgb(150, 156, 222),
  iceFoot: rgb(214, 228, 250, 0),
  window: rgb(255, 206, 120),
  windowGlow: (a) => rgb(255, 206, 130, a),
  fir: rgb(104, 142, 178),
  firDeep: rgb(76, 114, 158),
  firFar: rgb(156, 186, 220),
  firSnow: rgb(250, 253, 255),
  hill: rgb(244, 249, 255),
  hillLow: rgb(212, 227, 248),
  hillShade: rgb(150, 182, 228),
  wood: rgb(142, 112, 104),
  woodDeep: rgb(104, 80, 82),
  // the snowman
  snow: [
    rgb(255, 255, 255),
    rgb(246, 250, 255),
    rgb(212, 227, 249),
    rgb(162, 190, 232),
    rgb(128, 160, 216),
  ],
  bounce: rgb(214, 204, 250, 70),
  dent: rgb(120, 158, 214),
  outline: rgb(118, 152, 208, 60),
  ground: rgb(70, 110, 176),
  coal: rgb(34, 44, 72),
  cheek: rgb(255, 148, 164),
  carrot: [rgb(255, 178, 92), rgb(244, 128, 48), rgb(206, 86, 28)],
  knit: [rgb(150, 132, 228), rgb(108, 92, 200), rgb(76, 64, 162)],
  trim: [rgb(236, 246, 255), rgb(190, 218, 248), rgb(132, 172, 224)],
  gem: [rgb(226, 246, 255), rgb(98, 176, 240), rgb(42, 104, 194)],
  twig: rgb(118, 88, 80),
  twigDeep: rgb(82, 60, 62),
  metal: rgb(74, 82, 116),
  bird: [rgb(108, 152, 214), rgb(66, 104, 172)],
  belly: rgb(255, 214, 190),
}
const NIGHT = {
  peak: rgb(146, 172, 224),
  peakFoot: rgb(72, 96, 156, 0),
  peakShade: rgb(56, 78, 138),
  peakShadeFoot: rgb(46, 66, 122, 0),
  far: rgb(62, 84, 144),
  farFoot: rgb(48, 68, 124, 0),
  mist: (a) => rgb(120, 156, 220, a * 0.42),
  ice: rgb(206, 230, 255),
  iceMid: rgb(122, 162, 224),
  iceShade: rgb(66, 98, 172),
  iceDeep: rgb(82, 84, 172),
  iceFoot: rgb(60, 86, 150, 0),
  window: rgb(255, 214, 130),
  windowGlow: (a) => rgb(255, 196, 110, a),
  fir: rgb(34, 54, 98),
  firDeep: rgb(22, 38, 76),
  firFar: rgb(50, 72, 126),
  firSnow: rgb(168, 194, 238),
  hill: rgb(136, 164, 218),
  hillLow: rgb(74, 100, 160),
  hillShade: rgb(46, 68, 124),
  wood: rgb(74, 62, 88),
  woodDeep: rgb(48, 42, 70),
  snow: [
    rgb(250, 253, 255),
    rgb(226, 238, 255),
    rgb(176, 200, 240),
    rgb(116, 144, 204),
    rgb(84, 108, 174),
  ],
  bounce: rgb(150, 220, 236, 46),
  dent: rgb(84, 114, 180),
  outline: rgb(40, 60, 118, 60),
  ground: rgb(8, 16, 44),
  coal: rgb(20, 26, 50),
  cheek: rgb(250, 134, 160),
  carrot: [rgb(255, 176, 98), rgb(236, 122, 54), rgb(178, 72, 34)],
  knit: [rgb(158, 142, 240), rgb(108, 94, 206), rgb(66, 56, 148)],
  trim: [rgb(230, 242, 255), rgb(170, 200, 242), rgb(104, 140, 204)],
  gem: [rgb(226, 248, 255), rgb(110, 196, 250), rgb(44, 108, 204)],
  twig: rgb(96, 74, 84),
  twigDeep: rgb(56, 44, 64),
  metal: rgb(34, 38, 70),
  bird: [rgb(122, 166, 232), rgb(64, 98, 172)],
  belly: rgb(255, 206, 184),
}

// --------------------------------------------------------------- landscape

/** All backdrops are this wide: a page's width at full size, and some. */
const W = 1240

/** A range of peaks: lit on the left, shaded on the right, each with ridges
 *  running down it. `peaks`: `[x, height, half its width]`. */
function range(height, peaks, c, seed) {
  const random = seeded(seed)
  const lit = []
  const shade = []
  const ribs = []
  for (const [x, tall, half] of peaks) {
    const top = height - tall
    const side = (dir, steps) =>
      Array.from({ length: steps }, (_, i) => {
        const t = (i + 1) / steps
        return [
          x + dir * half * t + (random() - 0.5) * half * 0.12 * (1 - t),
          top + tall * t ** 0.86 + (random() - 0.5) * tall * 0.05 * (1 - t),
        ]
      })
    const left = side(-1, 6)
    const right = side(1, 6)
    // The ridge between light and shade zigzags down from the top.
    const ridge = [
      [x, top],
      [x + half * 0.1, top + tall * 0.13],
      [x - half * 0.05, top + tall * 0.26],
      [x + half * 0.17, top + tall * 0.44],
      [x + half * 0.05, top + tall * 0.62],
      [x + half * 0.24, height],
    ]
    lit.push(poly(...left.slice().reverse(), ...ridge))
    shade.push(poly(...ridge, ...right.slice().reverse()))
    for (let i = 0; i < 3; i++) {
      const t = 0.24 + i * 0.17
      const bx = x - half * (0.12 + i * 0.13)
      const by = top + tall * t
      ribs.push(
        poly(
          [bx, by],
          [bx + half * 0.07, by + tall * 0.1],
          [bx - half * 0.02, by + tall * 0.24],
          [bx - half * 0.1, by + tall * 0.12]
        )
      )
    }
  }
  return {
    box: [W, height],
    shapes: [
      {
        d: shade.join(""),
        fill: lin(
          [0, 0],
          [0, height],
          [c.peakShade, 0],
          [c.peakShade, 34],
          [c.peakShadeFoot, 96]
        ),
      },
      {
        d: lit.join(""),
        fill: lin(
          [0, 0],
          [0, height],
          [c.peak, 0],
          [c.peak, 26],
          [c.peakFoot, 92]
        ),
      },
      {
        d: ribs.join(""),
        fill: lin([0, 0], [0, height], [c.peakShade, 0], [c.peakShadeFoot, 74]),
        opacity: 0.55,
      },
    ],
  }
}
const nearPeaks = (c) =>
  range(
    340,
    [
      [-10, 236, 190],
      [1010, 212, 170],
      [372, 116, 150],
      [860, 128, 150],
      [120, 316, 206],
      [262, 214, 150],
      [1130, 330, 214],
      [980, 174, 120],
      [1236, 238, 150],
    ],
    c,
    5
  )
/** The farthest: one pale line of peaks across the page. */
function farPeaks(c) {
  const height = 230
  const random = seeded(12)
  const points = [[-4, height]]
  for (let x = -4; x <= W + 4; x += 34) {
    const side = Math.abs(x / W - 0.5) * 2
    const up = points.length % 2 ? 1 : 0.62
    points.push([
      x,
      height - (70 + side ** 1.4 * 118 * (0.8 + random() * 0.4)) * up,
    ])
  }
  points.push([W + 4, height])
  return {
    box: [W, height],
    shapes: [
      {
        d: poly(...points),
        fill: lin([0, 20], [0, height], [c.far, 0], [c.farFoot, 94]),
      },
    ],
  }
}

/** A palace of ice: slender towers with crystal spires around a keep. */
function palace(c) {
  const height = 260
  const base = height
  const lit = []
  const shade = []
  const roofLit = []
  const roofShade = []
  const edges = []
  const windows = []
  const tower = (x, w, h, spire, floors) => {
    const top = base - h
    const m = x + w * 0.42
    lit.push(poly([x, base], [x, top], [m, top], [m, base]))
    shade.push(poly([m, base], [m, top], [x + w, top], [x + w, base]))
    // A crown wider than the tower, then the spire: a tall crystal.
    const o = w * 0.16
    lit.push(
      poly(
        [x - o, top],
        [x - o * 0.4, top - w * 0.24],
        [m, top - w * 0.24],
        [m, top + w * 0.1]
      )
    )
    shade.push(
      poly(
        [m, top + w * 0.1],
        [m, top - w * 0.24],
        [x + w + o * 0.4, top - w * 0.24],
        [x + w + o, top]
      )
    )
    const s = top - w * 0.24
    roofLit.push(
      poly(
        [x + w * 0.06, s],
        [x - w * 0.02, s - spire * 0.24],
        [x + w * 0.5, s - spire],
        [m, s]
      )
    )
    roofShade.push(
      poly(
        [m, s],
        [x + w * 0.5, s - spire],
        [x + w * 1.02, s - spire * 0.24],
        [x + w * 0.94, s]
      )
    )
    edges.push(
      `M${p(x + w * 0.5, s - spire)}L${p(m, s)}L${p(m, base - h * 0.2)}`
    )
    for (let i = 0; i < floors; i++) {
      const y = top + w * 0.5 + i * w * 1.15
      const wx = x + w * 0.58
      const ww = w * 0.17
      windows.push(
        `M${p(wx, y + ww * 2.2)}V${r1(y)}Q${p(wx + ww / 2, y - ww * 1.1)} ${p(wx + ww, y)}V${r1(y + ww * 2.2)}Z`
      )
    }
  }
  tower(152, 24, 84, 48, 1)
  tower(322, 24, 78, 44, 1)
  tower(178, 30, 116, 64, 2)
  tower(290, 30, 108, 60, 2)
  tower(204, 26, 92, 40, 1)
  tower(268, 26, 92, 40, 1)
  tower(226, 42, 146, 88, 3)
  // The wall in front, with a pointed gate.
  const wall = `M138 ${base}V${base - 44}h9v-7h9v7h9v-7h9v7h9v-7h9v7h9v-7h9v7h9v-7h9v7h9v-7h9v7h9v-7h9v7h9v-7h9v7h9v-7h9v7h9v-7h9v7h9v-7h9v7h12V${base}Z`
  const gate = `M234 ${base}V${base - 26}Q247 ${base - 48} 260 ${base - 26}V${base}Z`
  const down = (color, foot, from = 30) =>
    lin([0, 20], [0, base], [color, from], [foot, 100])
  return {
    box: [W, height],
    shapes: [
      { d: shade.join(""), fill: down(c.iceShade, c.iceFoot) },
      { d: lit.join(""), fill: down(c.iceMid, c.iceFoot) },
      { d: roofShade.join(""), fill: down(c.iceDeep, c.iceShade, 0) },
      { d: roofLit.join(""), fill: down(c.ice, c.iceMid, 0) },
      { d: edges.join(""), stroke: c.ice, strokeWidth: 1, opacity: 0.8 },
      {
        d: `M140 ${base - 110}H354V${base}H140Z`,
        fill: rad(
          [247, base - 22],
          100,
          [c.windowGlow(40), 0],
          [c.windowGlow(12), 45],
          [c.windowGlow(0), 100]
        ),
      },
      { d: windows.join(""), fill: c.window },
      {
        d: wall,
        fill: lin([0, base - 52], [0, base], [c.iceMid, 0], [c.iceFoot, 100]),
      },
      {
        d: gate,
        fill: lin(
          [0, base - 40],
          [0, base],
          [c.windowGlow(90), 0],
          [c.windowGlow(20), 100]
        ),
      },
    ],
  }
}

/** A fir: tiers of boughs that hang a little, each with snow on it. Answers
 *  the paths of its boughs, their shaded side and the snow. */
function fir(x, base, tall, random) {
  // Whole pixels do for a large one.
  const p = (a, b) =>
    tall > 90 ? `${Math.round(a)} ${Math.round(b)}` : `${r1(a)} ${r1(b)}`
  const tiers = Math.max(3, Math.round(3 + tall / 52))
  const half = tall * 0.3
  let boughs = ""
  let dark = ""
  let snow = ""
  for (let i = tiers - 1; i >= 0; i--) {
    const t = i / tiers
    const top = base - tall + tall * t * 0.86
    const foot = base - tall * 0.05 - tall * 0.86 * (1 - (i + 1) / tiers)
    const w = half * (0.26 + 0.74 * ((i + 1) / tiers) ** 0.9)
    const l = w * (0.94 + random() * 0.12)
    const r = w * (0.94 + random() * 0.12)
    const drop = tall * 0.035
    boughs +=
      `M${p(x, top)}Q${p(x - l * 0.28, foot - (foot - top) * 0.36)} ${p(x - l, foot + drop)}` +
      `Q${p(x - l * 0.62, foot + drop * 0.2)} ${p(x - l * 0.44, foot + drop * 1.3)}` +
      `Q${p(x - l * 0.2, foot + drop * 0.2)} ${p(x, foot + drop * 1.5)}` +
      `Q${p(x + r * 0.24, foot + drop * 0.2)} ${p(x + r * 0.46, foot + drop * 1.3)}` +
      `Q${p(x + r * 0.62, foot + drop * 0.2)} ${p(x + r, foot + drop)}` +
      `Q${p(x + r * 0.28, foot - (foot - top) * 0.36)} ${p(x, top)}Z`
    dark +=
      `M${p(x, top)}Q${p(x + r * 0.28, foot - (foot - top) * 0.36)} ${p(x + r, foot + drop)}` +
      `Q${p(x + r * 0.62, foot + drop * 0.2)} ${p(x + r * 0.46, foot + drop * 1.3)}L${p(x + r * 0.1, foot)}Z`
    // Snow on the upper part of the tier, hanging down in rounds.
    const deep = foot - (foot - top) * 0.26
    const [a, b] = [l * 0.56, r * 0.5]
    snow +=
      `M${p(x, top)}Q${p(x - l * 0.25, foot - (foot - top) * 0.42)} ${p(x - l * 0.8, foot + drop * 0.2)}` +
      `Q${p(x - a, foot + drop * 0.7)} ${p(x - a * 0.72, deep + drop)}` +
      `Q${p(x - a * 0.36, foot + drop * 0.4)} ${p(x - a * 0.04, deep)}` +
      `Q${p(x + b * 0.34, foot)} ${p(x + b * 0.6, deep + drop * 0.4)}` +
      `Q${p(x + b, foot + drop * 0.3)} ${p(x + r * 0.74, foot + drop * 0.1)}` +
      `Q${p(x + r * 0.24, foot - (foot - top) * 0.42)} ${p(x, top)}Z`
  }
  return { boughs, dark, snow }
}

/** A fir far away: a jagged outline, and snow on its left side. */
function smallFir(x, base, tall) {
  const n = Math.round
  const tiers = 3
  const half = tall * 0.27
  const left = []
  const right = []
  const lit = []
  for (let i = 1; i <= tiers; i++) {
    const y = base - tall + (tall * i) / tiers
    const w = half * (0.34 + 0.66 * (i / tiers))
    left.push([x - w, y], [x - w * 0.45, y - 2])
    right.push([x + w, y], [x + w * 0.45, y - 2])
    lit.push([x - w * 0.9, y - 1], [x - w * 0.2, y - tall * 0.12])
  }
  const line = (points) => points.map(([a, b]) => `${n(a)} ${n(b)}`).join("L")
  const tip = [x, base - tall]
  return {
    boughs: `M${line([tip, ...right.slice(0, -1), ...left.slice(0, -1).reverse()])}Z`,
    dark: "",
    snow: `M${line([tip, ...lit.reverse()])}Z`,
  }
}

/** Firs on a hill. `trees`: `[x, height]`, `line`: the hill's top. */
function woods(height, trees, line, colors, seed, small = false) {
  const random = seeded(seed)
  const all = { boughs: "", dark: "", snow: "" }
  const topAt = (x) => {
    let i = line.findIndex(([lx]) => lx >= x)
    if (i < 1) i = 1
    const [a, b] = [line[i - 1], line[i]]
    return a[1] + ((b[1] - a[1]) * (x - a[0])) / (b[0] - a[0])
  }
  for (const [x, tall] of trees) {
    const one = small
      ? smallFir(x, topAt(x) + 4, tall)
      : fir(x, topAt(x) + 6, tall, random)
    for (const key of Object.keys(all)) all[key] += one[key]
  }
  const hill = `${curve(line)}L${p(line.at(-1)[0], height)}L${p(line[0][0], height)}Z`
  const under = `${curve(line.map(([x, y]) => [x, y + 9]))}L${p(line.at(-1)[0], height)}L${p(line[0][0], height)}Z`
  const top = Math.min(...line.map(([, y]) => y))
  return {
    box: [W, height],
    shapes: [
      { d: all.boughs, fill: colors.tree },
      { d: all.snow, fill: colors.snow, opacity: 0.94 },
      ...(all.dark ? [{ d: all.dark, fill: colors.deep, opacity: 0.3 }] : []),
      {
        d: hill,
        fill: lin([0, top], [0, height], [colors.hill, 0], [colors.low, 100]),
      },
      { d: under, fill: colors.shade, opacity: 0.12 },
    ],
  }
}
const farWoods = (c) => {
  const random = seeded(64)
  const trees = []
  for (let x = 10; x < W; x += 13 + random() * 17) {
    const side = Math.abs(x / W - 0.5) * 2
    if (side < 0.3) continue
    trees.push([x, 26 + side * 34 + random() * 16])
  }
  return woods(
    150,
    trees,
    [
      [-10, 66],
      [150, 74],
      [330, 98],
      [520, 112],
      [700, 110],
      [880, 94],
      [1060, 72],
      [W + 10, 60],
    ],
    {
      tree: c.firFar,
      deep: c.peakShade,
      snow: c.hill,
      hill: c.hillLow,
      low: c.hillLow,
      shade: c.hillShade,
    },
    3,
    true
  )
}
const nearWoods = (c) =>
  woods(
    300,
    [
      [22, 158],
      [96, 106],
      [152, 76],
      [198, 52],
      [58, 200],
      [1046, 50],
      [1102, 92],
      [1222, 150],
      [1168, 188],
    ],
    [
      [-10, 214],
      [120, 220],
      [290, 244],
      [470, 256],
      [640, 250],
      [800, 238],
      [960, 242],
      [1100, 228],
      [W + 10, 210],
    ],
    {
      tree: c.fir,
      deep: c.firDeep,
      snow: c.firSnow,
      hill: c.hill,
      low: c.hillLow,
      shade: c.hillShade,
    },
    8
  )

/** A cabin with light in its windows, and what they throw on the snow. */
function cabin(c) {
  const height = 120
  const x = 772
  const base = 112
  return {
    box: [W, height],
    shapes: [
      {
        d: oval(x + 30, base - 14, 78, 46),
        fill: rad(
          [x + 30, base - 14],
          78,
          [c.windowGlow(34), 0],
          [c.windowGlow(0), 100]
        ),
      },
      // chimney and its smoke
      {
        d: curve([
          [x + 58, 40],
          [x + 62, 30],
          [x + 56, 21],
          [x + 64, 11],
          [x + 60, 2],
        ]),
        stroke: c.mist(100),
        strokeWidth: 5,
        opacity: 0.34,
      },
      {
        d: poly([x + 52, 62], [x + 52, 42], [x + 63, 42], [x + 63, 68]),
        fill: c.woodDeep,
      },
      {
        d: poly([x + 50, 44], [x + 50, 39], [x + 65, 39], [x + 65, 44]),
        fill: c.firSnow,
      },
      // walls: the gable, then the long side
      {
        d: poly([x, base], [x, 78], [x + 20, 56], [x + 40, 78], [x + 40, base]),
        fill: c.wood,
      },
      {
        d: poly([x + 40, base], [x + 40, 78], [x + 78, 78], [x + 78, base]),
        fill: c.woodDeep,
      },
      {
        d: [86, 94, 102].map((y) => `M${x} ${y}H${x + 78}`).join(""),
        stroke: c.woodDeep,
        strokeWidth: 1,
        opacity: 0.6,
      },
      // windows and door
      {
        d: `M${x + 13} 98V84h14v14ZM${x + 48} 98V86h9v12ZM${x + 63} 98V86h9v12Z`,
        fill: c.window,
      },
      {
        d: `M${x + 20} 84v14M${x + 13} 91h14M${x + 52.5} 86v12M${x + 67.5} 86v12`,
        stroke: c.woodDeep,
        strokeWidth: 1.1,
      },
      // the roof, thick with snow
      {
        d: curve(
          [
            [x - 7, 83],
            [x + 4, 66],
            [x + 20, 48],
            [x + 40, 46],
            [x + 62, 48],
            [x + 78, 62],
            [x + 87, 80],
            [x + 80, 85],
            [x + 62, 80],
            [x + 45, 84],
            [x + 38, 74],
            [x + 20, 58],
            [x + 6, 78],
            [x - 2, 87],
          ],
          true
        ),
        fill: lin(
          [0, 46],
          [0, 86],
          [c.snow[0], 0],
          [c.snow[2], 62],
          [c.snow[3], 100]
        ),
      },
    ],
  }
}

/** Mist lying in the valley, thickest a little above the ground. */
const mist = (c) => ({
  box: [W, 190],
  shapes: [
    {
      d: `M0 0H${W}V190H0Z`,
      fill: lin(
        [0, 0],
        [0, 190],
        [c.mist(0), 0],
        [c.mist(14), 26],
        [c.mist(46), 54],
        [c.mist(58), 72],
        [c.mist(30), 100]
      ),
    },
  ],
})

/** Northern lights: ribbons that wander over the sky, soft because each is
 *  the same line many times, thinner and thinner. */
function aurora() {
  const shapes = []
  const ribbon = (line, wide, color, strength) => {
    const steps = 16
    for (let i = 0; i < steps; i++) {
      // Shifted a little, so that it is brighter along its lower edge.
      const down = (wide * i) / steps / 3.2
      shapes.push({
        d: curve(
          line.map(([x, y]) => [x / 2, Math.round((y + down) * 5) / 10])
        ),
        stroke: color,
        strokeWidth: Math.round((wide * (1 - i / steps)) / 2),
        opacity: strength,
      })
    }
  }
  ribbon(
    [
      [-60, 210],
      [110, 150],
      [270, 176],
      [430, 112],
      [590, 126],
      [740, 52],
      [900, -130],
    ],
    128,
    rgb(88, 236, 206),
    0.027
  )
  ribbon(
    [
      [330, -150],
      [530, 56],
      [760, 128],
      [920, 104],
      [1080, 150],
      [1300, 96],
    ],
    112,
    rgb(166, 132, 255),
    0.031
  )
  ribbon(
    [
      [560, 126],
      [760, 178],
      [930, 162],
      [1090, 210],
      [1300, 168],
    ],
    70,
    rgb(92, 214, 236),
    0.012
  )
  // At half its size: it is as soft as that anyway.
  return { box: [W / 2, 160], shapes }
}

// ----------------------------------------------------------------- snowman

/** A ball of snow, not quite round, lit from the upper left, with light
 *  thrown back from the ground at its lower right. */
function ball(w, h, c, seed) {
  const random = seeded(seed)
  const [cx, cy] = [w / 2, h / 2]
  const outline = Array.from({ length: 14 }, (_, i) => {
    const a = (i / 14) * Math.PI * 2
    const k = 0.972 + random() * 0.026
    return [cx + Math.cos(a) * cx * k, cy + Math.sin(a) * cy * k]
  })
  const body = curve(outline, true)
  const big = Math.max(w, h)
  const dents = Array.from({ length: 7 }, () => {
    const a = random() * Math.PI * 2
    const far = 0.2 + random() * 0.56
    return oval(
      cx + Math.cos(a) * cx * far,
      cy + Math.sin(a) * cy * far,
      w * (0.03 + random() * 0.045),
      h * (0.014 + random() * 0.018)
    )
  }).join("")
  const specks = Array.from({ length: 16 }, () => {
    const a = random() * Math.PI * 2
    const far = random() * 0.8
    return oval(
      cx + Math.cos(a) * cx * far,
      cy + Math.sin(a) * cy * far,
      0.5 + random() * 0.8
    )
  }).join("")
  return {
    box: [w, h],
    shapes: [
      {
        d: body,
        fill: rad(
          [w * 0.36, h * 0.27],
          big * 0.8,
          [c.snow[0], 0],
          [c.snow[1], 34],
          [c.snow[2], 64],
          [c.snow[3], 88],
          [c.snow[4], 100]
        ),
      },
      {
        d: body,
        fill: rad(
          [w * 0.44, h * 0.38],
          big * 0.6,
          [c.bounce.replace(/ \/ .*\)/, " / 0%)"), 0],
          [c.bounce.replace(/ \/ .*\)/, " / 0%)"), 76],
          [c.bounce, 100]
        ),
      },
      { d: dents, fill: c.dent, opacity: 0.16 },
      { d: specks, fill: c.snow[0], opacity: 0.9 },
      { d: body, stroke: c.outline, strokeWidth: 0.8 },
    ],
  }
}
/** Lumps that show a ball is rolling. */
function lumps(c) {
  const random = seeded(77)
  let d = ""
  for (let i = 0; i < 11; i++) {
    const a = (i / 11) * Math.PI * 2 + random()
    const far = 12 + random() * 26
    const [x, y] = [50 + Math.cos(a) * far, 50 + Math.sin(a) * far]
    const s = 4 + random() * 6
    d += `M${p(x - s, y)}Q${p(x, y - s * 0.9)} ${p(x + s, y + s * 0.2)}Q${p(x, y - s * 0.2)} ${p(x - s, y)}Z`
  }
  return { box: [100, 100], shapes: [{ d, fill: c.dent, opacity: 0.55 }] }
}

/** Soft darkness under something. */
const shadow = (c, a) => ({
  box: [100, 100],
  shapes: [
    {
      d: "M0 0H100V100H0Z",
      // An ellipse: the drawing is stretched to its box.
      fill: rad(
        [50, 50],
        50,
        [c.replace(")", ` / ${a}%)`), 0],
        [c.replace(")", " / 0%)"), 100]
      ),
    },
  ],
})
function eyes(c) {
  const one = (x) => [
    {
      d: oval(x, 9, 4.6, 6.2),
      fill: rad([x - 1, 6], 9, [rgb(74, 88, 134), 0], [c.coal, 70]),
    },
    {
      d: oval(x - 1.5, 6.3, 1.7, 2) + oval(x + 1.5, 11.6, 0.8),
      fill: rgb(255, 255, 255),
    },
  ]
  return { box: [46, 18], shapes: [...one(8), ...one(38)] }
}
const cheeks = (c) => ({
  box: [62, 14],
  shapes: [8, 54].map((x) => ({
    d: oval(x, 7, 7.5, 6),
    fill: rad(
      [x, 7],
      7.5,
      [c.cheek.replace(")", " / 62%)"), 0],
      [c.cheek.replace(")", " / 0%)"), 100]
    ),
  })),
})
const smile = (c) => ({
  box: [22, 10],
  shapes: [
    { d: "M2.5 2.5Q11 10.5 19.5 2.5", stroke: c.coal, strokeWidth: 1.9 },
    {
      d: "M1.2 3.2Q2 1.6 3.8 1.5M20.8 3.2Q20 1.6 18.2 1.5",
      stroke: c.coal,
      strokeWidth: 1.4,
    },
  ],
})
/** The carrot points at us and a little to the left. */
const carrot = (c) => ({
  box: [34, 18],
  shapes: [
    {
      d: "M31.5 4.2C34 7 33.8 12.4 31 15C27 17 20 15.6 13 13.4C8 11.8 3 10.6 1.4 9C3 6.6 9 5.4 15 4C21 2.4 28 1.6 31.5 4.2Z",
      fill: lin(
        [14, 2],
        [17, 17],
        [c.carrot[0], 0],
        [c.carrot[1], 48],
        [c.carrot[2], 100]
      ),
    },
    {
      d: "M25 3.2Q26.4 5.6 25.6 7.6M19.4 14.6Q18.4 12.6 19 10.8M13.4 5Q14.4 6.6 14 8",
      stroke: c.carrot[2],
      strokeWidth: 0.9,
      opacity: 0.75,
    },
    {
      d: "M10 6.6Q18 4.2 26 4.6",
      stroke: rgb(255, 226, 180),
      strokeWidth: 1.1,
      opacity: 0.7,
    },
  ],
})
/** A cut crystal for a button. */
const gem = (c) => ({
  box: [14, 14],
  shapes: [
    {
      d: poly([7, 0.6], [12.6, 4], [12.6, 10], [7, 13.4], [1.4, 10], [1.4, 4]),
      fill: lin(
        [2, 1],
        [12, 13],
        [c.gem[0], 0],
        [c.gem[1], 45],
        [c.gem[2], 100]
      ),
    },
    {
      d: poly([7, 3.4], [10, 5.4], [10, 8.8], [7, 10.6], [4, 8.8], [4, 5.4]),
      fill: c.gem[0],
      opacity: 0.5,
    },
    {
      d: "M7 .6V3.4M12.6 4L10 5.4M1.4 4L4 5.4",
      stroke: rgb(255, 255, 255),
      strokeWidth: 0.6,
      opacity: 0.8,
    },
  ],
})

/** A bobble hat: ribbed crown, a cuff of pale wool with a crystal, a bobble
 *  that has seen some snow. It sits a little askew. */
function hat(c) {
  const ribs = [30, 40, 51, 62, 72]
    .map(
      (x) =>
        `M${p(51 + (x - 51) * 0.3, 17)}Q${p(x - (51 - x) * 0.35, 30)} ${p(x + (x - 51) * 0.28, 50)}`
    )
    .join("")
  const wool = Array.from(
    { length: 13 },
    (_, i) =>
      `M${r1(12 + i * 6.4)} 47Q${r1(14.4 + i * 6.4)} 54 ${r1(12 + i * 6.4)} 61`
  ).join("")
  const bobble = Array.from({ length: 16 }, (_, i) => {
    const a = (i / 16) * Math.PI * 2
    return [
      51 + Math.cos(a) * (i % 2 ? 11.6 : 9.6),
      10.6 + Math.sin(a) * (i % 2 ? 10.6 : 8.8),
    ]
  })
  return {
    box: [102, 66],
    shapes: [
      {
        d: "M17 51C17 28 32 15 51 15C70 15 85 28 85 51Z",
        fill: rad(
          [38, 24],
          58,
          [c.knit[0], 0],
          [c.knit[1], 56],
          [c.knit[2], 100]
        ),
      },
      { d: ribs, stroke: c.knit[2], strokeWidth: 1.5, opacity: 0.55 },
      // A row of small stars knitted in.
      {
        d: [28, 40, 51, 62, 74]
          .map((x) => {
            const y = 37 - Math.cos((x - 51) / 24) * 3
            return `M${p(x, y - 3)}V${r1(y + 3)}M${p(x - 2.6, y - 1.5)}L${p(x + 2.6, y + 1.5)}M${p(x + 2.6, y - 1.5)}L${p(x - 2.6, y + 1.5)}`
          })
          .join(""),
        stroke: c.trim[0],
        strokeWidth: 1.1,
        opacity: 0.92,
      },
      {
        d: "M11 50C12 45 18 45.4 26 46.6C42 48.8 60 48.8 76 46.6C84 45.4 90 45 91 50C92.4 56 91 62.4 85 63.2C62 66.4 40 66.4 17 63.2C11 62.4 9.6 56 11 50Z",
        fill: lin(
          [0, 45],
          [0, 66],
          [c.trim[0], 0],
          [c.trim[1], 62],
          [c.trim[2], 100]
        ),
      },
      { d: wool, stroke: c.trim[2], strokeWidth: 1.1, opacity: 0.6 },
      {
        d: curve(bobble, true),
        fill: rad(
          [47, 6],
          17,
          [c.trim[0], 0],
          [c.trim[1], 58],
          [c.trim[2], 100]
        ),
      },
      {
        d: "M45 7Q48 10 46 14M52 4Q51 9 55 12M57 9Q54 13 56 17",
        stroke: c.trim[2],
        strokeWidth: 0.9,
        opacity: 0.6,
      },
      // the crystal
      {
        d: poly([51, 46.5], [57, 54.5], [51, 65], [45, 54.5]),
        fill: lin(
          [46, 47],
          [56, 64],
          [c.gem[0], 0],
          [c.gem[1], 46],
          [c.gem[2], 100]
        ),
      },
      {
        d: "M51 46.5L49 54.5L51 65M45 54.5H57",
        stroke: rgb(255, 255, 255),
        strokeWidth: 0.7,
        opacity: 0.85,
      },
    ],
  }
}
/** Snow that settled on the hat in the meantime. */
const hatSnow = (c) => ({
  box: [102, 34],
  shapes: [
    {
      d:
        curve(
          [
            [40, 8],
            [43, 1.6],
            [51, -0.6],
            [59, 1.6],
            [62.6, 8],
            [57, 6.6],
            [51, 8],
            [45, 6.4],
          ],
          true
        ) +
        curve(
          [
            [21, 33],
            [24, 24],
            [32, 16.6],
            [41, 13.6],
            [45, 17],
            [39, 20],
            [36, 25],
            [29, 26],
            [26, 31.6],
          ],
          true
        ),
      fill: lin(
        [0, 0],
        [0, 34],
        [c.snow[0], 0],
        [c.snow[1], 50],
        [c.snow[2], 100]
      ),
    },
  ],
})

/** A knitted scarf: once around, one end hanging down in front. */
function scarf(c) {
  const wrap =
    "M6 13C10 7 20 12 46 14C72 12 82 7 86 13C89 19 86 27 80 29C66 34 56 35 46 35C36 35 26 34 12 29C6 27 3 19 6 13Z"
  const tail =
    "M58 27C66 26 73 27 76 30C79 42 82 55 82 68C76 71 68 72 62 70.6C62 56 61 41 57 32Z"
  const fringe = [63.6, 67.6, 71.6, 75.6, 79.6]
    .map(
      (x, i) => `M${p(x, 70 - (i > 2 ? 1 : 0))}L${p(x + (i - 2) * 0.7, 77.4)}`
    )
    .join("")
  return {
    box: [92, 80],
    shapes: [
      { d: fringe, stroke: c.knit[1], strokeWidth: 2.2 },
      {
        d: tail,
        fill: lin(
          [56, 30],
          [84, 60],
          [c.knit[2], 0],
          [c.knit[1], 38],
          [c.knit[0], 100]
        ),
      },
      {
        d: "M60.6 47.6C67 49 74 48.6 80.4 46.6L81 51.4C74.6 53.4 67.6 53.8 61.2 52.4ZM61.8 59.4C68 60.8 75.6 60.4 81.8 58.4L82 63C76 65 68.4 65.4 62 64Z",
        fill: c.trim[0],
        opacity: 0.94,
      },
      {
        d: wrap,
        fill: lin(
          [20, 9],
          [28, 36],
          [c.knit[0], 0],
          [c.knit[1], 52],
          [c.knit[2], 100]
        ),
      },
      {
        d: "M19 11.4C17 18 17.6 25 21 31.6L27 32.8C23.4 26 23 19 25 12.4ZM38 13.8C37 20 37.4 28 39.4 34.8L45.4 35C43.4 28 43 20.6 44 14ZM63 13C64 19.6 63.6 27.6 61.4 34L67.4 32.8C69.6 26.4 70 18.6 69 12.2Z",
        fill: c.trim[0],
        opacity: 0.94,
      },
      {
        d: "M8 21C20 25.6 34 26.6 46 26.6C58 26.6 72 25.6 84 21",
        stroke: c.knit[2],
        strokeWidth: 1,
        opacity: 0.34,
      },
      {
        d: "M57 28C60 33 61 37 61.4 42L66 34C66.6 31 64 28.6 62 27.6Z",
        fill: c.knit[2],
        opacity: 0.45,
      },
    ],
  }
}

/** An arm of twig, reaching up to the left, with snow on it. */
const armUp = (c) => ({
  box: [62, 50],
  shapes: [
    {
      d: "M60 45C46 39 36 33 24 21C20 17 15 11 10 4M31 27C24 27 15 27 5 24M21 18C22 13 23 8 22 3",
      stroke: c.twigDeep,
      strokeWidth: 4.2,
    },
    {
      d: "M60 44.4C46 38 36 32 24 20.2C20 16 15 10.4 10 3.6M31 26.4C24 26.4 15 26.2 5 23.4M21 17.4C22 12.6 23 7.6 22 2.8",
      stroke: c.twig,
      strokeWidth: 2.4,
    },
    {
      d: "M57 41.4C48 37.6 40 33 33.6 27.6M28.4 24.6C22 24.8 15 24.4 9 22.8",
      stroke: c.snow[1],
      strokeWidth: 2.3,
    },
  ],
})
/** The other one, held out for the lantern. */
const armOut = (c) => ({
  box: [60, 34],
  shapes: [
    {
      d: "M2 26C14 24 28 19 46 10C50 8 54 6 58 5M37 15C42 17 48 18 54 18M43 11C44 8 46 4 49 2",
      stroke: c.twigDeep,
      strokeWidth: 4.2,
    },
    {
      d: "M2 25.4C14 23.2 28 18.2 46 9.4C50 7.4 54 5.4 58 4.4M37 14.4C42 16.4 48 17.4 54 17.4M43 10.4C44 7.4 46 3.6 49 1.8",
      stroke: c.twig,
      strokeWidth: 2.4,
    },
    { d: "M5 23C14 21.4 26 17 37 11.6", stroke: c.snow[1], strokeWidth: 2.3 },
  ],
})
/** A lantern on a ring, a flame in it. */
const lantern = (c) => ({
  box: [30, 46],
  shapes: [
    {
      d: "M15 1.5V8M15 8C9 8 8 12 8 14M15 8C21 8 22 12 22 14",
      stroke: c.metal,
      strokeWidth: 1.6,
    },
    { d: poly([5, 18], [15, 11.6], [25, 18]), fill: c.metal },
    {
      d: "M6.6 18H23.4L22 38H8Z",
      fill: rad(
        [15, 29],
        13,
        [rgb(255, 246, 206), 0],
        [rgb(255, 208, 116), 52],
        [rgb(240, 152, 60), 100]
      ),
    },
    {
      d: "M15 22.6C18.6 27 18.8 30 18 32.4C17.2 34.6 12.8 34.6 12 32.4C11.2 30 12.6 27 15 22.6Z",
      fill: rgb(255, 255, 240),
    },
    {
      d: "M6.6 18L8 38M23.4 18L22 38M15 18V22M11.4 38V18.4M18.6 38V18.4",
      stroke: c.metal,
      strokeWidth: 1.2,
      opacity: 0.85,
    },
    { d: "M5.6 37.6H24.4V41.4H5.6Z", fill: c.metal },
    {
      d: curve(
        [
          [4.4, 18.4],
          [8, 13.4],
          [15, 9.8],
          [22, 13.4],
          [25.8, 18.4],
          [20, 16.6],
          [15, 17.6],
          [10, 16.4],
        ],
        true
      ),
      fill: c.snow[1],
    },
  ],
})
const halo = (strength) => ({
  box: [100, 100],
  shapes: [
    {
      d: "M0 0H100V100H0Z",
      fill: rad(
        [50, 50],
        50,
        [rgb(255, 214, 130, strength), 0],
        [rgb(255, 196, 110, strength * 0.42), 38],
        [rgb(255, 190, 110, 0), 100]
      ),
    },
  ],
})
/** A small round bird, all fluffed up against the cold. */
const bird = (c) => ({
  box: [32, 30],
  shapes: [
    { d: "M24 17L31.4 13.6L30 18.4L25 21Z", fill: c.bird[1] },
    { d: "M13 26V29.4M18 26V29.4", stroke: c.carrot[2], strokeWidth: 1.2 },
    {
      d: "M3.6 14C3.6 6.6 9 2.4 15 2.4C22.6 2.4 27.4 8 27.4 15.4C27.4 22.4 22 27 15.4 27C8.4 27 3.6 21.6 3.6 14Z",
      fill: rad([11, 8], 21, [c.bird[0], 0], [c.bird[0], 40], [c.bird[1], 100]),
    },
    {
      d: "M4 13C6 9.4 10 9.6 13.4 12.4C17.4 15.8 18.6 21.6 15.6 26.8C8.8 27.2 3.4 21.6 4 13Z",
      fill: rad([9, 16], 13, [rgb(255, 244, 232), 0], [c.belly, 100]),
    },
    {
      d: "M17 12C22 11.4 26 15 26.4 19.6C22 22.4 17.6 20 17 12Z",
      fill: c.bird[1],
      opacity: 0.8,
    },
    { d: "M4.2 11.4L0.4 13L4 14.4Z", fill: c.carrot[1] },
    { d: oval(8.8, 9.4, 1.5), fill: c.coal },
    { d: oval(8.3, 8.9, 0.5), fill: rgb(255, 255, 255) },
  ],
})
const breath = (c) => ({
  box: [36, 24],
  shapes: [
    [12, 14, 9],
    [21, 10, 9],
    [27, 15, 7],
  ].map(([x, y, r]) => ({
    d: oval(x, y, r),
    fill: rad(
      [x, y],
      r,
      [c.breath ?? rgb(255, 255, 255, 70), 0],
      [rgb(255, 255, 255, 0), 100]
    ),
  })),
})

// ----------------------------------------------------------------- the page

function drawings(c, night) {
  return {
    "far-peaks": farPeaks(c),
    peaks: nearPeaks(c),
    palace: palace(c),
    mist: mist(c),
    "far-woods": farWoods(c),
    cabin: cabin(c),
    woods: nearWoods(c),
    "ball-base": ball(124, 106, c, 3),
    "ball-body": ball(94, 82, c, 14),
    "ball-head": ball(86, 78, c, 25),
    lumps: lumps(c),
    shadow: shadow(c.ground, night ? 60 : 34),
    contact: shadow(c.ground, night ? 62 : 40),
    eyes: eyes(c),
    cheeks: cheeks(c),
    smile: smile(c),
    carrot: carrot(c),
    gem: gem(c),
    hat: hat(c),
    "hat-snow": hatSnow(c),
    scarf: scarf(c),
    "arm-up": armUp(c),
    "arm-out": armOut(c),
    lantern: lantern(c),
    halo: halo(night ? 62 : 40),
    bird: bird(c),
    breath: breath({
      breath: night ? rgb(214, 232, 255, 66) : rgb(160, 190, 232, 70),
    }),
  }
}

/** The figure, in its own pixels: 236 wide, 284 high, its feet at the
 *  bottom. The arms come late but are behind the middle ball. */
const figure = (name) => {
  const button = (y, after) => ({
    art: name("gem"),
    box: [111, y, 14, 14],
    after,
    enter: "grow",
    seconds: 0.45,
  })
  const ball = (key, box, after, seconds) => ({
    art: name(key),
    marks: name("lumps"),
    box,
    after,
    enter: "roll",
    seconds,
  })
  return {
    size: [236, 284],
    at: 86,
    parts: [
      { art: name("shadow"), box: [26, 262, 184, 26], after: 0.8, seconds: 3 },
      ball("ball-base", [56, 178, 124, 106], 0.6, 3.2),
      {
        art: name("contact"),
        box: [72, 180, 92, 20],
        after: 6.2,
        seconds: 0.8,
      },
      {
        art: name("arm-out"),
        box: [154, 121, 60, 34],
        after: 14.6,
        enter: "grow",
        seconds: 0.7,
      },
      {
        art: name("arm-up"),
        box: [20, 101, 62, 50],
        after: 14.2,
        enter: "grow",
        seconds: 0.7,
      },
      ball("ball-body", [71, 114, 94, 82], 4.2, 2.9),
      button(163, 12.8),
      button(202, 13.1),
      button(228, 13.4),
      ball("ball-head", [72, 42, 92, 84], 7.6, 2.8),
      { art: name("cheeks"), box: [84, 89, 66, 15], after: 11.6, seconds: 0.9 },
      {
        art: name("smile"),
        box: [105, 105, 22, 10],
        after: 11.9,
        seconds: 0.5,
        follow: 1,
      },
      {
        art: name("eyes"),
        box: [94, 75, 46, 18],
        after: 10.8,
        enter: "grow",
        seconds: 0.45,
        idle: "blink",
        follow: 2.4,
      },
      {
        art: name("carrot"),
        box: [90, 89, 30, 16],
        after: 11.2,
        enter: "grow",
        seconds: 0.6,
        follow: 1.6,
      },
      {
        art: name("scarf"),
        box: [70, 110, 96, 83],
        after: 15.8,
        enter: "grow",
        seconds: 0.7,
      },
      {
        art: name("hat"),
        box: [66, 4, 104, 67],
        after: 17,
        enter: "drop",
        seconds: 0.9,
      },
      {
        art: name("halo"),
        box: [154, 93, 120, 120],
        after: 19.6,
        seconds: 1.6,
      },
      {
        art: name("lantern"),
        box: [196, 123, 30, 46],
        after: 18.6,
        enter: "grow",
        seconds: 0.7,
        idle: "swing",
      },
      {
        art: name("bird"),
        box: [30, 90, 32, 30],
        after: 21.4,
        enter: "drop",
        seconds: 1.1,
        idle: "hop",
      },
      {
        art: name("breath"),
        box: [62, 100, 36, 24],
        after: 13.6,
        seconds: 0.3,
        idle: "puff",
      },
      { art: name("hat-snow"), box: [66, 3, 104, 35], after: 30, seconds: 9 },
    ],
  }
}

/** The drawings by name and the page of each mode. */
export function welcomePage() {
  const art = {}
  const mode = (c, tag, page) => {
    const name = (key) => `${key}-${tag}`
    for (const [key, drawing] of Object.entries(drawings(c, tag === "night"))) {
      art[name(key)] = drawing
    }
    return {
      sky: page.sky,
      backdrop: [
        { art: name("far-peaks"), height: 230, bottom: 70, opacity: 0.8 },
        { art: name("peaks"), height: 340, bottom: 30, opacity: page.peaks },
        { art: name("palace"), height: 260, bottom: 66, opacity: page.palace },
        { art: name("mist"), height: 190, bottom: 40 },
        { art: name("far-woods"), height: 150, bottom: 26 },
        { art: name("cabin"), height: 120, bottom: 52 },
        { art: name("woods"), height: 300, bottom: -4 },
      ],
      pile: page.pile,
      particles: page.particles,
      figure: figure(name),
    }
  }
  const sky = (...stops) => stops
  const light = mode(DAY, "day", {
    peaks: 0.9,
    palace: 0.96,
    sky: sky(
      // The morning sun, low on the right, and its haze.
      { type: "art", art: "sun", at: [90, 12], size: [300, 300] },
      {
        type: "radial",
        at: [86, 20],
        size: [52, 62],
        stops: stopsOf([
          [rgb(255, 232, 196, 60), 0],
          [rgb(255, 224, 214, 26), 46],
          [rgb(255, 224, 224, 0), 100],
        ]),
      },
      {
        type: "linear",
        angle: 180,
        stops: stopsOf([
          [rgb(196, 220, 250, 30), 0],
          [rgb(226, 232, 252, 20), 55],
          [rgb(255, 238, 230, 46), 82],
          [rgb(255, 255, 255, 40), 100],
        ]),
      }
    ),
    pile: {
      color: rgb(255, 255, 255),
      shade: rgb(178, 204, 240),
      light: rgb(255, 255, 255),
      ground: [46, 84],
      ledge: 13,
      text: 5.5,
      seconds: 60,
    },
    particles: [
      {
        art: ["powder"],
        color: rgb(120, 168, 228),
        count: 46,
        size: [3, 8],
        speed: [26, 58],
        sway: 18,
        opacity: [0.5, 0.95],
      },
      {
        art: ["star", "fern", "plate"],
        color: rgb(84, 140, 212),
        count: 26,
        size: [9, 20],
        speed: [30, 62],
        sway: 26,
        spin: 34,
        opacity: [0.45, 0.85],
      },
    ],
  })
  const dark = mode(NIGHT, "night", {
    peaks: 0.72,
    palace: 0.95,
    sky: sky(
      // Curtains of light over the mountains, and the stars behind them.
      { type: "art", art: "aurora", at: [50, 0], size: [1480, 340] },
      {
        type: "art",
        art: "stars-few",
        at: [50, 0],
        size: [420, 300],
        color: rgb(214, 230, 255, 80),
        repeat: "x",
      },
      {
        type: "linear",
        angle: 180,
        stops: stopsOf([
          [rgb(20, 32, 76, 0), 0],
          [rgb(44, 66, 132, 34), 62],
          [rgb(74, 100, 172, 56), 100],
        ]),
      }
    ),
    pile: {
      color: rgb(214, 229, 252),
      shade: rgb(84, 112, 176),
      light: rgb(246, 251, 255),
      ground: [46, 84],
      ledge: 13,
      text: 5.5,
      seconds: 60,
    },
    particles: [
      {
        art: ["powder"],
        color: rgb(226, 240, 255),
        count: 46,
        size: [3, 8],
        speed: [26, 58],
        sway: 18,
        opacity: [0.45, 0.95],
      },
      {
        art: ["star", "fern", "plate"],
        color: rgb(214, 234, 255),
        count: 26,
        size: [9, 20],
        speed: [30, 62],
        sway: 26,
        spin: 34,
        opacity: [0.4, 0.9],
      },
    ],
  })
  art.aurora = aurora()
  // A drawing, to stay round whatever the page's shape.
  art.sun = {
    box: [100, 100],
    shapes: [
      {
        d: "M0 0H100V100H0Z",
        fill: rad(
          [50, 50],
          50,
          [rgb(255, 255, 252, 98), 0],
          [rgb(255, 250, 230, 88), 24],
          [rgb(255, 240, 206, 42), 52],
          [rgb(255, 236, 200, 0), 100]
        ),
      },
    ],
  }
  return { art, light, dark }
}
