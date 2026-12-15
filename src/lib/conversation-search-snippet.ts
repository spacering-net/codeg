export interface MarkedSnippetSegment {
  text: string
  marked: boolean
}

const MARK_OPEN = "[[mark]]"
const MARK_CLOSE = "[[/mark]]"

/**
 * Split a backend snippet containing `[[mark]]...[[/mark]]` markers into
 * plain-text and highlighted segments so callers can render `<mark>` elements
 * without ever touching `innerHTML`.
 */
export function splitMarkedSnippet(snippet: string): MarkedSnippetSegment[] {
  if (!snippet) return []
  const segments: MarkedSnippetSegment[] = []
  let cursor = 0

  while (cursor < snippet.length) {
    const openIdx = snippet.indexOf(MARK_OPEN, cursor)
    if (openIdx === -1) {
      segments.push({ text: snippet.slice(cursor), marked: false })
      break
    }
    if (openIdx > cursor) {
      segments.push({ text: snippet.slice(cursor, openIdx), marked: false })
    }
    const contentStart = openIdx + MARK_OPEN.length
    const closeIdx = snippet.indexOf(MARK_CLOSE, contentStart)
    if (closeIdx === -1) {
      segments.push({ text: snippet.slice(contentStart), marked: false })
      break
    }
    if (closeIdx > contentStart) {
      segments.push({
        text: snippet.slice(contentStart, closeIdx),
        marked: true,
      })
    }
    cursor = closeIdx + MARK_CLOSE.length
  }

  return segments
}
