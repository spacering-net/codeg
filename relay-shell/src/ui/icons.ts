/**
 * The handful of line icons the Shell shows (Lucide shapes, the same family
 * the App uses), built as SVG elements: no markup parsing at runtime.
 */

const SVG_NS = "http://www.w3.org/2000/svg"

export type IconName =
  | "laptop"
  | "lock"
  | "alert"
  | "scan"
  | "tabs"
  | "wifiOff"
  | "loader"

type Shape = [tag: "path" | "rect" | "circle", attrs: Record<string, string>]

const p = (d: string): Shape => ["path", { d }]

const ICONS: Record<IconName, Shape[]> = {
  loader: [p("M21 12a9 9 0 1 1-6.219-8.56")],
  laptop: [
    p(
      "M18 5a2 2 0 0 1 2 2v8.526a2 2 0 0 0 .212.897l1.068 2.127a1 1 0 0 1-.9 1.45H3.62a1 1 0 0 1-.9-1.45l1.068-2.127A2 2 0 0 0 4 15.526V7a2 2 0 0 1 2-2z"
    ),
    p("M20.054 15.987H3.946"),
  ],
  lock: [
    ["rect", { width: "18", height: "11", x: "3", y: "11", rx: "2" }],
    p("M7 11V7a5 5 0 0 1 10 0v4"),
  ],
  alert: [
    p(
      "m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3"
    ),
    p("M12 9v4"),
    p("M12 17h.01"),
  ],
  scan: [
    ["rect", { width: "5", height: "5", x: "3", y: "3", rx: "1" }],
    ["rect", { width: "5", height: "5", x: "16", y: "3", rx: "1" }],
    ["rect", { width: "5", height: "5", x: "3", y: "16", rx: "1" }],
    p("M21 16h-3a2 2 0 0 0-2 2v3"),
    p("M21 21v.01"),
    p("M12 7v3a2 2 0 0 1-2 2H7"),
    p("M3 12h.01"),
    p("M12 3h.01"),
    p("M12 16v.01"),
    p("M16 12h1"),
    p("M21 12v.01"),
    p("M12 21v-1"),
  ],
  tabs: [
    ["rect", { width: "20", height: "16", x: "2", y: "4", rx: "2" }],
    p("M10 4v4"),
    p("M2 8h20"),
    p("M6 4v4"),
  ],
  wifiOff: [
    p("M12 20h.01"),
    p("M8.5 16.429a5 5 0 0 1 7 0"),
    p("M5 12.859a10 10 0 0 1 5.17-2.69"),
    p("M19 12.859a10 10 0 0 0-2.007-1.523"),
    p("M2 8.82a15 15 0 0 1 4.177-2.643"),
    p("M22 8.82a15 15 0 0 0-11.288-3.764"),
    p("m2 2 20 20"),
  ],
}

export function icon(name: IconName, className = "icon"): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg")
  svg.setAttribute("viewBox", "0 0 24 24")
  svg.setAttribute("fill", "none")
  svg.setAttribute("stroke", "currentColor")
  svg.setAttribute("stroke-width", "2")
  svg.setAttribute("stroke-linecap", "round")
  svg.setAttribute("stroke-linejoin", "round")
  svg.setAttribute("aria-hidden", "true")
  svg.setAttribute("class", className)
  for (const [tag, attrs] of ICONS[name]) {
    const shape = document.createElementNS(SVG_NS, tag)
    for (const [key, value] of Object.entries(attrs)) {
      shape.setAttribute(key, value)
    }
    svg.append(shape)
  }
  return svg
}
