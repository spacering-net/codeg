/**
 * Turns a checked {@link ThemeDecor} into one mode's style sheet.
 *
 * Every selector is Codeg's, every number is written by {@link num}, every
 * color is a literal `sanitize.ts` accepted, and a drawing becomes a `data:`
 * image made here (which can load and run nothing). Paint is a background, so
 * it lies under the content of what it decorates and takes no clicks.
 *
 * Unlayered, like globals.css's own rules, so it wins over the utilities;
 * `:root[data-theme-decor]` puts it above globals.css's single-class rules.
 */

import type {
  DecorArt,
  DecorCap,
  DecorEdge,
  DecorFlip,
  DecorInk,
  DecorLinear,
  DecorLook,
  DecorPaint,
  DecorPart,
  DecorPartStyle,
  DecorShadow,
  DecorStop,
  DecorWelcome,
  ThemeDecor,
} from "./types"

const ROOT = ":root[data-theme-decor]"

/** The buttons a notification can have; the library paints them black, white
 *  and gray whatever the theme. */
const TOAST_ACTION =
  "[data-sonner-toast] [data-button]:not([data-cancel]):not([data-close-button])"
const TOAST_CANCEL = "[data-sonner-toast] [data-button][data-cancel]"
const TOAST_CLOSE = "[data-sonner-toast] [data-close-button]"
/** The library's own focus mark is a shadow, which the look replaces. */
const toastFocus = (at: string) =>
  `${ROOT} ${at}:focus-visible{outline:2px solid var(--ring);outline-offset:1px;}`
const toastButton = (at: string, token: "primary" | "secondary") =>
  `${ROOT} ${at}{background-color:var(--${token});color:var(--${token}-foreground);border-radius:calc(var(--radius) * 2);}` +
  toastFocus(at)
/** The round one on the corner. Half of it is off the notification, so it
 *  has a color of its own under the look, the pointer over it or not. */
const toastClose =
  `${ROOT} [data-sonner-toaster][data-sonner-theme] ${TOAST_CLOSE}` +
  "{background-color:var(--secondary);color:var(--secondary-foreground);border-color:var(--border);}" +
  toastFocus(TOAST_CLOSE)

const CARD = [
  '[data-slot="card"]',
  "section.bg-card.border",
  '[data-decor-part="card"]',
]

/** Any of these, each with the weight of the heaviest. */
const anyOf = (selectors: string[]) =>
  selectors.length === 1 ? selectors[0] : `:is(${selectors.join(", ")})`

/** Where each part is, and what its states match. An element that is a part
 *  without being the shared component carries `data-decor-part`. `also`: what
 *  else changes with the part, so its text stays readable on it. The tests of
 *  the components ask `test-parts.ts` whether these still find them. */
export const PARTS: Record<
  DecorPart,
  { base: string[]; hover?: string; active?: string; also?: string }
> = {
  island: { base: [".island-bg:not(.browser-tab-content)"] },
  tab: { base: [".browser-tab-content.island-bg"] },
  composer: {
    base: [".codeg-composer-chrome"],
    hover: ":hover",
    active: ":focus-within",
  },
  notice: { base: ['[data-decor-part="notice"]'] },
  message: { base: [".is-user .ws-msg-secondary"] },
  buttonPrimary: {
    base: ['.group\\/button[data-variant="default"]', TOAST_ACTION],
    hover: ":hover",
    active: ":active",
    also: toastButton(TOAST_ACTION, "primary"),
  },
  button: {
    base: [
      '.group\\/button[data-variant="outline"]',
      '.group\\/button[data-variant="secondary"]',
      '[data-decor-part="button"]',
      TOAST_CANCEL,
      TOAST_CLOSE,
    ],
    hover: ":hover",
    active: ':is(:active, [aria-expanded="true"])',
    also: toastButton(TOAST_CANCEL, "secondary") + toastClose,
  },
  field: {
    base: [
      '[data-slot="input"]',
      '[data-slot="textarea"]',
      '[data-slot="select-trigger"]',
      '[data-slot="input-group"]',
      '[data-slot="combobox-chips"]',
      '[data-decor-part="field"]',
    ],
    hover: ":hover",
    active: ":focus-within",
  },
  menu: {
    base: [
      '[data-slot="dropdown-menu-content"]',
      '[data-slot="dropdown-menu-sub-content"]',
      '[data-slot="context-menu-content"]',
      '[data-slot="context-menu-sub-content"]',
      '[data-slot="select-content"]',
      '[data-slot="combobox-content"]',
      '[data-slot="popover-content"]',
      '[data-slot="hover-card-content"]',
      '[data-decor-part="menu"]',
    ],
  },
  menuItem: {
    base: [
      '[data-slot^="dropdown-menu-"][role^="menuitem"]',
      '[data-slot^="context-menu-"][role^="menuitem"]',
      '[data-slot="select-item"]',
      '[data-slot="combobox-item"]',
      '[data-slot="command-item"]',
      '[data-decor-part="menuItem"]',
    ],
    hover: ":hover",
    active:
      ':is(:focus, [data-highlighted], [data-selected="true"], [data-active="true"], [aria-current="true"])',
  },
  dialog: {
    base: [
      '[data-slot="dialog-content"]',
      '[data-slot="alert-dialog-content"]',
      '[data-slot="drawer-popup"]',
    ],
  },
  toggle: {
    base: [
      '[data-slot="switch"]',
      '[data-slot="checkbox"]',
      '[data-slot="radio-group-item"]',
    ],
    hover: ":hover",
    active: '[data-state="checked"]',
  },
  tabs: {
    base: ['[data-slot="tabs-list"]:not([data-variant="line"])'],
    hover: ' > [data-slot="tabs-trigger"]:hover',
    active: ' > [data-slot="tabs-trigger"][data-state="active"]',
  },
  row: {
    base: [
      ".sidebar-island .sidebar-row-selected",
      ".sidebar-island [data-pa-roster-bot][aria-current=page]",
    ],
  },
  card: {
    base: CARD,
    // Plain rows set into a card let it through, instead of being holes in
    // it. (A component inside, a switch's thumb say, keeps its color.)
    also: `${ROOT} ${anyOf(CARD)} .bg-background:not([data-slot]){background-color:color-mix(in srgb,var(--background) 45%,transparent);}`,
  },
  toast: {
    base: ["[data-sonner-toast]"],
    // The library's line around it, and what shows through that line, are
    // black in dark mode; its text and icon are black in light mode.
    also: `${ROOT} [data-sonner-toast]{background-color:var(--popover);border-color:var(--border);color:var(--popover-foreground);}`,
  },
  tooltip: { base: ['[data-slot="tooltip-content"]'] },
  scrollbar: {
    base: [".os-scrollbar.os-theme-codeg .os-scrollbar-handle"],
    hover: ":hover",
  },
  progress: {
    base: ['[data-slot="slider-range"]', '[data-slot="progress-indicator"]'],
  },
}

/** A number as CSS and SVG take it: no exponent, at most three decimals. */
function num(value: number): string {
  const rounded = Math.round(value * 1000) / 1000
  return Number.isFinite(rounded) ? String(rounded + 0) : "0"
}

/** Pixels at 100% zoom, following the interface's zoom. */
function rem(px: number): string {
  return px === 0 ? "0px" : `${num(px / 16)}rem`
}

/** Set by `AppearanceProvider`, with the switch in the appearance settings. */
const MOTION_OFF = `${ROOT}[data-theme-motion="off"]`
const STILL = "@media (prefers-reduced-motion: reduce)"

/** A gradient as SVG, with the id its shape refers to. */
function inkDefinition(ink: DecorInk, id: string): string {
  const stops = ink.stops
    .map(
      ({ color, at }) => `<stop offset="${num(at)}%" stop-color="${color}"/>`
    )
    .join("")
  return ink.type === "linear"
    ? `<linearGradient id="${id}" gradientUnits="userSpaceOnUse" x1="${num(ink.from[0])}" y1="${num(ink.from[1])}" x2="${num(ink.to[0])}" y2="${num(ink.to[1])}">${stops}</linearGradient>`
    : `<radialGradient id="${id}" gradientUnits="userSpaceOnUse" cx="${num(ink.at[0])}" cy="${num(ink.at[1])}" r="${num(ink.radius)}">${stops}</radialGradient>`
}

/** A drawing as a `data:` image. The checked values hold no quotes, `<` or
 *  `&`; what a URL or the CSS string around it could misread is encoded. */
export function artImage(
  art: DecorArt,
  ink?: string,
  flip?: DecorFlip
): string {
  const [width, height] = art.box
  const own = ink ?? "#ffffff"
  let definitions = ""
  const shapes = art.shapes
    .map((shape, index) => {
      let fill = shape.fill
      if (typeof fill === "object") {
        definitions += inkDefinition(fill, `g${index}`)
        fill = `url(#g${index})`
      }
      const stroked = shape.stroke !== undefined || shape.strokeWidth
      const attributes = [
        `d="${shape.d}"`,
        `fill="${fill ?? (stroked ? "none" : own)}"`,
      ]
      if (stroked) {
        attributes.push(
          `stroke="${shape.stroke ?? own}"`,
          `stroke-width="${num(shape.strokeWidth ?? 1)}"`,
          'stroke-linecap="round"',
          'stroke-linejoin="round"'
        )
      }
      if (shape.opacity !== undefined) {
        attributes.push(`opacity="${num(shape.opacity)}"`)
      }
      return `<path ${attributes.join(" ")}/>`
    })
    .join("")
  const mirrored =
    flip === undefined
      ? shapes
      : `<g transform="${
          flip === "x"
            ? `matrix(-1 0 0 1 ${num(width)} 0)`
            : flip === "y"
              ? `matrix(1 0 0 -1 0 ${num(height)})`
              : `matrix(-1 0 0 -1 ${num(width)} ${num(height)})`
        }">${shapes}</g>`
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${num(width)} ${num(height)}" width="${num(width)}" height="${num(height)}" preserveAspectRatio="none">${definitions && `<defs>${definitions}</defs>`}${mirrored}</svg>`
  const encoded = svg
    .replace(/"/g, "'")
    .replace(/[%#<>&{}|\\^`"]/g, (char) => encodeURIComponent(char))
  return `url("data:image/svg+xml,${encoded}")`
}

function stopList(stops: DecorStop[]): string {
  return stops.map(({ color, at }) => `${color} ${num(at)}%`).join(", ")
}

function linear(gradient: DecorLinear): string {
  return `linear-gradient(${num(gradient.angle)}deg, ${stopList(gradient.stops)})`
}

/** Each drawing in each ink once, as a custom property on the root: the same
 *  frost lies on several parts and in several states. */
class Images {
  private readonly names = new Map<string, string>()
  private readonly art: Record<string, DecorArt>
  private declarations = ""

  constructor(art: Record<string, DecorArt>) {
    this.art = art
  }

  /** `var(--decor-art-N)`, or `null` for a drawing there is not. */
  use(name: string, ink?: string, flip?: DecorFlip): string | null {
    const drawing = Object.prototype.hasOwnProperty.call(this.art, name)
      ? this.art[name]
      : undefined
    if (!drawing) return null
    const key = `${name} ${ink ?? ""} ${flip ?? ""}`
    let property = this.names.get(key)
    if (!property) {
      property = `--decor-art-${this.names.size}`
      this.names.set(key, property)
      this.declarations += `${property}:${artImage(drawing, ink, flip)};`
    }
    return `var(${property})`
  }

  /** The rule that declares every image used so far. */
  css(): string {
    return rule(ROOT, this.declarations)
  }
}

const REPEAT = {
  x: "repeat-x",
  y: "repeat-y",
  both: "repeat",
  none: "no-repeat",
} as const

/** The background longhands of a list of paints. */
function background(paints: DecorPaint[] | undefined, art: Images): string {
  if (!paints || paints.length === 0) return ""
  const images: string[] = []
  const positions: string[] = []
  const sizes: string[] = []
  const repeats: string[] = []
  for (const paint of paints) {
    if (paint.type === "art") {
      const image = art.use(paint.art, paint.color, paint.flip)
      if (!image) continue
      images.push(image)
      positions.push(`${num(paint.at[0])}% ${num(paint.at[1])}%`)
      sizes.push(`${rem(paint.size[0])} ${rem(paint.size[1])}`)
      repeats.push(REPEAT[paint.repeat ?? "none"])
      continue
    }
    images.push(
      paint.type === "linear"
        ? linear(paint)
        : `radial-gradient(${num(paint.size[0])}% ${num(paint.size[1])}% at ${num(paint.at[0])}% ${num(paint.at[1])}%, ${stopList(paint.stops)})`
    )
    positions.push("0% 0%")
    sizes.push("100% 100%")
    repeats.push("no-repeat")
  }
  if (images.length === 0) return ""
  return (
    `background-image:${images.join(",")};` +
    `background-position:${positions.join(",")};` +
    `background-size:${sizes.join(",")};` +
    `background-repeat:${repeats.join(",")};`
  )
}

function shadowList(shadows: DecorShadow[]): string {
  return shadows
    .map(
      (shadow) =>
        `${shadow.inset ? "inset " : ""}${rem(shadow.x ?? 0)} ${rem(shadow.y ?? 0)} ${rem(shadow.blur ?? 0)} ${rem(shadow.spread ?? 0)} ${shadow.color}`
    )
    .join(", ")
}

/** The shadows, with the focus and error rings the utilities draw kept on
 *  top: a theme must not hide which control has the focus. */
function shadow(shadows: DecorShadow[] | undefined): string {
  if (!shadows || shadows.length === 0) return ""
  return (
    "box-shadow:var(--tw-ring-offset-shadow, 0 0 #0000)," +
    "var(--tw-ring-shadow, 0 0 #0000)," +
    `${shadowList(shadows)};`
  )
}

function look(value: DecorLook | undefined, art: Images): string {
  return value ? background(value.paint, art) + shadow(value.shadow) : ""
}

function rule(selector: string, body: string): string {
  return body ? `${selector}{${body}}` : ""
}

/** An outline drawn as a gradient ring: the fill of a box with its content
 *  cut out. */
function ring(edge: DecorEdge): string {
  if (!edge.gradient) return ""
  const cut =
    "linear-gradient(#000 0 0) content-box exclude,linear-gradient(#000 0 0)"
  return (
    `padding:${num(edge.width ?? 1)}px;` +
    `background:${linear(edge.gradient)};` +
    "-webkit-mask:linear-gradient(#000 0 0) content-box,linear-gradient(#000 0 0);" +
    "-webkit-mask-composite:xor;" +
    `mask:${cut};`
  )
}

/** Something lying along the top border of a box: `place` says where its
 *  foot is, before the overlap. */
function capRule(
  selector: string,
  place: string,
  cap: DecorCap,
  art: Images
): string {
  const { size, overlap = 0, color, end, behind } = cap
  const front = art.use(cap.art, color)
  if (!front) return ""
  const back = behind && art.use(behind.art, color)
  // Whole tiles only, so they meet the ends as they were drawn.
  const tiles = back ? `${front},${back}` : front
  const widths = [size[0], ...(back ? [behind.width] : [])].map(
    (width) => `${rem(width)} 100%`
  )
  const repeat = (value: string) => widths.map(() => value).join(",")
  const left = end && art.use(end.art, color)
  const right = end && art.use(end.art, color, "x")
  const box =
    `content:"";position:absolute;pointer-events:none;${place}` +
    `margin-bottom:${rem(-overlap)};height:${rem(size[1])};`
  if (!end || !left || !right) {
    const ends =
      "linear-gradient(90deg,transparent,#000 9%,#000 91%,transparent)"
    return rule(
      selector,
      `${box}background-image:${tiles};background-size:${widths.join(",")};` +
        "background-repeat:round no-repeat;" +
        `-webkit-mask-image:${ends};mask-image:${ends};`
    )
  }
  // They run between the two ends; a pair of ends that is too wide for
  // the border shrinks to it, a hair over each other, with no room left for
  // a tile.
  const side = `min(${rem(end.width)}, 50% + 0.5px)`
  return rule(
    selector,
    `${box}box-sizing:border-box;` +
      `background-image:${left},${right},${tiles};` +
      `background-position:0 0,100% 0,${repeat("0 0")};` +
      `background-size:${side} 100%,${side} 100%,${widths.join(",")};` +
      `background-repeat:no-repeat,no-repeat,${repeat("round no-repeat")};` +
      `background-origin:border-box,border-box,${repeat("content-box")};` +
      `background-clip:border-box,border-box,${repeat("content-box")};` +
      // Half a pixel under the ends, so no hairline shows between them.
      `padding-inline:min(calc(${rem(end.width)} - 0.5px), 50%);`
  )
}

/** The browser's own scrollbars (the conversation has one) take the thumb's
 *  look where they can be painted, else its first color. */
function nativeScrollbar(style: DecorPartStyle, art: Images): string {
  const bars = `${ROOT} :is(.scrollbar-thin, .field-scrollbar)`
  const gradient = style.paint?.find((paint) => paint.type !== "art")
  if (!gradient) return ""
  const thumb = `${bars}::-webkit-scrollbar-thumb`
  return (
    rule(bars, `scrollbar-color:${gradient.stops[0].color} transparent;`) +
    "@supports not (scrollbar-color: auto){" +
    rule(`${bars}::-webkit-scrollbar`, "width:8px;height:8px;") +
    rule(`${bars}::-webkit-scrollbar-track`, "background:transparent;") +
    rule(`${bars}::-webkit-scrollbar-corner`, "background:transparent;") +
    rule(
      thumb,
      "border:1px solid transparent;border-radius:999px;" +
        "background-color:transparent;background-clip:padding-box;" +
        background(style.paint, art)
    ) +
    rule(`${thumb}:hover`, background(style.hover?.paint, art)) +
    "}"
  )
}

/** The thumbs of an extension page. The SDK's UI kit draws them through the
 *  pseudo-elements, which engines that have them leave alone once
 *  `scrollbar-color` is set: that is for the others. */
function frameScrollbar(style: DecorPartStyle, art: Images): string {
  const gradient = style.paint?.find((paint) => paint.type !== "art")
  if (!gradient) return ""
  // The page's own, which may be the root's, and those inside it.
  const thumbs = (state = "") =>
    `${ROOT}::-webkit-scrollbar-thumb${state},${ROOT} ::-webkit-scrollbar-thumb${state}`
  return (
    rule(
      thumbs(),
      "background-color:transparent;" + background(style.paint, art)
    ) +
    rule(thumbs(":hover"), background(style.hover?.paint, art)) +
    "@supports not selector(::-webkit-scrollbar){" +
    rule(
      `${ROOT},${ROOT} *`,
      `scrollbar-color:${gradient.stops[0].color} transparent;`
    ) +
    "}"
  )
}

function partRules(
  part: DecorPart,
  style: DecorPartStyle,
  art: Images
): string {
  const { hover, active } = PARTS[part]
  const base = anyOf(PARTS[part].base)
  const at = `${ROOT} ${base}`
  let css = rule(at, look(style, art))
  // `active` after `hover`, so a pressed or focused control shows it while
  // the pointer is over it.
  if (hover) {
    // A touch leaves `:hover` behind on what was tapped.
    const body = rule(`${at}${hover}`, look(style.hover, art))
    if (body) css += `@media (hover: hover){${body}}`
  }
  if (active) css += rule(`${at}${active}`, look(style.active, art))
  if (part === "menuItem" && style.active?.paint) {
    // Its second line (a path, what a model is for) is muted for the menu's
    // own color, not for this one: a fainter shade of a chosen row's text
    // instead. (Not of `currentColor`, which older engines lose in a mix.)
    css += rule(
      `${at}${active}`,
      "--muted-foreground:color-mix(in srgb,var(--accent-foreground) 82%,transparent);"
    )
  }

  if (part === "island" && style.edge) {
    // On the root: the tabs' feet and sides join the islands with it.
    css += rule(ROOT, `--island-edge:${style.edge.color};`)
    // And the lines inside an island (dividers) and in its messages (code
    // blocks, tables) are a fainter one of the same color, not a gray of the
    // text's.
    const line = `color-mix(in srgb,${style.edge.color} 75%,transparent)`
    css += rule(ROOT, `--ws-island-line:${line};--ws-msg-border:${line};`)
    const drawn = ring(style.edge)
    if (drawn) css += rule(`${at}::after`, `box-shadow:none;${drawn}`)
  }
  if (part === "composer" && style.edge) {
    // Focused, the border is the focus ring's again.
    const rest = `${at}:not(:focus-within)`
    css += rule(rest, `border-color:${style.edge.color};`)
    const drawn = ring(style.edge)
    if (drawn) {
      css += rule(
        `${rest}::after`,
        `content:"";position:absolute;inset:-1px;border-radius:inherit;pointer-events:none;${drawn}`
      )
    }
  }
  if (part === "composer" && (style.shadow || style.active?.shadow)) {
    // With the folder row attached a wrapper clips the box to round the row
    // off; the row has the color behind it, so nothing shows but the glow
    // that would otherwise be cut off square.
    css += rule(
      `${ROOT} [data-decor-part="composer-box"] > .overflow-hidden`,
      "overflow:visible;"
    )
  }
  if (part === "composer" && style.cap) {
    // In from the round corners, where the border is all but level.
    css += capRule(
      `${ROOT} [data-decor-part="composer-box"]::before`,
      "z-index:1;bottom:100%;inset-inline:calc(var(--radius) * 1.1 + var(--decor-box-inset, 0px));",
      style.cap,
      art
    )
    // Room for it under what is said right above the box.
    css += rule(
      `${ROOT} [data-bottom-dock] > :is([data-decor-part="notice"], [data-slot="unsent-prompts"])`,
      `margin-bottom:${rem(style.cap.size[1] - (style.cap.overlap ?? 0) + 4)};`
    )
  }
  if (part === "island" && style.cap) {
    // `IslandSeam` lays these where the island's border is, the tab left out.
    css += capRule(
      `${ROOT} [data-island-rim]::before`,
      "bottom:0;inset-inline:0;",
      style.cap,
      art
    )
    // At the tab's feet the border is level: there the end, drawn to droop
    // over a round corner, thins out instead.
    if (style.cap.end) {
      const thin = (side: string, angle: number) => {
        const fade = `linear-gradient(${angle}deg,transparent,#000 1.5rem)`
        return rule(
          `${ROOT} [data-island-rim="${side}"]::before`,
          `-webkit-mask-image:${fade};mask-image:${fade};`
        )
      }
      css += thin("start", 270) + thin("end", 90)
    }
  }
  if (part === "scrollbar") css += nativeScrollbar(style, art)
  const { also } = PARTS[part]
  if (also) css += also
  return css
}

/** What `components/welcome-stage.tsx` shows; it places and moves them. */
function welcomeRules(welcome: DecorWelcome, art: Images): string {
  const image = (at: string, name: string, ink?: string) => {
    const value = art.use(name, ink)
    return value ? rule(`${ROOT} ${at}`, `background-image:${value};`) : ""
  }
  let css = rule(`${ROOT} [data-welcome-sky]`, background(welcome.sky, art))
  welcome.backdrop?.forEach(({ art: name, color, opacity }, index) => {
    const at = `[data-welcome-backdrop="${index}"]`
    css += image(at, name, color)
    if (opacity !== undefined) {
      css += rule(`${ROOT} ${at}`, `opacity:${num(opacity)};`)
    }
  })
  welcome.figure?.parts.forEach(({ art: name, marks }, index) => {
    css += image(`[data-welcome-part="${index}"]`, name)
    if (marks) css += image(`[data-welcome-marks="${index}"]`, marks)
  })
  return css
}

/** The decor of one mode as CSS text; empty when that mode has none. */
export function compileThemeDecor(decor: ThemeDecor, dark: boolean): string {
  const mode = dark ? decor.dark : decor.light
  if (!mode) return ""
  const art = new Images(decor.art ?? {})
  let css = ""
  for (const part of Object.keys(PARTS) as DecorPart[]) {
    const style = mode.parts?.[part]
    if (style) css += partRules(part, style, art)
  }
  const { scene, welcome } = mode
  if (scene && welcome) {
    css += welcomeRules(welcome, art)
    // The tip lies on the ground there: as solid as what is said above the
    // message input.
    css += rule(
      `${ROOT}[data-theme-scene] [data-welcome-ledge="tip"]`,
      look(mode.parts?.notice, art)
    )
  }
  if (scene) {
    css += rule(
      `${ROOT}[data-theme-scene]`,
      `--theme-scene-veil:${num((scene.islandOpacity ?? 0.8) * 100)}%;`
    )
    scene.layers.forEach((layer, index) => {
      const at = `${ROOT} [data-theme-scene-layer="${index}"]`
      css += rule(
        at,
        background(layer.paint, art) +
          `--theme-layer-opacity:${num(layer.opacity ?? 1)};`
      )
      if (layer.motion) {
        css += rule(
          at,
          `animation:theme-scene-${layer.motion} ${num(layer.period ?? 24)}s ease-in-out infinite alternate;will-change:${layer.motion === "sway" ? "transform" : "opacity"};`
        )
        const still = "animation:none;will-change:auto;"
        css += `${STILL}{${rule(at, still)}}`
        css += rule(at.replace(ROOT, MOTION_OFF), still)
      }
    })
  }
  return art.css() + css
}

/** What only Codeg's own windows have; the rest an extension page has too. */
const NOT_IN_FRAMES: ReadonlySet<DecorPart> = new Set([
  "island",
  "tab",
  "composer",
  "message",
  "row",
])

/**
 * The looks of components for an extension's own page (an iframe panel),
 * whose document gets them with the theme (`FrameTheme.decor`). They find the
 * components of the SDK's UI kit, which are Codeg's and carry the same marks,
 * and whatever else the page marks with `data-decor-part`. The scene is not
 * in it: the page lies on an island and lets it through.
 */
export function compileFrameDecor(decor: ThemeDecor, dark: boolean): string {
  const parts = (dark ? decor.dark : decor.light)?.parts
  if (!parts) return ""
  const art = new Images(decor.art ?? {})
  let css = ""
  for (const part of Object.keys(PARTS) as DecorPart[]) {
    const style = parts[part]
    if (!style || NOT_IN_FRAMES.has(part)) continue
    css +=
      part === "scrollbar"
        ? frameScrollbar(style, art)
        : partRules(part, style, art)
  }
  return art.css() + css
}
