import { MARK_CLOSE, MARK_OPEN } from "@/lib/api/conversation-search"

/** The words of a query as the server takes them (`terms` in
 *  `conversation_search_service/query.rs`): split at white space, `"…"`
 *  whole. A quote that isn't closed goes to the end: it is still being
 *  typed. */
export function searchTerms(query: string): string[] {
  const terms = Array.from(
    query.trim().matchAll(/"([^"]*)(?:"|$)|\S+/g),
    (found) => found[1] ?? found[0]
  )
  return terms.filter((term) => term.trim() !== "")
}

/** Only ASCII letters match in either case, as on the server. Keeps every
 *  character where it is, which `toLowerCase` does not (`İ`). */
function foldCase(text: string): string {
  return text.replace(/[A-Z]/g, (letter) => letter.toLowerCase())
}

/** `text` with the words of `query` between the search's marks, as an excerpt
 *  comes from the server (see `MarkedText`). */
export function markTerms(text: string, query: string): string {
  const folded = foldCase(text)
  const found: [from: number, to: number][] = []
  for (const term of searchTerms(query).map(foldCase)) {
    let at = folded.indexOf(term)
    while (at >= 0) {
      found.push([at, at + term.length])
      at = folded.indexOf(term, at + term.length)
    }
  }
  found.sort(([a], [b]) => a - b)

  let marked = ""
  let written = 0
  let next = 0
  while (next < found.length) {
    const [from] = found[next]
    let to = from
    // Words that overlap or touch are one mark: marks don't nest.
    while (next < found.length && found[next][0] <= to) {
      to = Math.max(to, found[next][1])
      next += 1
    }
    marked += text.slice(written, from)
    marked += MARK_OPEN + text.slice(from, to) + MARK_CLOSE
    written = to
  }
  return marked + text.slice(written)
}
