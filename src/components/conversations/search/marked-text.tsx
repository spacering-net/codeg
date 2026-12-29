import { Fragment } from "react"
import { MARK_CLOSE, MARK_OPEN } from "@/lib/api/conversation-search"

/** `text` with what stands between the search's marks highlighted. */
export function MarkedText({ text }: { text: string }) {
  return text.split(MARK_OPEN).map((part, index) => {
    const close = index === 0 ? -1 : part.indexOf(MARK_CLOSE)
    if (close < 0) return <Fragment key={index}>{part}</Fragment>
    return (
      <Fragment key={index}>
        <mark className="rounded-sm bg-primary/20 text-foreground">
          {part.slice(0, close)}
        </mark>
        {part.slice(close + 1)}
      </Fragment>
    )
  })
}
