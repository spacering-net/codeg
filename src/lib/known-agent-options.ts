"use client"

/**
 * Remembers what each agent's sessions last offered to set, so the composer's
 * agent settings are there the moment a conversation is opened or started,
 * and not once its session is up, seconds later. The session's own answer
 * replaces it.
 *
 * Kept per backend, agent and source: two sources of an agent offer different
 * models, and two hosts are two different worlds. What a conversation is SET
 * to is not kept here; its row says that. `starts` holds what new
 * conversations began with, which nothing else says before one's session is
 * up, per folder: an agent's own default can come from the project.
 *
 * Persisted as `advertised-commands-store` is, for the same reasons: one
 * localStorage key per entry, a `storage` event bringing the other windows up
 * to date, a cap on the total that drops the entry used least recently, and a
 * stored value nothing can read counting as nothing remembered. Only what the
 * agent shows in its menus is in it, never an address or a key.
 */

import type { AgentInstanceId } from "@/lib/agent-contract"
import { backendStorageKey } from "@/lib/backend-storage-key"
import type {
  AgentType,
  PromptCapabilitiesInfo,
  SessionConfigOptionInfo,
  SessionModeInfo,
} from "@/lib/types"

/** Each entry's key: this prefix, then `[version, backend, agent, source]` as
 *  JSON. */
const KEY_PREFIX = "codeg:agent-options:"
/** Raised when the stored shape changes: another version's entries are not
 *  read. */
const VERSION = 2

/** At most this many characters across every entry's key and value. An agent
 *  that lists hundreds of models takes tens of thousands of them. */
export const MAX_STORED_CHARS = 512 * 1024

/** An entry that hasn't changed is stamped as used again after this long. */
const RESTAMP_MS = 60 * 60 * 1000

/** Folders whose start is remembered, and options the last session lacked. */
const MAX_STARTS = 12
const MAX_OTHERS = 12

/** What a session is set to. */
export interface SettingValues {
  mode: string | null
  /** By option id, as `config-option-values` spells them. */
  options: Readonly<Record<string, string>>
}

export interface KnownStart {
  /** The folder it started in; `null` for a chat without one. */
  folder: string | null
  values: SettingValues
}

/** What a source of an agent is known to offer. The options' own current
 *  values are blank: which one a session is on is for the reader to say. */
export interface KnownAgentOptions {
  modes: readonly SessionModeInfo[]
  /** What its last session offered. */
  options: readonly SessionConfigOptionInfo[]
  /** What earlier ones offered and that one didn't: the effort levels, after
   *  a model that has none. */
  others: readonly SessionConfigOptionInfo[]
  /** What new conversations began with, the latest first. */
  starts: readonly KnownStart[]
  /** What it takes in a message; `null` while no session has said. */
  prompt: PromptCapabilitiesInfo | null
}

interface Entry {
  readonly known: KnownAgentOptions
  /** When it was last offered (ms since the epoch); orders eviction. */
  readonly at: number
  /** When a new conversation last began on it; 0 for never. */
  readonly startedAt: number
}

/** This window's copy, by storage key. */
let entries: Map<string, Entry> | null = null
const listeners = new Set<() => void>()
let windowBound = false

function storageKeyOf(agentType: AgentType, source: AgentInstanceId): string {
  return (
    KEY_PREFIX +
    JSON.stringify([VERSION, backendStorageKey(), agentType, source])
  )
}

/** The part of a key that every source of an agent shares, on one backend. */
function agentKeyOf(agentType: AgentType): string {
  const all = JSON.stringify([VERSION, backendStorageKey(), agentType])
  return `${KEY_PREFIX}${all.slice(0, -1)},`
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value)
}

function isText(value: unknown): value is string {
  return typeof value === "string"
}

function isOptionalText(value: unknown): boolean {
  return value == null || isText(value)
}

function isListOf(value: unknown, isOne: (one: unknown) => boolean): boolean {
  return Array.isArray(value) && value.every(isOne)
}

function isMode(value: unknown): boolean {
  return (
    isRecord(value) &&
    isText(value.id) &&
    isText(value.name) &&
    isOptionalText(value.description)
  )
}

function isChoice(value: unknown): boolean {
  if (!isRecord(value) || !isText(value.value) || !isText(value.name)) {
    return false
  }
  const efforts = value.reasoning_efforts
  return (
    isOptionalText(value.description) &&
    (efforts == null ||
      (isRecord(efforts) &&
        isListOf(efforts.values, isText) &&
        isOptionalText(efforts.recommended)))
  )
}

function isKind(value: unknown): boolean {
  if (!isRecord(value)) return false
  if (value.type === "boolean") return typeof value.current_value === "boolean"
  return (
    value.type === "select" &&
    isText(value.current_value) &&
    isListOf(value.options, isChoice) &&
    isListOf(
      value.groups,
      (group) =>
        isRecord(group) &&
        isText(group.group) &&
        isText(group.name) &&
        isListOf(group.options, isChoice)
    )
  )
}

function isOption(value: unknown): boolean {
  return (
    isRecord(value) &&
    isText(value.id) &&
    isText(value.name) &&
    isOptionalText(value.description) &&
    isOptionalText(value.category) &&
    isOptionalText(value.recommended_value) &&
    isKind(value.kind)
  )
}

function isStart(value: unknown): boolean {
  return (
    isRecord(value) &&
    (value.folder === null || isText(value.folder)) &&
    isRecord(value.values) &&
    (value.values.mode === null || isText(value.values.mode)) &&
    isRecord(value.values.options) &&
    Object.values(value.values.options).every(isText)
  )
}

function isPrompt(value: unknown): boolean {
  return (
    isRecord(value) &&
    typeof value.image === "boolean" &&
    typeof value.audio === "boolean" &&
    typeof value.embedded_context === "boolean"
  )
}

function sameKnown(a: KnownAgentOptions, b: KnownAgentOptions): boolean {
  return a === b || JSON.stringify(a) === JSON.stringify(b)
}

/** One stored value, or `null` when it is not one of ours. `previous` lends
 *  its object when nothing in it changed, so its readers render nothing. */
function parseValue(raw: string | null, previous: Entry | undefined) {
  if (!raw) return null
  let value: unknown
  try {
    value = JSON.parse(raw)
  } catch {
    return null
  }
  if (!isRecord(value)) return null
  const { at, startedAt, modes, options, others, starts, prompt } = value
  if (typeof at !== "number" || typeof startedAt !== "number") return null
  if (
    !isListOf(modes, isMode) ||
    !isListOf(options, isOption) ||
    !isListOf(others, isOption) ||
    !isListOf(starts, isStart) ||
    !(prompt === null || isPrompt(prompt))
  ) {
    return null
  }
  const known = { modes, options, others, starts, prompt } as KnownAgentOptions
  const entry: Entry = {
    at,
    startedAt,
    known:
      previous && sameKnown(previous.known, known) ? previous.known : known,
  }
  return entry
}

/** Every key this module may have written, or `undefined` when storage
 *  cannot be read at all. */
function storedKeys(): string[] | undefined {
  try {
    const keys: string[] = []
    for (let index = 0; index < localStorage.length; index += 1) {
      const key = localStorage.key(index)
      if (key?.startsWith(KEY_PREFIX)) keys.push(key)
    }
    return keys
  } catch {
    return undefined
  }
}

function readStored(key: string): string | null {
  try {
    return localStorage.getItem(key)
  } catch {
    return null
  }
}

function removeStored(key: string): void {
  try {
    localStorage.removeItem(key)
  } catch {
    /* nothing to do: the entry simply stays */
  }
}

function notify() {
  for (const listener of listeners) listener()
}

function bindWindow(): void {
  if (windowBound || typeof window === "undefined") return
  windowBound = true
  window.addEventListener("storage", (event) => {
    // Only a window that has read the record holds a copy to bring up to
    // date. Storage cleared altogether (a `null` key) leaves this window's
    // own copy, which is still true.
    const copy = entries
    if (!copy || !event.key?.startsWith(KEY_PREFIX)) return
    // What is stored now, not the event's `newValue`: events queue, and one
    // sent before this window's own newer write would put the older one back.
    const previous = copy.get(event.key)
    const next = parseValue(readStored(event.key), previous)
    // One evicted for room, or older than what this window couldn't store.
    if (!next || (previous && next.at < previous.at)) return
    copy.set(event.key, next)
    if (
      next.known !== previous?.known ||
      next.startedAt !== previous.startedAt
    ) {
      notify()
    }
  })
}

function load(): Map<string, Entry> {
  if (typeof window === "undefined") {
    // Not kept: this module outlives a server render, whose empty record
    // would make the first read in the browser skip localStorage.
    return new Map()
  }
  bindWindow()
  if (!entries) {
    entries = new Map()
    for (const key of storedKeys() ?? []) {
      const entry = parseValue(readStored(key), undefined)
      if (entry) entries.set(key, entry)
    }
  }
  return entries
}

/** Store the entry, dropping the ones used least recently when that takes
 *  more room than there is. One that would fill it by itself stays in this
 *  window's copy only, as does everything while storage can't be written. */
function store(key: string, entry: Entry): void {
  const { at, startedAt, known } = entry
  const value = JSON.stringify({ at, startedAt, ...known })
  if (key.length + value.length > MAX_STORED_CHARS) {
    removeStored(key)
    return
  }
  try {
    localStorage.setItem(key, value)
  } catch {
    return
  }
  const sized = (storedKeys() ?? []).map((stored) => {
    const raw = readStored(stored) ?? ""
    return { key: stored, raw, size: stored.length + raw.length }
  })
  let total = sized.reduce((sum, item) => sum + item.size, 0)
  if (total <= MAX_STORED_CHARS) return
  // A value nothing can read is as good as gone: it goes before any entry.
  const ranked = sized
    .map((item) => ({
      ...item,
      at: parseValue(item.raw, undefined)?.at ?? Number.NEGATIVE_INFINITY,
    }))
    .sort((a, b) => (a.at === b.at ? 0 : a.at < b.at ? -1 : 1))
  for (const item of ranked) {
    if (total <= MAX_STORED_CHARS) break
    if (item.key === key) continue
    removeStored(item.key)
    total -= item.size
  }
}

/** What the agent says of the option, without what this session is set to,
 *  and without what a surface laid over it for now (why it can't be changed).
 */
function blank(option: SessionConfigOptionInfo): SessionConfigOptionInfo {
  const { id, name, description, category, recommended_value, kind } = option
  return {
    id,
    name,
    description,
    category,
    recommended_value,
    kind:
      kind.type === "boolean"
        ? { ...kind, current_value: false }
        : { ...kind, current_value: "" },
  }
}

/**
 * Record what a session on `source` offers, replacing what the one before it
 * did. `start`: it is a new conversation's, which nobody has changed for this
 * once, so the next one will begin the same way.
 */
export function rememberAgentOptions(
  agentType: AgentType,
  source: AgentInstanceId,
  offered: {
    modes: readonly SessionModeInfo[]
    options: readonly SessionConfigOptionInfo[]
    prompt?: PromptCapabilitiesInfo | null
  },
  start?: KnownStart
): void {
  if (typeof window === "undefined") return
  const copy = load()
  const key = storageKeyOf(agentType, source)
  const previous = copy.get(key)
  const options = offered.options.map(blank)
  const before = previous
    ? [...previous.known.options, ...previous.known.others]
    : []
  const starts = previous?.known.starts ?? []
  const known: KnownAgentOptions = {
    modes: offered.modes,
    options,
    others: before
      .filter((old) => !options.some((option) => option.id === old.id))
      .slice(0, MAX_OTHERS),
    starts: start
      ? [start, ...starts.filter((s) => s.folder !== start.folder)].slice(
          0,
          MAX_STARTS
        )
      : starts,
    prompt: offered.prompt ?? previous?.known.prompt ?? null,
  }
  const now = Date.now()
  const unchanged = previous !== undefined && sameKnown(previous.known, known)
  if (unchanged && !start && now - previous.at < RESTAMP_MS) return
  const entry: Entry = {
    known: unchanged ? previous.known : known,
    at: now,
    startedAt: start ? now : (previous?.startedAt ?? 0),
  }
  copy.set(key, entry)
  store(key, entry)
  if (entry.known !== previous?.known || start) notify()
}

/**
 * What `source` is known to offer, or `null` when no session of it has been
 * seen here. `null` for `source`: the one the agent's last new conversation
 * began on, for a draft that can't say yet which it will be. A
 * `useSyncExternalStore`-safe snapshot.
 */
export function getKnownAgentOptions(
  agentType: AgentType,
  source: AgentInstanceId | null
): KnownAgentOptions | null {
  const copy = load()
  if (source !== null) {
    return copy.get(storageKeyOf(agentType, source))?.known ?? null
  }
  const agentKey = agentKeyOf(agentType)
  let latest: Entry | null = null
  for (const [key, entry] of copy) {
    if (!key.startsWith(agentKey) || entry.startedAt === 0) continue
    if (!latest || entry.startedAt > latest.startedAt) latest = entry
  }
  return latest?.known ?? null
}

/** What the last new conversation in `folder` began with; `null` when none
 *  has begun there. */
export function knownStartAt(
  known: KnownAgentOptions,
  folder: string | null
): SettingValues | null {
  return known.starts.find((start) => start.folder === folder)?.values ?? null
}

/** The same, else as the last one anywhere: a guess, for what is put right
 *  before anything runs on it. */
export function knownStartIn(
  known: KnownAgentOptions,
  folder: string | null
): SettingValues | null {
  return knownStartAt(known, folder) ?? known.starts[0]?.values ?? null
}

export function subscribeKnownAgentOptions(listener: () => void): () => void {
  bindWindow()
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/** Test-only: read localStorage again. */
export function resetKnownAgentOptionsForTest(): void {
  entries = null
}
