"use client"

/**
 * The conversations with a question of their agent's that the user hasn't
 * answered. One lasts as long as nobody answers it, whether its conversation is
 * open anywhere or not, so the lists can't know it from the connections here.
 */

import { useEffect } from "react"
import { create } from "zustand"

import { getCollabAtWork } from "@/lib/api"
import { COLLAB_CHANGED_EVENT } from "@/lib/collab"
import { onTransportReconnect, subscribe } from "@/lib/platform"

import { registerBackendScopedStoreReset } from "./backend-scoped-store-reset"

const NONE: ReadonlySet<number> = new Set()

const useStore = create<{ asking: ReadonlySet<number> }>(() => ({
  asking: NONE,
}))

let readers = 0
let disposers: Array<() => void> = []
/** Counts the backends: an answer of the one before is dropped. */
let backend = 0
let reading = false
let readAgain = false

/** One read at a time: a tree at work says often that it changed. */
async function read(): Promise<void> {
  if (reading) {
    readAgain = true
    return
  }
  reading = true
  do {
    readAgain = false
    const asked = backend
    try {
      const { asking } = await getCollabAtWork()
      if (asked !== backend) continue
      const held = useStore.getState().asking
      const same =
        held.size === asking.length && asking.every((id) => held.has(id))
      if (!same) useStore.setState({ asking: new Set(asking) })
    } catch (error) {
      // What is shown stays, and the next change reads again.
      console.warn("[UnansweredQuestions] read:", error)
    }
  } while (readAgain && readers > 0)
  reading = false
}

function start(): void {
  let over = false
  disposers.push(() => {
    over = true
  })
  void subscribe(COLLAB_CHANGED_EVENT, () => void read()).then(
    (dispose) => {
      if (over) dispose()
      else disposers.push(dispose)
    },
    () => {}
  )
  try {
    const offReconnect = onTransportReconnect(() => void read())
    if (offReconnect) disposers.push(offReconnect)
  } catch {
    // No transport yet: nothing to reconnect.
  }
}

function show(): () => void {
  readers += 1
  if (readers === 1) {
    start()
    void read()
  }
  return () => {
    readers -= 1
    if (readers > 0) return
    const running = disposers
    disposers = []
    for (const dispose of running) dispose()
  }
}

/** The conversations with an unanswered question, kept current while mounted.
 *  For a surface that marks a whole list: subscribe once. */
export function useUnansweredQuestions(): ReadonlySet<number> {
  useEffect(show, [])
  return useStore((state) => state.asking)
}

/** Whether one conversation has one, for a single mark. */
export function useHasUnansweredQuestion(
  conversationId: number | null
): boolean {
  useEffect(
    () => (conversationId === null ? undefined : show()),
    [conversationId]
  )
  return useStore(
    (state) => conversationId !== null && state.asking.has(conversationId)
  )
}

function reset(): void {
  backend += 1
  useStore.setState({ asking: NONE })
  if (readers > 0) void read()
}

registerBackendScopedStoreReset(reset)
