"use client"

// Text typed on the agents page and not saved yet (a configuration file, the
// instructions). It is held here, not in the editors: a section or a drawer
// that closes takes nothing with it, and the page can ask before it is left.

import { useCallback, useMemo } from "react"
import { create } from "zustand"

import type { AgentType } from "@/lib/types"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"

interface Typed {
  text: string
  /** What was stored when the typing began. */
  from: string
}

interface TextDrafts {
  /** By agent, then by field; one is there until it is stored or taken back. */
  texts: Partial<Record<AgentType, Record<string, Typed>>>
}

const useTextDrafts = create<TextDrafts>(() => ({ texts: {} }))

function setText(
  agentType: AgentType,
  field: string,
  typed: Typed | null
): void {
  useTextDrafts.setState(({ texts }) => {
    const fields = { ...texts[agentType] }
    if (typed === null) delete fields[field]
    else fields[field] = { ...typed, from: fields[field]?.from ?? typed.from }
    const next = { ...texts }
    if (Object.keys(fields).length === 0) delete next[agentType]
    else next[agentType] = fields
    return { texts: next }
  })
}

/** Drops what was typed for an agent, or for all of them; with `prefix` only
 *  the agent's fields that begin so. */
export function discardTexts(agentType?: AgentType, prefix = ""): void {
  useTextDrafts.setState(({ texts }) => {
    if (agentType === undefined) return { texts: {} }
    const kept = Object.entries(texts[agentType] ?? {}).filter(
      ([field]) => !field.startsWith(prefix)
    )
    const next = { ...texts }
    if (kept.length === 0) delete next[agentType]
    else next[agentType] = Object.fromEntries(kept)
    return { texts: next }
  })
}

registerBackendScopedStoreReset(() => discardTexts())

/** Whether text of this agent is not saved yet; of any agent without one. */
export function useUnsavedText(agentType?: AgentType | null): boolean {
  return useTextDrafts(({ texts }) =>
    agentType === undefined
      ? Object.keys(texts).length > 0
      : agentType !== null && texts[agentType] !== undefined
  )
}

export interface TextDraft {
  text: string
  setText: (text: string) => void
  /** There is something typed that isn't stored yet. */
  dirty: boolean
  /** What is stored changed since the typing began. */
  outdated: boolean
  /** Goes back to what is stored. */
  discard: () => void
  /** `text` was stored: what was typed since stays. */
  saved: (text: string) => void
}

/** A field's text: what was typed, else what is `stored`, which may change
 *  under it. */
export function useTextDraft(
  agentType: AgentType,
  field: string,
  stored: string
): TextDraft {
  const typed = useTextDrafts(({ texts }) => texts[agentType]?.[field])
  const text = typed?.text ?? stored

  return {
    text,
    dirty: typed !== undefined,
    outdated:
      typed !== undefined && typed.from !== stored && typed.text !== stored,
    setText: useCallback(
      (text: string) =>
        setText(
          agentType,
          field,
          text === stored ? null : { text, from: stored }
        ),
      [agentType, field, stored]
    ),
    discard: useCallback(
      () => setText(agentType, field, null),
      [agentType, field]
    ),
    saved: useCallback(
      (text: string) => {
        const held = useTextDrafts.getState().texts[agentType]?.[field]
        if (!held) return
        setText(agentType, field, null)
        if (held.text !== text) {
          setText(agentType, field, { text: held.text, from: text })
        }
      },
      [agentType, field]
    ),
  }
}

export interface FormDraft<T> extends Omit<TextDraft, "text" | "setText"> {
  value: T
  change: (patch: Partial<T>) => void
  /** The form as `saved` takes it. */
  text: string
}

/** Several fields saved together, held as one text. */
export function useFormDraft<T extends object>(
  agentType: AgentType,
  field: string,
  stored: T
): FormDraft<T> {
  const { text, setText, ...draft } = useTextDraft(
    agentType,
    field,
    JSON.stringify(stored)
  )
  const value = useMemo(() => JSON.parse(text) as T, [text])
  return {
    ...draft,
    text,
    value,
    change: (patch) => setText(JSON.stringify({ ...value, ...patch })),
  }
}
