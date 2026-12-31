"use client"

/**
 * The trees of agents this window shows. A tree is held once however many
 * places show it or a conversation of it, and read again when the backend says
 * it changed and after the transport reconnects. Nothing is read for a tree
 * nobody shows: it is marked, and read again by the next one that does, which
 * shows the held one meanwhile.
 */

import { useEffect } from "react"
import { create } from "zustand"

import { getCollabTree } from "@/lib/api"
import {
  COLLAB_CHANGED_EVENT,
  type CollabChanged,
  type CollabTree,
} from "@/lib/collab"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"

/** Trees nobody shows are let go of beyond this many conversations. */
const HELD_MAX = 64

interface CollabTreeStore {
  /** By each conversation that was asked for; `null`: it is in no tree. */
  trees: ReadonlyMap<number, CollabTree | null>
}

export const useCollabTreeStore = create<CollabTreeStore>(() => ({
  trees: new Map(),
}))

/** How many show the tree of a conversation. */
const readers = new Map<number, number>()
/** The conversations whose held tree may be behind. */
const stale = new Set<number>()
interface Read {
  /** The trees that changed meanwhile. */
  changed: Set<number>
  /** Any may have, unheard: the link was down, or nobody listened. */
  missed: boolean
}
/** The reads under way, by the conversation asked for. */
const reads = new Map<number, Read>()
/** Counts the backends: an answer of the one before is dropped. */
let backend = 0

const heldTree = (conversationId: number) =>
  useCollabTreeStore.getState().trees.get(conversationId)

/** `next` with every row that says the same as before being the one before, so
 *  what shows one agent renders again only for that one. */
export function shareCollabTree(
  prev: CollabTree | null | undefined,
  next: CollabTree
): CollabTree {
  if (!prev || prev.root_id !== next.root_id) return next
  const share = <T extends object>(
    before: T[],
    after: T[],
    keyOf: (row: T) => string | number
  ): T[] => {
    const known = new Map(before.map((row) => [keyOf(row), row]))
    let same = before.length === after.length
    const rows = after.map((row, index) => {
      const held = known.get(keyOf(row))
      const kept =
        held && JSON.stringify(held) === JSON.stringify(row) ? held : row
      if (kept !== before[index]) same = false
      return kept
    })
    return same ? before : rows
  }
  const agents = share(prev.agents, next.agents, (row) => row.conversation_id)
  const runs = share(prev.runs, next.runs, (row) => row.id)
  const messages = share(prev.messages, next.messages, (row) => row.id)
  if (
    agents === prev.agents &&
    runs === prev.runs &&
    messages === prev.messages &&
    prev.root_paused === next.root_paused
  ) {
    return prev
  }
  return { ...next, agents, runs, messages }
}

const isIn = (tree: CollabTree, conversationId: number): boolean =>
  tree.root_id === conversationId ||
  tree.agents.some((agent) => agent.conversation_id === conversationId)

function apply(asked: number, answer: CollabTree | null): void {
  const { trees } = useCollabTreeStore.getState()
  const next = new Map(trees)
  if (answer === null) {
    next.set(asked, null)
    stale.delete(asked)
  } else {
    const before = [...trees.values()].find(
      (tree) => tree?.root_id === answer.root_id
    )
    const tree = shareCollabTree(before, answer)
    for (const id of new Set([asked, ...trees.keys(), ...readers.keys()])) {
      if (id !== asked && !isIn(tree, id)) continue
      next.set(id, tree)
      stale.delete(id)
    }
  }
  for (const id of next.keys()) {
    if (next.size <= HELD_MAX) break
    if (!readers.has(id)) next.delete(id)
  }
  const same =
    next.size === trees.size &&
    [...next].every(([id, tree]) => trees.has(id) && trees.get(id) === tree)
  if (!same) useCollabTreeStore.setState({ trees: next })
}

async function read(conversationId: number): Promise<void> {
  if (reads.has(conversationId)) return
  const asked = backend
  const current: Read = { changed: new Set(), missed: false }
  reads.set(conversationId, current)
  let root: number | null = null
  try {
    // A change must not slip in between.
    await listening
    const answer = await getCollabTree(conversationId)
    if (asked !== backend) return
    apply(conversationId, answer ?? null)
    root = answer?.root_id ?? conversationId
  } catch (error) {
    if (asked !== backend) return
    // The held one stays; the next change, or the next one to show it, reads.
    stale.add(conversationId)
    console.warn("[collab] the tree could not be read:", error)
  }
  reads.delete(conversationId)
  // It may have been read before the change.
  if (root === null) {
    const again = current.missed || current.changed.size > 0
    if (again && readers.has(conversationId)) void read(conversationId)
  } else if (current.missed || current.changed.has(root)) {
    treeChanged(root)
  }
}

function markMissed(): void {
  for (const id of useCollabTreeStore.getState().trees.keys()) stale.add(id)
  for (const current of reads.values()) current.missed = true
}

function treeChanged(rootId: number): void {
  for (const { changed } of reads.values()) changed.add(rootId)
  let shown: number | null = null
  for (const [id, tree] of useCollabTreeStore.getState().trees) {
    if (tree ? tree.root_id !== rootId : id !== rootId) continue
    stale.add(id)
    if (readers.has(id)) shown ??= id
  }
  // One read is enough: its answer is given to all of them.
  if (shown !== null) void read(shown)
  // It may be the tree of one that couldn't be read yet.
  for (const id of readers.keys()) {
    if (heldTree(id) === undefined) void read(id)
  }
}

/** Read every tree that is shown again, once each. */
function readShown(): void {
  const roots = new Set<number>()
  for (const id of readers.keys()) {
    const root = heldTree(id)?.root_id ?? id
    if (roots.has(root)) continue
    roots.add(root)
    void read(id)
  }
}

let stop: (() => void) | null = null
/** Settled once changes are heard, or can't be. */
let listening: Promise<void> = Promise.resolve()

function start(): void {
  let over = false
  const off: Array<() => void> = []
  stop = () => {
    over = true
    for (const dispose of off) dispose()
  }
  const listen = async () => {
    const dispose = await subscribe<CollabChanged>(
      COLLAB_CHANGED_EVENT,
      ({ root_id }) => treeChanged(root_id)
    )
    if (over) {
      dispose()
      return
    }
    off.push(dispose)
    const offReconnect = onTransportReconnect(() => {
      markMissed()
      readShown()
    })
    if (offReconnect) off.push(offReconnect)
  }
  listening = listen().catch((error: unknown) => {
    console.warn("[collab] changes to the trees are not heard:", error)
  })
}

/** Keep the tree `conversationId` is in current until the returned release is
 *  called: for what isn't a component. */
export function holdCollabTree(conversationId: number): () => void {
  if (readers.size === 0) start()
  readers.set(conversationId, (readers.get(conversationId) ?? 0) + 1)
  if (heldTree(conversationId) === undefined || stale.has(conversationId)) {
    void read(conversationId)
  }
  let held = true
  return () => {
    if (!held) return
    held = false
    const left = (readers.get(conversationId) ?? 0) - 1
    if (left > 0) {
      readers.set(conversationId, left)
      return
    }
    readers.delete(conversationId)
    if (readers.size > 0) return
    stop?.()
    stop = null
    // Nobody hears of changes any more.
    markMissed()
  }
}

/**
 * What `select` finds in the tree `conversationId` is in. Renders again only
 * when that is another value, so a card that picks its agent out isn't
 * rendered for the others: `select` returns something the tree holds, or a
 * plain value, never a new object. It gets `null` for a conversation in no
 * tree, and while the tree is first read.
 */
export function useCollabSelect<T>(
  conversationId: number | null,
  select: (tree: CollabTree | null) => T
): T {
  useEffect(
    () => (conversationId == null ? undefined : holdCollabTree(conversationId)),
    [conversationId]
  )
  return useCollabTreeStore((state) =>
    select(
      conversationId == null ? null : (state.trees.get(conversationId) ?? null)
    )
  )
}

const whole = (tree: CollabTree | null) => tree

/** The tree `conversationId` is in, kept current while mounted; `null` when it
 *  is in none, and while it is first read. */
export function useCollabTree(
  conversationId: number | null
): CollabTree | null {
  return useCollabSelect(conversationId, whole)
}

export function resetCollabTrees(): void {
  backend += 1
  reads.clear()
  stale.clear()
  useCollabTreeStore.setState({ trees: new Map() })
  readShown()
}

registerBackendScopedStoreReset(resetCollabTrees)
