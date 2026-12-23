/**
 * Codeg's icon, drawn inline so it is there with the first paint. The same
 * drawing, with the name under it, is in the launcher's `index.html` (before this script runs), on
 * the app's enter page (`codeg-mobile-core`, `proxy/native.rs`) and on the
 * computer's page while it starts (`src/components/layout/codeg-mark.tsx`):
 * opening a computer shows it in one place all along.
 */
const SVG_NS = "http://www.w3.org/2000/svg"

const GRADIENTS = [
  ["mark-code", "#dcdfe9", "#cdd1e2"],
  ["mark-a", "#ff4081", "#e91e63"],
  ["mark-b", "#ffeb3b", "#fdd835"],
  ["mark-c", "#29b6f6", "#03a9f4"],
] as const

function shape(
  tag: string,
  attrs: Record<string, string>,
  ...children: SVGElement[]
): SVGElement {
  const element = document.createElementNS(SVG_NS, tag)
  for (const [name, value] of Object.entries(attrs)) {
    element.setAttribute(name, value)
  }
  element.append(...children)
  return element
}

const dot = (cx: string, r: string, fill: string) =>
  shape("circle", { cx, cy: "256", r, fill: `url(#${fill})`, opacity: "0.95" })

export function codegMark(className: string): SVGElement {
  return shape(
    "svg",
    {
      viewBox: "0 0 512 512",
      class: className,
      "aria-hidden": "true",
    },
    shape(
      "defs",
      {},
      ...GRADIENTS.map(([id, from, to]) =>
        shape(
          "linearGradient",
          { id, x2: "100%", y2: "100%" },
          shape("stop", { "stop-color": from }),
          shape("stop", { offset: "1", "stop-color": to })
        )
      )
    ),
    shape("rect", { width: "512", height: "512", rx: "90", fill: "#1a1a2e" }),
    shape("path", {
      d: "M180 186 100 256l80 70M332 186l80 70-80 70",
      fill: "none",
      stroke: "url(#mark-code)",
      "stroke-width": "32",
      "stroke-linecap": "round",
      "stroke-linejoin": "round",
    }),
    dot("206", "30", "mark-a"),
    dot("306", "30", "mark-c"),
    dot("256", "36", "mark-b")
  )
}
