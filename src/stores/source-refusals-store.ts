"use client"

/**
 * The conversations whose first message was refused because the rules pick
 * nothing to run it on. By then its draft has become a conversation, whose
 * composer goes on asking as the draft's did: until the message went out, or
 * the user settled it.
 */

import { create } from "zustand"

import type { PickOutcome } from "@/lib/agent-contract"
import type { SourceError } from "@/lib/source-error"

import { registerBackendScopedStoreReset } from "./backend-scoped-store-reset"

export type SourceRefusal = Extract<
  SourceError,
  { code: "source_ask" | "no_source" }
>

interface SourceRefusalsStore {
  /** By conversation id. */
  refused: Readonly<Record<number, SourceRefusal>>
}

export const useSourceRefusalsStore = create<SourceRefusalsStore>(() => ({
  refused: {},
}))

/** Keeps why a message of the conversation was refused. Any other error is
 *  left out: what the conversation is on, when it can't be used, is told by
 *  the conversation itself. */
export function noteSourceRefusal(
  conversationId: number,
  error: SourceError
): void {
  if (error.code !== "source_ask" && error.code !== "no_source") return
  useSourceRefusalsStore.setState(({ refused }) => ({
    refused: { ...refused, [conversationId]: error },
  }))
}

/** A message went out, or the user chose what to run it on. */
export function settleSourceRefusal(conversationId: number): void {
  useSourceRefusalsStore.setState((state) => {
    if (!(conversationId in state.refused)) return state
    const refused = { ...state.refused }
    delete refused[conversationId]
    return { refused }
  })
}

/** Why the conversation's first message was refused; `null` for a draft. */
export function useSourceRefused(
  conversationId: number | null
): SourceRefusal | null {
  return useSourceRefusalsStore((state) =>
    conversationId === null ? null : (state.refused[conversationId] ?? null)
  )
}

/** What the picker answered when it was refused. */
export function refusalAsOutcome(
  refusal: SourceRefusal | null
): PickOutcome | null {
  if (!refusal) return null
  return refusal.code === "source_ask"
    ? { type: "ask_user", candidates: refusal.candidates }
    : { type: "no_source", why: refusal.why }
}

function reset(): void {
  useSourceRefusalsStore.setState({ refused: {} })
}

registerBackendScopedStoreReset(reset)

/** Test-only: nothing was refused. */
export const resetSourceRefusalsForTest = reset
