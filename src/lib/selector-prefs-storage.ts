"use client"

/**
 * The NEW-CONVERSATION DEFAULT (mode & config option selections) per
 * agentType, in localStorage (codeg#1179). Written only by an explicit pick
 * in a draft (the surfaces decide at pick time); read by new drafts, and once
 * by a legacy conversation that never recorded a selection of its own. Every
 * existing conversation keeps its own selection on its row
 * (`conversation.selector_state`, written by the backend), which the backend
 * replays on connect instead of this default — so picking in one
 * conversation never changes another, and changing the default never changes
 * an existing conversation.
 *
 * Structure hash is stored alongside values — when the saved value no
 * longer exists in the current option set (item renamed / removed) the
 * backend's `set_session_config_option` will reject the application and
 * the stale value is naturally dropped on the next user pick.
 *
 * Preferences are shipped to the backend at `acp_connect` time (see
 * `getSavedPrefsForConnect`) which applies them to the agent BEFORE
 * the initial `session_modes` / `session_config_options` events are
 * emitted. Snapshots, replays, and live events therefore all carry the
 * user-preferred values uniformly — there is no client-side "intercept
 * incoming event and overwrite locally" path.
 */

import type { SessionModeStateInfo } from "@/lib/types"

const STORAGE_KEY = "codeg:selector-prefs"

interface SelectorPrefs {
  modeId?: string
  configValues?: Record<string, string>
}

type AllPrefs = Record<string, SelectorPrefs>

function readAll(): AllPrefs {
  if (typeof window === "undefined") return {}
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    return raw ? (JSON.parse(raw) as AllPrefs) : {}
  } catch {
    return {}
  }
}

function writeAll(all: AllPrefs) {
  if (typeof window === "undefined") return
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(all))
  } catch {
    /* ignore */
  }
}

/**
 * Built-in agent types that took over a custom agent, mapped to the custom
 * agent's id. The database migration that retired it
 * (`m20261015_000001_kiro_builtin_agent`) cannot reach this device-local
 * store, so until the built-in has picks of its own it starts from the custom
 * agent's: both ran the same `kiro-cli acp`, so its saved agent (the mode) is
 * one the built-in offers too.
 */
const RETIRED_CUSTOM_AGENTS = new Map([["kiro", "custom:kiro-cli"]])

function prefsOf(all: AllPrefs, agentType: string): SelectorPrefs | undefined {
  const own = all[agentType]
  if (own) return own
  const retired = RETIRED_CUSTOM_AGENTS.get(agentType)
  return retired ? all[retired] : undefined
}

function updatePrefs(
  agentType: string,
  fn: (prefs: SelectorPrefs) => SelectorPrefs
) {
  const all = readAll()
  const existing = prefsOf(all, agentType)
  // Re-project onto the current schema so legacy fields (`modesHash` /
  // `configHash` from before the backend took ownership of preference
  // application) don't survive across writes. Without this an upgrade
  // user's first save would re-persist the stale hash bytes forever.
  const normalized: SelectorPrefs = {
    modeId: existing?.modeId,
    configValues: existing?.configValues,
  }
  all[agentType] = fn(normalized)
  writeAll(all)
}

/**
 * cursor-agent's model-parameter vocabulary, as it appeared inside the
 * stringified variants its old picker used.
 *
 * The match below keys on these NAMES, not merely on a `key=value` shape,
 * because healing runs for every agent (see [`healLegacyValues`]) and some
 * agents accept arbitrary model ids: OpenCode builds its selector values as
 * `<provider>/<modelId>` straight from the user's own config, so
 * `mygw/llama[quant=q4]` is a perfectly legitimate id that a shape-only match
 * would truncate on every reconnect.
 */
const CURSOR_VARIANT_KEYS = new Set(["thinking", "context", "effort", "fast"])

/**
 * Heal a `model` preference saved before codeg opted into cursor-agent's
 * parameterized model picker.
 *
 * That older surface identified a model by a stringified variant —
 * `claude-opus-5[thinking=true,context=300k,effort=high,fast=false]` — and the
 * agent now rejects anything but the bare base id, so the saved value would
 * fail to apply on every connect (logged and skipped, i.e. the user silently
 * keeps landing on whatever model Cursor felt like). The base is the prefix
 * before the bracket, which is exactly what the new surface wants; the
 * parameters inside it are re-offered as their own selectors.
 *
 * Matched on the VALUE rather than on the agent id. Scoping this to
 * `agentType === "cursor"` would strand every CUSTOM agent that wraps the same
 * `cursor-agent … acp` binary: the capability gate that turns the new picker on
 * keys on the resolved launch recipe, not on the built-in identity, so those
 * agents get the new surface and carry the very same stale preference under a
 * user-chosen id this module cannot enumerate. Running for everyone is only
 * safe because the match demands cursor's own parameter names — see
 * [`CURSOR_VARIANT_KEYS`].
 */
function healLegacyValues(
  values: Record<string, string>
): Record<string, string> {
  const model = values.model
  if (typeof model !== "string" || !model.endsWith("]")) return values
  // `<= 0` also rejects a leading bracket, which would heal to an empty model.
  const open = model.lastIndexOf("[")
  if (open <= 0) return values
  // Every cursor id is a flat slug — `composer-2.5`, `claude-opus-5-thinking-
  // max-fast`. A namespaced id belongs to somebody else (OpenCode's values are
  // `<provider>/<modelId>`, and the model half comes from the user's own
  // config, so it may legitimately end in anything at all).
  if (model.slice(0, open).includes("/")) return values
  const isVariantSuffix = model
    .slice(open + 1, -1)
    .split(",")
    .every((param) => {
      const eq = param.indexOf("=")
      return eq > 0 && CURSOR_VARIANT_KEYS.has(param.slice(0, eq))
    })
  if (!isVariantSuffix) return values
  return { ...values, model: model.slice(0, open) }
}

// ── Read ──

/** Read saved mode id for an agent (no validation, just the raw value). */
export function getSavedModeId(agentType: string): string | null {
  return getSavedPrefsForConnect(agentType).modeId
}

/**
 * Read all saved preferences for an agent. Returned shape mirrors what
 * the backend `acp_connect` command accepts (`preferred_mode_id` +
 * `preferred_config_values`). Null/empty fields are normalized so the
 * call site can pass the result through unchanged.
 *
 * The backend applies these on the freshly-attached session before any
 * `session_modes` / `session_config_options` event is emitted, so the
 * frontend never needs to "intercept event and overwrite, then sync back".
 */
export function getSavedPrefsForConnect(
  agentType: string,
  /** Either the surface key (to lay a one-off {@link setConnectSelection} over
   *  the saved default) or whether a named account falls back to its family
   *  default (defaults to `true`). */
  contextKeyOrFallback: string | boolean = true,
  fallbackToFamily = true
): {
  modeId: string | null
  configValues: Record<string, string> | null
} {
  const contextKey =
    typeof contextKeyOrFallback === "string" ? contextKeyOrFallback : undefined
  const useFamilyFallback =
    typeof contextKeyOrFallback === "boolean"
      ? contextKeyOrFallback
      : fallbackToFamily
  const all = readAll()
  const family = agentType.split(":account:")[0]
  const local = prefsOf(all, agentType)
  const defaults = useFamilyFallback ? prefsOf(all, family) : undefined
  const prefs =
    local || defaults
      ? {
          modeId: local?.modeId ?? defaults?.modeId,
          configValues: { ...defaults?.configValues, ...local?.configValues },
        }
      : undefined
  const saved =
    prefs?.configValues && Object.keys(prefs.configValues).length > 0
      ? healLegacyValues(prefs.configValues)
      : null
  const own = contextKey != null ? connectSelections.get(contextKey) : null
  const configValues =
    own && (own.agentType === agentType || own.agentType === family)
      ? { ...saved, ...own.configValues }
      : saved
  return {
    modeId: prefs?.modeId ?? null,
    configValues,
  }
}

// ── One-off connect selections (memory only) ──

/**
 * Config selections a surface's FIRST connect starts from instead of the saved
 * default, keyed by its connection key — never persisted, and never written to
 * the default. The selection bubble's ask composer picks the new
 * conversation's model and options before any connection exists; registering
 * them here lets `acp_connect` apply them on the session it creates, the same
 * atomic way it applies the default (no "default first, then switch" flicker,
 * no set racing the first send).
 *
 * Laid over the default rather than replacing it: an option the pick leaves
 * out still starts from the saved value. Ignored for any other agent than the
 * one it was picked for, and harmless after the conversation exists — the
 * backend replays the row's own stored selection over it from then on.
 */
const connectSelections = new Map<
  string,
  { agentType: string; configValues: Record<string, string> }
>()

export function setConnectSelection(
  contextKey: string,
  agentType: string,
  configValues: Record<string, string>
) {
  if (Object.keys(configValues).length === 0) {
    connectSelections.delete(contextKey)
    return
  }
  connectSelections.set(contextKey, { agentType, configValues })
}

export function clearConnectSelection(contextKey: string) {
  connectSelections.delete(contextKey)
}

/** Keep the current chat's choices when the target has no explicit choice. */
export function accountSwitchPreferences(
  target: ReturnType<typeof getSavedPrefsForConnect>,
  current: ReturnType<typeof getSavedPrefsForConnect>
): ReturnType<typeof getSavedPrefsForConnect> {
  const configValues = { ...current.configValues, ...target.configValues }
  return {
    modeId: target.modeId ?? current.modeId,
    configValues: Object.keys(configValues).length ? configValues : null,
  }
}

// ── Save (user actions only) ──

/** Persist the choices accepted by an explicit account switch as one update. */
export function savePrefsForConnect(
  agentType: string,
  prefs: ReturnType<typeof getSavedPrefsForConnect>
) {
  updatePrefs(agentType, () => ({
    modeId: prefs.modeId ?? undefined,
    configValues: prefs.configValues ?? undefined,
  }))
}

export function saveModePreference(
  agentType: string,
  modes: SessionModeStateInfo
) {
  updatePrefs(agentType, (prefs) => ({
    ...prefs,
    modeId: modes.current_mode_id,
  }))
}

export function saveConfigPreference(
  agentType: string,
  configId: string,
  valueId: string
) {
  updatePrefs(agentType, (prefs) => ({
    ...prefs,
    configValues: { ...prefs.configValues, [configId]: valueId },
  }))
}
