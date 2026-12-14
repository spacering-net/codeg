// Agents frequently wrap standalone HTTP(S) URLs in inline code backticks
// (e.g. `` `http://mp.weixin.qq.com/s?...` `` or `` `https://img.example.com/a.webp` ``),
// which CommonMark/GFM parses as `inlineCode` instead of an autolink, leaving
// them rendered as unclickable code pills.
//
// Promote an `inlineCode` node to an mdast `link` node when its entire trimmed
// value is a single, concrete `http://` or `https://` URL (not a shell command,
// template placeholder, wildcard, or non-HTTP scheme) and it is not already
// nested inside a link. Downstream `MarkdownLink` then renders it as a standard
// clickable web hyperlink (click / ⌘-click / Ctrl-click opens in browser, plus
// the web-link context menu).

type MdastNodeLike = {
  type: string
  url?: unknown
  value?: unknown
  children?: unknown
  position?: unknown
}

const HTTP_PROTOCOL = /^https?:\/\//i
// `*` anywhere is a wildcard (`https://*.example.com`, `…/assets/*.js`).
const DISALLOWED_CHARS = /[\s<>"{}|\\^`*\u2026]/
const ELLIPSIS_SEGMENT = /\.{3}(?:$|[/\\?#])/

function isConcreteHostname(parsed: URL): boolean {
  const host = parsed.hostname
  if (!host) return false
  if (host === "localhost") return true
  // An IPv6 literal stays inline code: remark-rehype percent-encodes its
  // brackets and harden then renders the link as "[blocked]".
  if (host.startsWith("[")) return false
  // Explicit port lets internal service hosts like `http://api:8080/health` pass.
  if (parsed.port !== "") return true
  // Require a dotted host (domain or IPv4) with no leading/trailing dot so
  // bare placeholders like `https://host` stay inline code.
  return host.includes(".") && !host.startsWith(".") && !host.endsWith(".")
}

/**
 * Returns the trimmed HTTP(S) URL when `raw` is a standalone, concrete web URL
 * suitable for turning into a hyperlink, or `null` to keep it as inline code.
 */
export function extractInlineCodeHttpUrl(raw: string): string | null {
  const trimmed = raw.trim()
  if (!trimmed || !HTTP_PROTOCOL.test(trimmed)) return null
  if (DISALLOWED_CHARS.test(trimmed)) return null
  if (ELLIPSIS_SEGMENT.test(trimmed)) return null

  let parsed: URL
  try {
    parsed = new URL(trimmed)
  } catch {
    return null
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null
  if (!isConcreteHostname(parsed)) return null
  return trimmed
}

// Harden matches the scheme case-sensitively, so `HTTPS://…` would render as
// "[blocked]"; the link's target gets a lower-case scheme, its text stays as
// written.
function linkTarget(url: string): string {
  return url.replace(HTTP_PROTOCOL, (scheme) => scheme.toLowerCase())
}

function walk(node: MdastNodeLike): void {
  // Never wrap an inlineCode that already lives inside a link.
  if (node.type === "link" || node.type === "linkReference") return
  if (!Array.isArray(node.children)) return

  const children = node.children as MdastNodeLike[]
  for (let i = 0; i < children.length; i += 1) {
    const child = children[i]
    if (child.type === "inlineCode" && typeof child.value === "string") {
      const url = extractInlineCodeHttpUrl(child.value)
      if (url !== null) {
        // The link keeps the code span's source position. The backticks
        // already delimit the url, so it must not be trimmed like a bare GFM
        // autolink literal: `@streamdown/cjk` (run after every plugin on
        // `remarkPlugins`) only cuts a link at CJK punctuation when its source
        // span is exactly as long as its text, which the backticks make it
        // never be. Without the position it would cut `…/北京（城市）` short.
        children[i] = {
          type: "link",
          url: linkTarget(url),
          children: [{ type: "text", value: url }],
          position: child.position,
        }
        continue
      }
    }
    walk(child)
  }
}

export function remarkInlineCodeHttpLinks() {
  return (tree: MdastNodeLike) => {
    walk(tree)
  }
}
