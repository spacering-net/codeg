"use client"

// Event family: session selectors (modes, config options, commands, caps).

import type {
  AvailableCommandInfo,
  SessionConfigKindInfo,
  SessionConfigOptionInfo,
  SessionConfigSelectOptionInfo,
  SessionModeStateInfo,
  PromptCapabilitiesInfo,
} from "@/lib/types"

// Per-agentType cache for selectors (modes / configOptions).
// Populated when real data arrives from the backend.
// Used as UI-layer fallback when the connection hasn't received real data yet.
export const selectorsCache = new Map<
  string,
  {
    modes: SessionModeStateInfo | null
    configOptions: SessionConfigOptionInfo[] | null
  }
>()

export function getCachedSelectors(agentType: string) {
  return selectorsCache.get(agentType) ?? null
}

export function sameModes(
  a: SessionModeStateInfo | null,
  b: SessionModeStateInfo
): boolean {
  if (a === b) return true
  if (!a) return false
  if (a.current_mode_id !== b.current_mode_id) return false
  if (a.available_modes.length !== b.available_modes.length) return false
  for (let i = 0; i < a.available_modes.length; i += 1) {
    const left = a.available_modes[i]
    const right = b.available_modes[i]
    if (
      left.id !== right.id ||
      left.name !== right.name ||
      left.description !== right.description
    ) {
      return false
    }
  }
  return true
}

export function samePromptCapabilities(
  a: PromptCapabilitiesInfo,
  b: PromptCapabilitiesInfo
): boolean {
  return (
    a.image === b.image &&
    a.audio === b.audio &&
    a.embedded_context === b.embedded_context
  )
}

/**
 * One select entry against another, everything rendered included: a model
 * entry's `reasoning_efforts` sets the effort range on its row, and an agent
 * can change it without touching anything else (a codex catalog refresh that
 * gives an unselected model another level) — a push swallowed here would leave
 * the row's range stale.
 */
function sameSelectEntry(
  a: SessionConfigSelectOptionInfo,
  b: SessionConfigSelectOptionInfo
): boolean {
  if (
    a.value !== b.value ||
    a.name !== b.name ||
    a.description !== b.description
  ) {
    return false
  }
  const left = a.reasoning_efforts ?? null
  const right = b.reasoning_efforts ?? null
  if (left === right) return true
  if (!left || !right) return false
  return (
    (left.recommended ?? null) === (right.recommended ?? null) &&
    left.values.length === right.values.length &&
    left.values.every((level, index) => level === right.values[index])
  )
}

/**
 * The session modes once they follow the agent's mode selector (a `select`
 * under the `mode` category or id), when that selector names one of the
 * session's own modes — the live twin of the backend's `SessionState`
 * handling of `SessionConfigOptions`. Antigravity 1.5.2 answers a mode pick
 * made through the selector without a `current_mode_update` (#1309). Grok's
 * effort list shares the category, but its values are no mode, so it never
 * moves one. Returns `modes` itself when nothing changes.
 */
function isModeOption(option: SessionConfigOptionInfo): boolean {
  return option.category === "mode" || option.id === "mode"
}

/**
 * The options with every mode selector that lists `modeId` pointed at it —
 * the live twin of `SessionState`'s handling of `ModeChanged`: Antigravity
 * 1.5.2 answers `session/set_mode` with `{}` and pushes no option list
 * (#1309). Returns `options` itself when nothing changes.
 */
export function modeOptionsPointedAt(
  options: SessionConfigOptionInfo[],
  modeId: string
): SessionConfigOptionInfo[] {
  let next: SessionConfigOptionInfo[] | null = null
  options.forEach((option, i) => {
    if (!isModeOption(option) || option.kind.type !== "select") return
    const kind = option.kind
    const listed =
      kind.options.some((o) => o.value === modeId) ||
      kind.groups.some((g) => g.options.some((o) => o.value === modeId))
    if (!listed || kind.current_value === modeId) return
    next ??= [...options]
    next[i] = { ...option, kind: { ...kind, current_value: modeId } }
  })
  return next ?? options
}

export function modesFollowingModeOption(
  modes: SessionModeStateInfo | null,
  options: SessionConfigOptionInfo[]
): SessionModeStateInfo | null {
  if (!modes) return modes
  for (const option of options) {
    if (!isModeOption(option) || option.kind.type !== "select") continue
    const value = option.kind.current_value
    if (!modes.available_modes.some((mode) => mode.id === value)) continue
    if (value === modes.current_mode_id) return modes
    return { ...modes, current_mode_id: value }
  }
  return modes
}

export function sameConfigOptions(
  a: SessionConfigOptionInfo[] | null,
  b: SessionConfigOptionInfo[]
): boolean {
  if (a === b) return true
  if (!a) return false
  if (a.length !== b.length) return false

  for (let i = 0; i < a.length; i += 1) {
    const left = a[i]
    const right = b[i]
    if (
      left.id !== right.id ||
      left.name !== right.name ||
      left.description !== right.description ||
      left.category !== right.category ||
      // Rendered (the "recommended" badge), so it has to be compared or a
      // push that changes ONLY the recommendation is swallowed and the badge
      // goes stale. codex publishes `reasoning_effort`'s recommendation as the
      // CURRENT model's default, so it moves on its own schedule.
      (left.recommended_value ?? null) !== (right.recommended_value ?? null)
    ) {
      return false
    }

    const leftKind = left.kind
    const rightKind = right.kind
    if (leftKind.type !== rightKind.type) return false

    // Every kind must compare its own `current_value`. Falling through as
    // "equal" is how the agent's authoritative answer to a boolean toggle got
    // swallowed (#709) — so an unrecognized kind reports *unequal* instead: a
    // redundant re-render on a cold path is the cheap failure, a dropped state
    // update is the expensive one.
    if (leftKind.type === "boolean") {
      if (leftKind.current_value !== rightKind.current_value) return false
      continue
    }

    if (leftKind.type !== "select") return false

    if (leftKind.current_value !== rightKind.current_value) return false
    if (leftKind.options.length !== rightKind.options.length) return false
    if (leftKind.groups.length !== rightKind.groups.length) return false

    for (let j = 0; j < leftKind.options.length; j += 1) {
      if (!sameSelectEntry(leftKind.options[j], rightKind.options[j])) {
        return false
      }
    }

    for (let j = 0; j < leftKind.groups.length; j += 1) {
      const lg = leftKind.groups[j]
      const rg = rightKind.groups[j]
      if (lg.group !== rg.group || lg.name !== rg.name) return false
      if (lg.options.length !== rg.options.length) return false
      for (let k = 0; k < lg.options.length; k += 1) {
        if (!sameSelectEntry(lg.options[k], rg.options[k])) return false
      }
    }
  }
  return true
}

export function sameCommands(
  a: AvailableCommandInfo[] | null,
  b: AvailableCommandInfo[]
): boolean {
  if (a === b) return true
  if (!a) return false
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i += 1) {
    if (
      a[i].name !== b[i].name ||
      a[i].description !== b[i].description ||
      a[i].input_hint !== b[i].input_hint ||
      // claude-agent-acp 0.99.1 sends the list again once it has read Claude
      // Code's skill list, with the same commands and only their skill marks
      // added: that list must replace the one before it.
      Boolean(a[i].skill) !== Boolean(b[i].skill) ||
      (a[i].skill_path ?? null) !== (b[i].skill_path ?? null)
    ) {
      return false
    }
  }
  return true
}

/**
 * The kind an optimistic `setConfigOption` lands on, or `null` when the pick
 * changes nothing — or cannot be interpreted here, in which case the agent's
 * own answer is left to settle it.
 *
 * Config values are opaque strings the whole way down (this store, the Tauri
 * command, the web handler, the preference store); only the backend's wire
 * encoder knows an option's kind decides the payload, turning `"true"` into a
 * real JSON boolean. This is the mirror of that decode, and it is deliberately
 * strict about the two values a toggle emits: guessing "off" for anything else
 * would be a silent lie about whether the agent may run tools unasked.
 */
export function nextConfigOptionKind(
  kind: SessionConfigKindInfo,
  valueId: string
): SessionConfigKindInfo | null {
  if (kind.type === "select") {
    if (kind.current_value === valueId) return null
    return { ...kind, current_value: valueId }
  }
  if (kind.type === "boolean") {
    if (valueId !== "true" && valueId !== "false") return null
    const nextValue = valueId === "true"
    if (kind.current_value === nextValue) return null
    return { ...kind, current_value: nextValue }
  }
  return null
}

export function dedupeCommandsByName(
  commands: AvailableCommandInfo[]
): AvailableCommandInfo[] {
  const seen = new Set<string>()
  let deduped: AvailableCommandInfo[] | null = null

  for (let i = 0; i < commands.length; i += 1) {
    const command = commands[i]
    if (seen.has(command.name)) {
      deduped ??= commands.slice(0, i)
      continue
    }

    seen.add(command.name)
    deduped?.push(command)
  }

  return deduped ?? commands
}
