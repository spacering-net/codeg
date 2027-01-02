/**
 * What an extension theme may add to its colors: drawings, a scene behind the
 * workspace and a look for each kind of component (`themes[].decor`, the
 * frontend's side of `codeg_extension::manifest::theme_decor`).
 *
 * An extension writes no CSS. It names a part of the interface from
 * {@link DECOR_PARTS} and gives numbers, color literals and path data;
 * `compile.ts` makes the CSS, with Codeg's own selectors. So a theme cannot
 * reach another element, load a URL, cover the interface or take a click, and
 * dropping one `<style>` element takes all of it away.
 */

/** The parts of the interface a theme can style. */
export const DECOR_PARTS = [
  /** The desktop workspace's islands. */
  "island",
  /** The selected conversation or file tab. */
  "tab",
  /** The message input. `active`: focused. */
  "composer",
  /** What is said or asked right above the message input. */
  "notice",
  /** The user's own messages. */
  "message",
  /** The main button. `active`: pressed. */
  "buttonPrimary",
  /** The outlined and secondary buttons. `active`: pressed. */
  "button",
  /** Text fields and select triggers. `active`: focused. */
  "field",
  /** Drop-downs, context menus, popovers and hover cards. */
  "menu",
  /** A row of a menu. `active`: the highlighted one. */
  "menuItem",
  /** Dialogs, and drawers on a phone. */
  "dialog",
  /** Switches, checkboxes and radio buttons. `active`: on. */
  "toggle",
  /** Segmented tabs. The part is the track; `active`: the selected tab. */
  "tabs",
  /** The selected row of the sidebar. */
  "row",
  /** Cards, and the sections of the settings. */
  "card",
  /** The notifications in the corner of the window. */
  "toast",
  /** Tooltips. */
  "tooltip",
  /** Scrollbar thumbs. */
  "scrollbar",
  /** The filled part of progress bars and sliders. */
  "progress",
] as const

const N = "(?:[0-9]+(?:[.][0-9]+)?|[.][0-9]+)"
/**
 * A color a browser can paint: stricter than a theme's color values, where a
 * wrong one is a color missing, because a canvas throws on it
 * (`is_paintable_color` in `theme.rs`, `ThemeDecorColor` in the schema).
 */
export const DECOR_COLOR_SOURCE =
  "^(?:#(?:[0-9A-Fa-f]{3}|[0-9A-Fa-f]{6}|[0-9A-Fa-f]{8})|" +
  `(?:rgb[(] *(?:${N}(?: +${N}){2}|${N}%(?: +${N}%){2})|` +
  `hsl[(] *${N}(?:deg)?(?: +${N}%){2}|` +
  `oklch[(] *${N}%? +${N}%? +${N}(?:deg)?)` +
  `(?: */ *${N}%?)? *[)])$`

export type DecorPart = (typeof DECOR_PARTS)[number]

/** A fill that changes over the shape, in the units of the drawing's box:
 *  what gives a drawing its roundness. */
export type DecorInk =
  | {
      type: "linear"
      from: [x: number, y: number]
      to: [x: number, y: number]
      stops: DecorStop[]
    }
  | {
      type: "radial"
      at: [x: number, y: number]
      radius: number
      stops: DecorStop[]
    }

/** One shape of a drawing. */
export interface DecorShape {
  /** SVG path data. */
  d: string
  /** A color literal or a gradient, or absent for the ink (the `color` it is
   *  used with). */
  fill?: string | DecorInk
  /** As `fill`; a stroked shape is not filled unless `fill` is given too. */
  stroke?: string
  strokeWidth?: number
  opacity?: number
}

/** A drawing, in units of its own box. */
export interface DecorArt {
  box: [width: number, height: number]
  shapes: DecorShape[]
}

export interface DecorStop {
  color: string
  /** In percent. */
  at: number
}

export interface DecorLinear {
  type: "linear"
  /** Degrees; 0 points up, 90 to the right. */
  angle: number
  stops: DecorStop[]
}

export interface DecorRadial {
  type: "radial"
  /** The center, in percent of the box. */
  at: [x: number, y: number]
  /** The radii, in percent of the box. */
  size: [x: number, y: number]
  stops: DecorStop[]
}

/** `x`: left and right swapped; `y`: top and bottom. */
export type DecorFlip = "x" | "y" | "both"

export interface DecorArtPaint {
  type: "art"
  /** A drawing of `decor.art`. */
  art: string
  /** Where it sits, in percent: `[100, 0]` is the top right corner. */
  at: [x: number, y: number]
  /** Pixels at 100% zoom. */
  size: [width: number, height: number]
  /** The ink of the shapes that name no color. */
  color?: string
  repeat?: "x" | "y" | "both"
  /** Mirrored, so one drawing can sit in all four corners. */
  flip?: DecorFlip
}

export type DecorPaint = DecorLinear | DecorRadial | DecorArtPaint

export interface DecorShadow {
  color: string
  x?: number
  y?: number
  blur?: number
  spread?: number
  inset?: boolean
}

/** The look of a part in one state. Paint lies on the part's own color and
 *  under its content; the first entry is on top. */
export interface DecorLook {
  paint?: DecorPaint[]
  shadow?: DecorShadow[]
}

/** The outline of an island or of the message input. */
export interface DecorEdge {
  /** The plain outline (tabs join an island with it). */
  color: string
  /** Drawn around islands and the message input in place of `color`. */
  gradient?: DecorLinear
  width?: number
}

/** A drawing repeated (a whole number of times, stretched to fit) along the top border of the message input or of an
 *  island, over the border: something lying on it. On an island it leaves out
 *  the selected tab, which gets a piece of its own on top. */
export interface DecorCap {
  art: string
  color?: string
  /** One tile, in pixels at 100% zoom. */
  size: [width: number, height: number]
  /** How far it reaches down over the border, in pixels. */
  overlap?: number
  /** A second row of tiles behind the first, as high but of another width: the
   *  two together don't look repeated. */
  behind?: { art: string; width: number }
  /** The left end, as high as a tile; mirrored for the right one. */
  end?: { art: string; width: number }
}

export interface DecorPartStyle extends DecorLook {
  hover?: DecorLook
  active?: DecorLook
  /** `island` and `composer` only. */
  edge?: DecorEdge
  /** `island` and `composer` only. */
  cap?: DecorCap
}

/** `sway`: drifts sideways; `glow`: brightens and dims. */
export type DecorMotion = "sway" | "glow"

export interface DecorSceneLayer {
  paint: DecorPaint[]
  opacity?: number
  motion?: DecorMotion
  /** Seconds for one round of `motion`. */
  period?: number
}

export interface DecorParticles {
  /** Drawings to pick from. */
  art: string[]
  color?: string
  /** At a window of 1600 × 1000 pixels; scaled with the window's area. */
  count: number
  size: [min: number, max: number]
  /** Pixels a second, downwards. The larger the particle, the faster. */
  speed: [min: number, max: number]
  /** How far it swings to each side, in pixels. */
  sway?: number
  /** At most this many degrees a second. */
  spin?: number
  opacity: [min: number, max: number]
}

/** What lies behind the desktop workspace's islands. */
export interface DecorScene {
  /** Bottom to top, on the theme's canvas color. */
  layers: DecorSceneLayer[]
  particles?: DecorParticles[]
  /** How much of the island color covers the scene, 0.6–1. */
  islandOpacity?: number
}

/** A drawing along the bottom of the new conversation page. It keeps its
 *  shape, is as wide as the page at least, and its middle stays in the
 *  middle. */
export interface DecorBackdrop {
  art: string
  color?: string
  /** Pixels, on a page of 1160 × 800; scaled with the page. */
  height: number
  /** How far above the page's lower edge it stands. */
  bottom?: number
  opacity?: number
}

/** What falls stays where it lands: on the ground, on the title's letters, on
 *  the message input and whatever else stands on the page, thicker and
 *  thicker up to these heights. */
export interface DecorPile {
  color: string
  /** Its deep and turned away side. */
  shade: string
  /** Along its surface. */
  light?: string
  /** How high the ground lies at first and in the end, in pixels. */
  ground: [first: number, last: number]
  /** The most on the edge of something, in pixels. */
  ledge: number
  /** The most on the letters of the title. */
  text: number
  /** How long until nothing more stays. */
  seconds: number
}

/** `roll`: comes along the ground from the side, growing, and hops into
 *  place; `drop`: falls into place; `grow`: grows where it is; `fade`. */
export type DecorEnter = "roll" | "drop" | "grow" | "fade"

/** What a part does now and then once it is there. */
export type DecorIdle = "blink" | "puff" | "hop" | "swing"

export interface DecorFigurePart {
  art: string
  /** In the figure's own pixels. */
  box: [x: number, y: number, width: number, height: number]
  /** When it comes, in seconds on the page. */
  after?: number
  enter?: DecorEnter
  /** How long that takes. */
  seconds?: number
  /** `roll`: a drawing on top that turns with it and then fades. */
  marks?: string
  idle?: DecorIdle
  /** How far it moves towards the pointer, in the figure's pixels. */
  follow?: number
}

/** Something put together part by part, standing on the ground. */
export interface DecorFigure {
  size: [width: number, height: number]
  /** Where it would like to stand, in percent of the page's width. It makes
   *  way for the title, the message input and the tip, and stays away where
   *  there is no room. */
  at: number
  parts: DecorFigurePart[]
}

/** The page of a new conversation, behind its title and message input.
 *  Experimental: told so in `docs/theme-decor.md`, its fields may change. */
export interface DecorWelcome {
  /** Over the whole page; the first is on top. */
  sky?: DecorPaint[]
  /** Farthest first. */
  backdrop?: DecorBackdrop[]
  pile?: DecorPile
  particles?: DecorParticles[]
  figure?: DecorFigure
}

export interface DecorMode {
  scene?: DecorScene
  /** Shown where the scene is. */
  welcome?: DecorWelcome
  parts?: Partial<Record<DecorPart, DecorPartStyle>>
}

export interface ThemeDecor {
  /** Where a manifest names the files of the drawings, these are the drawings:
   *  `lookupExtensionTheme` has put them in. */
  art?: Record<string, DecorArt>
  light?: DecorMode
  dark?: DecorMode
}

/** The limits, the same in `theme_decor.rs`. */
export const DECOR_LIMITS = {
  /** The whole `decor` with its drawings as JSON, in UTF-8 bytes. */
  bytes: 384 * 1024,
  drawings: 128,
  shapes: 48,
  pathLength: 8192,
  paints: 8,
  stops: 8,
  shadows: 5,
  sceneLayers: 10,
  particleGroups: 4,
  /** Of one mode, all groups together. */
  particles: 160,
  backdrops: 10,
  figureParts: 32,
  /** How many unknown fields are told. */
  ignored: 32,
} as const
