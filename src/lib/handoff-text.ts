/**
 * What an assistant's work is handed, as its session's messages carry it: the
 * `<codeg-handoff>` bundle, then codeg's word on how to work. It is written for
 * the agent; the page shows the owner's words and the notes of it, as the
 * dispatch's card does.
 *
 * Written by `work_task::handoff_replay` (`render`, `work_prompt`) and
 * `personal_agent::handoff` (`render_delta`), whose tests check the same sample
 * (`codeg-protocol/tests/fixtures/handoff/bundle.json`) as this file's.
 */

export interface HandoffText {
  /** The owner's messages, one after another. */
  owner: string | null
  /** The assistants' notes. */
  notes: string | null
  /** With no words of the owner's: what codeg has the work do, or the data it
   *  came from. */
  task: string | null
}

const OPEN = /^\s*<codeg-handoff [a-z]+="[^"\n]*" version="\d+">\n/
const CLOSE = "</codeg-handoff>"

type Section = "owner" | "context" | "notes" | "contract" | "external"

const SECTIONS: Record<string, Section> = {
  "Owner's words": "owner",
  "Context (assistant replies, not requirements)": "context",
  "Notes (understanding or suggestions)": "notes",
  "Task contract (codeg)": "contract",
  "External data": "external",
}

/** A section's heading, with the label of its first source under it: words
 *  that merely read like one have no label. */
const HEADING = /^## (.+)\n(?=(?:- )?\[handoff v\d+ · )/gm

/** What stands before a source's words in each section. */
const LABELS: Record<Section, RegExp> = {
  owner: /^\[handoff v\d+ · .+ · owner · .+\](?: \(primary\))?$/gm,
  context: /^\[handoff v\d+ · .+$/gm,
  notes: /^- \[handoff v\d+ · [^\]\n]+\] from .+?: /gm,
  contract: /^\[handoff v\d+ · .+\]$/gm,
  external: /^\[handoff v\d+ · .+\]$/gm,
}

/** Whether a message is a bundle, or begins with one. */
export function isHandoffText(text: string): boolean {
  return OPEN.test(text) && text.includes(CLOSE)
}

/** What there is to show of a bundle; `null` when `text` is none, or has
 *  nothing of the kind in it. */
export function parseHandoffText(text: string): HandoffText | null {
  if (!isHandoffText(text)) return null
  // The words in it can name the tag too, so the last one closes it.
  const bundle = text.slice(0, text.lastIndexOf(CLOSE))
  const headings = [...bundle.matchAll(HEADING)].filter(
    (heading) => heading[1] in SECTIONS
  )
  const words = (section: Section): string | null => {
    const found: string[] = []
    headings.forEach((heading, i) => {
      if (SECTIONS[heading[1]] !== section) return
      const body = bundle.slice(
        heading.index + heading[0].length,
        headings[i + 1]?.index
      )
      for (const said of body.split(LABELS[section])) {
        if (said.trim()) found.push(said.trim())
      }
    })
    return found.length > 0 ? found.join("\n\n") : null
  }
  const owner = words("owner")
  const notes = words("notes")
  const task = owner ? null : (words("contract") ?? words("external"))
  return owner || notes || task ? { owner, notes, task } : null
}
