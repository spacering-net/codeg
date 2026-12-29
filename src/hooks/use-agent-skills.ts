"use client"

import { useCallback, useSyncExternalStore } from "react"

import { acpListAgentRuntimeSkills } from "@/lib/api"
import { listenSkillsChanged } from "@/lib/skills/changes"
import type { SkillsChanged } from "@/lib/skills/types"
import type { AgentSkillItem, AgentType } from "@/lib/types"

/**
 * The skills an agent sees from one folder, held ONCE per window and shared by
 * every component that reads them.
 *
 * They are what the agent's sessions load (`acpListAgentRuntimeSkills`): for
 * OpenCode that includes the `.claude` folders and the folders above the
 * workspace, which its Skills settings page does not list.
 *
 * Several readers routinely share a folder: a Codex tab's composer (its `$`
 * menu) and its transcript (its badge check) read the same list, and background
 * tabs stay mounted. So there is one entry per `${agentType}|${workspacePath}`,
 * every reader subscribes to it through `useSyncExternalStore`, and one scan
 * refreshes them all — including a reader that mounted after the list was
 * already loaded, which a per-reader copy would leave behind for good.
 *
 * Keyed by folder so project-scoped skills (`{folder}/.codex/skills`) never leak
 * into another workspace, and a key switch never serves the previous folder's
 * list. `Map`s throughout: the keys are paths codeg does not choose.
 */
interface SkillsEntry {
  readonly agentType: AgentType
  readonly workspacePath: string | null
  /** The last list a scan returned; null until one succeeds. */
  skills: AgentSkillItem[] | null
  /** Bumped by every scan started, so only the newest scan's answer lands: a
   *  slow earlier scan that answers last cannot overwrite a fresher list. */
  generation: number
  /** A scan whose answer is still wanted is running. */
  loading: boolean
  /** Kept while nothing read it, so nothing followed its changes: the next
   *  reader shows it, and scans it again. */
  stale: boolean
}

const entries = new Map<string, SkillsEntry>()
/** The folders some mounted component is reading right now. */
const readers = new Map<string, Set<() => void>>()
/** Keep recent lists for quick reopen, apart from entries with active readers. */
const MAX_INACTIVE_SKILL_LISTS = 32
let listeningForFocus = false
/** Stops following `skills://changed`; set while anything is read. */
let stopFollowingChanges: (() => void) | null = null

/** Stable empty answer: a fresh `[]` per read would never compare equal to
 *  itself as a `useSyncExternalStore` snapshot, and React would re-render
 *  forever. */
const EMPTY: AgentSkillItem[] = []

function makeKey(agentType: AgentType, workspacePath: string | null): string {
  return `${agentType}|${workspacePath ?? ""}`
}

/** Compared as serialized data so a field added to `AgentSkillItem` later is
 *  compared too. Lists are a few dozen entries and this runs once per scan. */
function sameSkills(
  a: readonly AgentSkillItem[],
  b: readonly AgentSkillItem[]
): boolean {
  return a === b || JSON.stringify(a) === JSON.stringify(b)
}

function entryFor(
  agentType: AgentType,
  workspacePath: string | null
): [string, SkillsEntry] {
  const key = makeKey(agentType, workspacePath)
  let entry = entries.get(key)
  if (!entry) {
    entry = {
      agentType,
      workspacePath,
      skills: null,
      generation: 0,
      loading: false,
      stale: false,
    }
    entries.set(key, entry)
  }
  return [key, entry]
}

/** Scan a folder's skills, superseding any scan of it already running. */
function scan(key: string, entry: SkillsEntry): void {
  const generation = ++entry.generation
  entry.loading = true
  // Forgotten (by invalidation) or superseded (by a newer scan) since it began.
  const stale = () =>
    entries.get(key) !== entry || entry.generation !== generation
  acpListAgentRuntimeSkills({
    agentType: entry.agentType,
    workspacePath: entry.workspacePath,
  }).then(
    (result) => {
      if (stale()) return
      entry.loading = false
      entry.stale = false
      const skills = result.supported ? result.skills : EMPTY
      // An unchanged list keeps its reference, so a refresh that found nothing
      // new re-renders no reader (nor re-parses a transcript's messages).
      if (entry.skills && sameSkills(entry.skills, skills)) return
      entry.skills = skills
      for (const onChange of readers.get(key) ?? []) onChange()
    },
    (err: unknown) => {
      if (stale()) return
      entry.loading = false
      // The last list that loaded stays up: a transient failure must not wipe
      // every `$` menu and transcript badge reading this folder.
      console.warn("[useAgentSkills] failed:", err)
    }
  )
}

// Rescan when the window regains focus: skills can change while it is in the
// background (the settings window creates or removes them). One scan per folder
// something on screen reads, however many components read it, and none for a
// folder nothing reads any more.
function onWindowFocus() {
  for (const key of readers.keys()) {
    const entry = entries.get(key)
    if (entry) scan(key, entry)
  }
}

// Codeg changed a skill or a link — from this window (the Harness page sits in
// the same window as the composers, so no focus event follows its changes),
// from another one, or from another client of the same server. The event
// names the agents that read a directory that changed; an empty list, or a
// reconnect after events may have been lost, could be anyone. Their folders
// that something reads are rescanned; the rest are forgotten, so the next
// reader scans afresh instead of being served a list from before the change.
function onSkillsChanged(change: SkillsChanged | null) {
  const named =
    change && change.agents.length > 0 ? new Set(change.agents) : null
  for (const [key, entry] of entries) {
    if (named && !named.has(entry.agentType)) continue
    if (readers.has(key)) scan(key, entry)
    else entries.delete(key)
  }
}

function keepRecentlyClosedList(key: string, entry: SkillsEntry) {
  // Insertion order tracks when a list became inactive. Leave active lists
  // shared by all readers regardless of how many folders are open.
  entries.delete(key)
  entries.set(key, entry)
  for (const oldest of entries.keys()) {
    if (entries.size - readers.size <= MAX_INACTIVE_SKILL_LISTS) break
    if (!readers.has(oldest)) entries.delete(oldest)
  }
}

function subscribe(
  agentType: AgentType,
  workspacePath: string | null,
  onChange: () => void
): () => void {
  const [key, entry] = entryFor(agentType, workspacePath)
  let keyReaders = readers.get(key)
  if (!keyReaders) {
    keyReaders = new Set()
    readers.set(key, keyReaders)
  }
  keyReaders.add(onChange)
  if (!listeningForFocus) {
    window.addEventListener("focus", onWindowFocus)
    listeningForFocus = true
  }
  stopFollowingChanges ??= listenSkillsChanged(onSkillsChanged)
  // Loaded already (another reader got here first): nothing to fetch. A failed
  // first scan left `skills` null, so the next reader to mount retries it; a
  // list kept while nothing read it is shown, and checked again.
  if ((entry.skills === null || entry.stale) && !entry.loading) {
    scan(key, entry)
  }
  return () => {
    keyReaders.delete(onChange)
    if (keyReaders.size === 0 && readers.get(key) === keyReaders) {
      readers.delete(key)
      keepRecentlyClosedList(key, entry)
    }
    if (readers.size === 0 && listeningForFocus) {
      window.removeEventListener("focus", onWindowFocus)
      listeningForFocus = false
    }
    if (readers.size === 0 && stopFollowingChanges) {
      stopFollowingChanges()
      stopFollowingChanges = null
      // From here on nothing hears of a change: whatever is kept may go out
      // of date before the next reader comes.
      for (const kept of entries.values()) kept.stale = true
    }
  }
}

const noReader = () => () => {}
const emptySnapshot = () => EMPTY

export function useAgentSkills(
  agentType: AgentType | null,
  workspacePath?: string | null
): AgentSkillItem[] {
  const normalizedPath = workspacePath ?? null
  const subscribeToFolder = useCallback(
    (onChange: () => void) =>
      agentType ? subscribe(agentType, normalizedPath, onChange) : noReader(),
    [agentType, normalizedPath]
  )
  const getSnapshot = useCallback(
    () =>
      agentType
        ? (entries.get(makeKey(agentType, normalizedPath))?.skills ?? EMPTY)
        : EMPTY,
    [agentType, normalizedPath]
  )
  return useSyncExternalStore(subscribeToFolder, getSnapshot, emptySnapshot)
}

/** The skills of an agent in a folder as far as they were read there, for
 *  whoever can't wait for a scan. */
export function knownAgentSkills(
  agentType: AgentType,
  workspacePath: string | null
): readonly AgentSkillItem[] {
  return entries.get(makeKey(agentType, workspacePath))?.skills ?? EMPTY
}

/**
 * Drop what is known about an agent's skills (every agent's, without one) after
 * they changed. A folder something on screen reads is rescanned at once, its
 * current list staying up until the new one lands; any other folder is
 * forgotten, so the next component to read it scans afresh.
 */
export function invalidateAgentSkillsCache(agentType?: AgentType) {
  for (const [key, entry] of entries) {
    if (agentType && entry.agentType !== agentType) continue
    if (readers.has(key)) scan(key, entry)
    else entries.delete(key)
  }
}
