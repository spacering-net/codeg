import { useId } from "react"

/** Codeg's icon (`public/icon.svg`), drawn inline: it is on screen before
 *  anything could be fetched. */
export function CodegMark({ className }: { className?: string }) {
  const id = useId()
  const gradient = (name: string, from: string, to: string) => (
    <linearGradient id={`${id}${name}`} x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stopColor={from} />
      <stop offset="100%" stopColor={to} />
    </linearGradient>
  )
  const fill = (name: string) => `url(#${id}${name})`
  const bracket = {
    fill: "none",
    stroke: fill("code"),
    strokeWidth: 32,
    strokeLinecap: "round",
    strokeLinejoin: "round",
  } as const
  return (
    <svg
      viewBox="0 0 512 512"
      className={className}
      role="img"
      aria-label="codeg"
    >
      <defs>
        {gradient("code", "#dcdfe9", "#cdd1e2")}
        {gradient("a", "#ff4081", "#e91e63")}
        {gradient("b", "#ffeb3b", "#fdd835")}
        {gradient("c", "#29b6f6", "#03a9f4")}
      </defs>
      <rect width="512" height="512" rx="90" fill="#1a1a2e" />
      <polyline points="180,186 100,256 180,326" {...bracket} />
      <polyline points="332,186 412,256 332,326" {...bracket} />
      <circle cx="206" cy="256" r="30" fill={fill("a")} opacity="0.95" />
      <circle cx="256" cy="256" r="36" fill={fill("b")} opacity="0.95" />
      <circle cx="306" cy="256" r="30" fill={fill("c")} opacity="0.95" />
    </svg>
  )
}
