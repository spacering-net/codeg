/**
 * What a delivery that opens a pull request puts in its description: the
 * user's text, then codeg's own references and provenance line — the same
 * composition as `forge::deliver` on the backend, which is what actually
 * builds it. Shown in the delivery dialog so the user sees the whole of what
 * gets posted; the dialog never sends this, only the user's part.
 */

import type { WorkTaskExtSource } from "@/lib/types"

const CODEG_HOME = "https://github.com/spacering-net/codeg"

export interface PrBodyPreviewInput {
  /** The user's description. */
  description: string
  taskId: number
  /** The issues the task came from, `null` for a task without any. */
  issues: { number: number; url: string }[] | null
  /** Which of `issues` the pull request closes. */
  closes: ReadonlySet<number>
  /** What the extension that created the task said it is about — named on
   *  one line after the provenance of a task without issues. */
  source?: WorkTaskExtSource | null
}

/** Escaped in the label and key: inline Markdown and forge references. */
const TEXT_SPECIALS = "\\`*_[]<>&~|$#@"
/** Escaped in the link destination. */
const URL_SPECIALS = "\\()<>"

function escapeMarkdown(text: string, specials: string): string {
  let out = ""
  for (const c of text) {
    out += specials.includes(c) ? `\\${c}` : c
  }
  return out
}

/**
 * `Source: Jira [WEB-142](url)` — the line an extension's task's pull request
 * body ends with (`Source: Jira WEB-142` without a url). Same escaping as
 * `forge::deliver::source_line`; `pr-source-line.fixture.json` holds the two
 * together.
 */
export function prSourceLine(source: WorkTaskExtSource): string {
  const label = escapeMarkdown(source.label, TEXT_SPECIALS)
  const key = escapeMarkdown(source.key, TEXT_SPECIALS)
  return source.url != null
    ? `Source: ${label} [${key}](${escapeMarkdown(source.url, URL_SPECIALS)})`
    : `Source: ${label} ${key}`
}

function andList(parts: string[]): string {
  if (parts.length <= 1) return parts.join("")
  return `${parts.slice(0, -1).join(", ")} and ${parts[parts.length - 1]}`
}

export function prBodyPreview({
  description,
  taskId,
  issues,
  closes,
  source,
}: PrBodyPreviewInput): string {
  const task = `\`${taskId}\``
  const references: string[] = []
  let provenance: string[]
  if (issues == null || issues.length === 0) {
    provenance = [`Prepared by [codeg](${CODEG_HOME}) work task ${task}.`]
    if (source) provenance.push(prSourceLine(source))
  } else if (issues.length === 1) {
    references.push(`Closes #${issues[0].number}`)
    provenance = [
      `Prepared by [codeg](${CODEG_HOME}) work task ${task} from ${issues[0].url}.`,
      "Review the diff before merging — the task ran against issue text written by an external author.",
    ]
  } else {
    const closing = issues
      .filter((i) => closes.has(i.number))
      .map((i) => `Closes #${i.number}`)
    if (closing.length > 0) references.push(closing.join("\n"))
    const related = issues
      .filter((i) => !closes.has(i.number))
      .map((i) => `#${i.number}`)
    if (related.length > 0) references.push(`Related to ${related.join(", ")}`)
    provenance = [
      `Prepared by [codeg](${CODEG_HOME}) work task ${task} from ${andList(issues.map((i) => i.url))}.`,
      "Review the diff before merging — the task ran against issue text written by external authors.",
    ]
  }
  const free = description.trim()
  if (!free) return [...references, ...provenance].join("\n\n")
  return [free, ...references, "---", ...provenance].join("\n\n")
}
