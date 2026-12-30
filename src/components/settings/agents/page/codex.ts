// Codex helpers: config.toml and auth.json reading and patching.

import { parse as parseTomlDocument } from "smol-toml"
import type { AcpAgentInfo, CodexModelConfig } from "@/lib/types"

import { parseConfigJsonText } from "./config-json"
import {
  parseTomlStringAssignment,
  parseTomlNamedBooleanAssignment,
  parseTomlBooleanAssignment,
  isTomlSectionHeader,
  tomlSectionHeaderName,
  tomlLinesInsideMultilineString,
  readTomlRootInteger,
  updateTomlRootStringKey,
  updateTomlRootPlainKey,
  findTomlSectionRange,
  findTomlKeyInRange,
  upsertTomlSectionBooleanKey,
} from "./toml-text"
import type { EnvPatch } from "./use-agents"

interface CodexTomlImportantValues {
  model: string
  modelProvider: string
  providerBaseUrls: Record<string, string>
  providerSupportsWebsockets: Record<string, boolean>
  featureDefaultModeRequestUserInput: boolean
  suppressUnstableFeaturesWarning: boolean
}

interface CodexImportantValues {
  model: string
  apiBaseUrl: string
  modelProvider: string
  supportsWebsockets: boolean
  defaultModeRequestUserInput: boolean
  suppressUnstableFeaturesWarning: boolean
}

const CODEX_DEFAULT_MODEL_PROVIDER = "codeg"

/** Whether codeg publishes a catalog for this list, and so owns
 *  `model_catalog_json` and root `model` in config.toml. */
export function codexListIsManaged(list: CodexModelConfig): boolean {
  return (
    list.customs.length > 0 ||
    (list.excludedOfficials?.length ?? 0) > 0 ||
    !!list.catalog
  )
}

/**
 * Provider ids codex builds in (codex 0.165.0, `built_in_model_providers` in
 * the `model-provider-info` crate); `openai` is the one an Official
 * Subscription (ChatGPT login) session runs on. A `[model_providers.<id>]`
 * table for one of them does not change it: `merge_configured_model_providers`
 * keeps the built-in entry, except that the two Bedrock ids and `gcp` (Google
 * Cloud Vertex AI, new in 0.165) accept a few fields — and reject the whole
 * config if any other field, `supports_websockets` included, is set.
 */
const CODEX_BUILT_IN_PROVIDER_IDS: ReadonlySet<string> = new Set([
  "openai",
  "amazon-bedrock",
  "amazon-bedrock-runtime",
  "gcp",
  "ollama",
  "lmstudio",
])

/** What Codex runs on with its own settings. */
interface CodexRoute {
  /** The provider config.toml describes; `null`: one Codex brings itself. */
  provider: string | null
  /** It is used with a key (or needs none), not with a ChatGPT sign-in. */
  byKey: boolean
}

/**
 * Worked out in Codex's order: a provider of config.toml brings its own key,
 * or asks for what auth.json has; Codex's own providers use auth.json.
 *
 * The WebSocket switch needs a provider of config.toml. Since codex 0.116.0
 * the transport is decided by the active provider's `supports_websockets`
 * alone, and only a `[model_providers.<id>]` table of the user's is asked for
 * it: the built-in OpenAI provider already declares it and can't be changed.
 */
export function codexRouteOf(
  configTomlText: string,
  authJsonText: string
): CodexRoute {
  const id = extractCodexTomlImportantValues(configTomlText).modelProvider
  const read = readCodexProviderTable(configTomlText, id)
  const table = read.status === "ok" ? read.table : null
  if (!table || CODEX_BUILT_IN_PROVIDER_IDS.has(id.trim())) {
    return { provider: null, byKey: keyInAuthJson(authJsonText) }
  }
  return {
    provider: id.trim(),
    byKey:
      bringsItsKey(table) ||
      table.requires_openai_auth !== true ||
      keyInAuthJson(authJsonText),
  }
}

/** Whether auth.json has a key, and Codex uses it rather than the ChatGPT
 *  account there. */
function keyInAuthJson(authJsonText: string): boolean {
  const auth = parseConfigJsonText(authJsonText).config
  return (
    auth.auth_mode !== "chatgpt" &&
    auth.OPENAI_API_KEY !== undefined &&
    auth.OPENAI_API_KEY !== null
  )
}

/** The provider says itself where its key comes from. */
function bringsItsKey(table: Record<string, unknown>): boolean {
  return ["env_key", "experimental_bearer_token", "auth"].some(
    (key) => table[key] !== undefined && table[key] !== ""
  )
}

/**
 * `[features]` flag that lets codex call its `request_user_input` tool in the
 * DEFAULT collaboration mode.
 *
 * Upstream, `ModeKind::allows_request_user_input()` is true for `Plan` only
 * (codex-rs/protocol/src/config_types.rs), and
 * `request_user_input_available_modes()` widens it to `Default` exactly when
 * this feature is on (codex-rs/tools/src/tool_config.rs). Without it a
 * default-mode turn that reaches for the tool is refused with
 * "request_user_input is unavailable in Default mode" — i.e. codeg's question
 * cards only ever appear in Plan mode (openai/codex#24750).
 *
 * Stage is `UnderDevelopment` and `default_enabled` is false
 * (codex-rs/features/src/lib.rs), so it has no `/experimental` menu entry and
 * config.toml is the only way to turn it on. Verified against codex-cli 0.147.0
 * with `codex features list`: absent ⇒ false, `= true` ⇒ true. Unknown keys under
 * `[features]` are ignored rather than rejected (also verified), so writing it
 * is safe on a codex build that predates the flag.
 */
const CODEX_DEFAULT_MODE_REQUEST_USER_INPUT_KEY =
  "default_mode_request_user_input"

/**
 * Root-table boolean that silences the "Under-development features enabled:
 * …" warning codex prints on every connect while any `UnderDevelopment`
 * feature (e.g. {@link CODEX_DEFAULT_MODE_REQUEST_USER_INPUT_KEY}) is on. The
 * warning text itself names this key; it is a top-level `ConfigToml` field in
 * codex-cli 0.170.0 (checked against the binary). Default is false, so "off"
 * removes the key rather than writing `= false`.
 */
const CODEX_SUPPRESS_UNSTABLE_FEATURES_WARNING_KEY =
  "suppress_unstable_features_warning"

/**
 * Header codex reads to decide whether a provider authenticates through the
 * "actor authorization" path. Mirrors `OPENAI_ACTOR_AUTHORIZATION_HEADER` in
 * codex's `model-provider-info` crate.
 */
const CODEX_ACTOR_AUTHORIZATION_HEADER = "x-openai-actor-authorization"

function extractCodexTomlImportantValues(
  configTomlText: string
): CodexTomlImportantValues {
  const providerBaseUrls: Record<string, string> = {}
  const providerSupportsWebsockets: Record<string, boolean> = {}
  let model = ""
  let modelProvider = ""
  let featureDefaultModeRequestUserInput = false
  let suppressUnstableFeaturesWarning = false
  let currentProviderSection: string | null = null
  let inFeaturesSection = false
  // Still above the first section header, i.e. in the implicit root table —
  // the only place a dotted `features.x` key actually means `[features].x`.
  let inRootTable = true

  const lines = configTomlText.split(/\r?\n/)
  const inString = tomlLinesInsideMultilineString(lines)
  for (const [index, rawLine] of lines.entries()) {
    const line = rawLine.trim()
    if (!line || line.startsWith("#") || inString[index]) continue

    // Section tracking goes through the same header predicate the writer uses,
    // so the two never disagree about where a table begins. A header carrying
    // a trailing comment (`[features] # flags`) is a header.
    const headerName = tomlSectionHeaderName(rawLine)
    if (isTomlSectionHeader(rawLine)) {
      inRootTable = false
      const providerName = headerName?.match(
        /^model_providers\.([A-Za-z0-9_-]+)$/
      )?.[1]
      if (providerName) {
        currentProviderSection = providerName
        inFeaturesSection = false
      } else {
        currentProviderSection = null
        inFeaturesSection = headerName === "features"
      }
      continue
    }

    const assignment = parseTomlStringAssignment(rawLine)
    // Root table only: the same key inside `[profiles.<name>]` applies to that
    // profile alone, and the WebSocket switch writes back what is read here.
    if (inRootTable && assignment?.key === "model") {
      model = assignment.value
      continue
    }
    if (inRootTable && assignment?.key === "model_provider") {
      modelProvider = assignment.value
      continue
    }

    // Root table only — the writer only ever edits the root spelling, and
    // the same key under `[profiles.<name>]` applies to that profile alone.
    if (inRootTable) {
      const suppress = parseTomlNamedBooleanAssignment(
        rawLine,
        CODEX_SUPPRESS_UNSTABLE_FEATURES_WARNING_KEY
      )
      if (suppress !== null) {
        suppressUnstableFeaturesWarning = suppress
        continue
      }
    }

    const boolAssignment = parseTomlBooleanAssignment(rawLine)
    if (boolAssignment) {
      if (
        currentProviderSection &&
        boolAssignment.key === "supports_websockets"
      ) {
        providerSupportsWebsockets[currentProviderSection] =
          boolAssignment.value
        continue
      }
      if (
        inFeaturesSection &&
        boolAssignment.key === CODEX_DEFAULT_MODE_REQUEST_USER_INPUT_KEY
      ) {
        featureDefaultModeRequestUserInput = boolAssignment.value
        continue
      }
      const dottedProviderWebsocketMatch = boolAssignment.key.match(
        /^model_providers\.([A-Za-z0-9_-]+)\.supports_websockets$/
      )
      if (dottedProviderWebsocketMatch && dottedProviderWebsocketMatch[1]) {
        providerSupportsWebsockets[dottedProviderWebsocketMatch[1]] =
          boolAssignment.value
        continue
      }
      // The dotted `features.*` spelling is ROOT-scoped on purpose. Inside
      // `[model_providers.codeg]` the same text means
      // `model_providers.codeg.features.…` — a key codex ignores — and the
      // writer only ever touches the root spelling. Reading a nested one would
      // show a value no save could clear.
      if (
        inRootTable &&
        boolAssignment.key ===
          `features.${CODEX_DEFAULT_MODE_REQUEST_USER_INPUT_KEY}`
      ) {
        featureDefaultModeRequestUserInput = boolAssignment.value
        continue
      }
    }

    if (!assignment) continue

    if (
      currentProviderSection &&
      assignment.key === "base_url" &&
      assignment.value
    ) {
      providerBaseUrls[currentProviderSection] = assignment.value
      continue
    }
    const dottedMatch = assignment.key.match(
      /^model_providers\.([A-Za-z0-9_-]+)\.base_url$/
    )
    if (dottedMatch && assignment.value) {
      providerBaseUrls[dottedMatch[1]] = assignment.value
    }
  }
  return {
    model,
    modelProvider,
    providerBaseUrls,
    providerSupportsWebsockets,
    featureDefaultModeRequestUserInput,
    suppressUnstableFeaturesWarning,
  }
}

/** What the switches read from config.toml. It agrees with
 *  {@link patchCodexConfigTomlText} on every key, so a switch keeps the side
 *  it was put on. */
export function extractCodexImportantValues(
  configTomlText: string
): CodexImportantValues {
  const toml = extractCodexTomlImportantValues(configTomlText)
  const hasExplicitProvider = Boolean(toml.modelProvider.trim())
  const activeProvider = hasExplicitProvider
    ? toml.modelProvider.trim()
    : CODEX_DEFAULT_MODEL_PROVIDER
  const providerBaseUrl = hasExplicitProvider
    ? (toml.providerBaseUrls[activeProvider] ?? "")
    : (toml.providerBaseUrls[CODEX_DEFAULT_MODEL_PROVIDER] ??
      toml.providerBaseUrls.openai ??
      "")
  // The provider key alone, exactly as codex resolves it (`serde(default)`
  // false). A leftover `[features].responses_websockets_v2` is NOT a
  // fallback: that flag has been a no-op since codex 0.116.0, so reading it
  // here would show the switch on while codex talks HTTPS.
  const providerSupportsWebsockets =
    toml.providerSupportsWebsockets[activeProvider] ?? false
  return {
    model: toml.model,
    apiBaseUrl: providerBaseUrl,
    modelProvider: activeProvider,
    supportsWebsockets: providerSupportsWebsockets,
    defaultModeRequestUserInput: toml.featureDefaultModeRequestUserInput,
    suppressUnstableFeaturesWarning: toml.suppressUnstableFeaturesWarning,
  }
}

/**
 * Line range of `[model_providers.<provider>]`, found with the same header
 * predicates every other table scan in this file uses — so a header carrying
 * a trailing comment is still a header, and a header-shaped line inside a
 * multi-line string is not one. The exact-match regexes the provider writers
 * used before missed a commented provider header
 * (`[model_providers.codeg] # gateway`), so the writer appended a second
 * `[model_providers.codeg]` — a TOML redefinition the backend refuses to save
 * — and missed a commented NEXT header (`[features] # flags`) as the end, so
 * the key landed in that other table.
 */
function findCodexProviderSectionRange(
  lines: string[],
  provider: string
): { start: number; end: number } | null {
  return findTomlSectionRange(lines, `model_providers.${provider}`)
}

function patchCodexProviderField(
  configTomlText: string,
  provider: string,
  key: string,
  lineText: string
): string {
  const trimmedProvider = provider.trim()
  if (!trimmedProvider) return configTomlText.trim()

  const lines = configTomlText.split(/\r?\n/)
  const section = findCodexProviderSectionRange(lines, trimmedProvider)

  if (section) {
    const { start: sectionStart, end: sectionEnd } = section
    const fieldIndex = findTomlKeyInRange(
      lines,
      sectionStart + 1,
      sectionEnd,
      key
    )
    if (fieldIndex >= 0) {
      lines[fieldIndex] = lineText
    } else {
      let insertAt = sectionEnd
      while (insertAt > sectionStart + 1 && lines[insertAt - 1].trim() === "") {
        insertAt -= 1
      }
      lines.splice(insertAt, 0, lineText)
    }
    return lines.join("\n").trim()
  }

  const appended = configTomlText.trimEnd()
  const sectionText = `[model_providers.${trimmedProvider}]\n${lineText}`
  if (!appended) return sectionText
  return `${appended}\n\n${sectionText}`.trim()
}

/** Drop `key` from `[model_providers.<provider>]`; a no-op when either the
 * table or the key is absent. */
function removeCodexProviderField(
  configTomlText: string,
  provider: string,
  key: string
): string {
  const trimmedProvider = provider.trim()
  if (!trimmedProvider) return configTomlText.trim()
  const lines = configTomlText.split(/\r?\n/)
  const section = findCodexProviderSectionRange(lines, trimmedProvider)
  if (!section) return configTomlText.trim()
  const index = findTomlKeyInRange(lines, section.start + 1, section.end, key)
  if (index >= 0) lines.splice(index, 1)
  return lines.join("\n").trim()
}

/**
 * Result of reading `[model_providers.<provider>]` out of a config.toml draft.
 * "table absent" and "document unparsable" are deliberately distinct: an absent
 * table is a brand-new provider we should seed, a document we cannot parse is
 * one we must not touch.
 */
type CodexProviderTableRead =
  | { status: "ok"; table: Record<string, unknown> | null }
  | { status: "unparsable" }

/**
 * Read-only view of one provider table. Every *write* in this file stays
 * text-based so user comments and key order survive; only the "is this field
 * already declared?" question goes through a real parser, because answering it
 * from text needs full TOML semantics — quoted keys containing dots, escape
 * decoding, dotted keys and inline tables — that a line scanner cannot supply.
 */
function readCodexProviderTable(
  configTomlText: string,
  provider: string
): CodexProviderTableRead {
  const name = provider.trim()
  if (!name) return { status: "unparsable" }
  let parsed: unknown
  try {
    parsed = parseTomlDocument(configTomlText)
  } catch {
    return { status: "unparsable" }
  }
  if (!parsed || typeof parsed !== "object") return { status: "unparsable" }
  const providers = (parsed as Record<string, unknown>).model_providers
  if (!providers || typeof providers !== "object" || Array.isArray(providers)) {
    return { status: "ok", table: null }
  }
  const table = (providers as Record<string, unknown>)[name]
  if (!table || typeof table !== "object" || Array.isArray(table)) {
    return { status: "ok", table: null }
  }
  return { status: "ok", table: table as Record<string, unknown> }
}

/**
 * Mirrors the header half of codex's
 * `ModelProviderInfo::uses_openai_actor_authorization`. The ASCII-only fold
 * matches its `eq_ignore_ascii_case`.
 */
function codexProviderUsesActorAuthorization(
  table: Record<string, unknown> | null
): boolean {
  const headers = table?.http_headers
  if (!headers || typeof headers !== "object" || Array.isArray(headers)) {
    return false
  }
  return Object.entries(headers as Record<string, unknown>).some(
    ([name, value]) =>
      name.replace(/[A-Z]/g, (char) => char.toLowerCase()) ===
        CODEX_ACTOR_AUTHORIZATION_HEADER &&
      typeof value === "string" &&
      value.trim() !== ""
  )
}

function ensureCodexProviderDefaults(
  configTomlText: string,
  provider: string
): string {
  if (provider.trim() !== CODEX_DEFAULT_MODEL_PROVIDER) {
    return configTomlText
  }
  let next = configTomlText
  const current = extractCodexTomlImportantValues(next)
  const codegBaseUrl =
    current.providerBaseUrls[CODEX_DEFAULT_MODEL_PROVIDER] ?? ""
  next = patchCodexProviderField(
    next,
    CODEX_DEFAULT_MODEL_PROVIDER,
    "base_url",
    `base_url = ${JSON.stringify(codegBaseUrl)}`
  )
  next = patchCodexProviderField(
    next,
    CODEX_DEFAULT_MODEL_PROVIDER,
    "name",
    'name = "codeg"'
  )
  next = patchCodexProviderField(
    next,
    CODEX_DEFAULT_MODEL_PROVIDER,
    "wire_api",
    'wire_api = "responses"'
  )
  // `requires_openai_auth` is the one managed field a user legitimately owns:
  // codex defaults it to false, and its `uses_openai_actor_authorization()`
  // requires `!requires_openai_auth`, so forcing true silently disables the
  // actor-authorization path. Supply codeg's default only when the provider
  // does not already declare it — true is right for a provider *we* created
  // whose key is in auth.json, never for one the user configured or one that
  // brings its key: codex would ask for a ChatGPT sign-in first.
  // Read the original text: the three patches above never touch
  // `requires_openai_auth` or `http_headers`, and the original is what the
  // user actually authored.
  const read = readCodexProviderTable(
    configTomlText,
    CODEX_DEFAULT_MODEL_PROVIDER
  )
  const providerTable = read.status === "ok" ? read.table : null
  const alreadyDeclared =
    read.status !== "ok" ||
    (providerTable !== null &&
      Object.prototype.hasOwnProperty.call(
        providerTable,
        "requires_openai_auth"
      ))
  if (
    !alreadyDeclared &&
    !(providerTable && bringsItsKey(providerTable)) &&
    !codexProviderUsesActorAuthorization(providerTable)
  ) {
    next = patchCodexProviderField(
      next,
      CODEX_DEFAULT_MODEL_PROVIDER,
      "requires_openai_auth",
      "requires_openai_auth = true"
    )
  }
  return next
}

/**
 * Applies the Codex switches to config.toml. Touches only the keys a patch
 * names, plus the provider defaults `ensureCodexProviderDefaults` supplies.
 */
export function patchCodexConfigTomlText(
  configTomlText: string,
  patch: {
    modelProvider?: string
    supportsWebsockets?: boolean
    defaultModeRequestUserInput?: boolean
  }
): string {
  let nextTomlText = configTomlText
  if (typeof patch.modelProvider === "string") {
    const modelProvider = patch.modelProvider.trim()
    if (modelProvider) {
      nextTomlText = updateTomlRootStringKey(
        nextTomlText,
        "model_provider",
        modelProvider
      )
      nextTomlText = ensureCodexProviderDefaults(nextTomlText, modelProvider)
    }
  }
  if (typeof patch.supportsWebsockets === "boolean") {
    const tomlValues = extractCodexTomlImportantValues(nextTomlText)
    const modelProvider =
      patch.modelProvider?.trim() ||
      tomlValues.modelProvider.trim() ||
      CODEX_DEFAULT_MODEL_PROVIDER
    if (!tomlValues.modelProvider.trim()) {
      nextTomlText = updateTomlRootStringKey(
        nextTomlText,
        "model_provider",
        modelProvider
      )
    }
    // The provider key is the whole switch: codex 0.116.0 retired the
    // `responses_websockets*` feature flags, and a provider's
    // `supports_websockets` defaults to false. So "off" removes the key —
    // the same contract as the other switches — rather than writing `= false`.
    nextTomlText = patch.supportsWebsockets
      ? patchCodexProviderField(
          nextTomlText,
          modelProvider,
          "supports_websockets",
          "supports_websockets = true"
        )
      : removeCodexProviderField(
          nextTomlText,
          modelProvider,
          "supports_websockets"
        )
    nextTomlText = ensureCodexProviderDefaults(nextTomlText, modelProvider)
  }
  if (typeof patch.defaultModeRequestUserInput === "boolean") {
    // Upstream default is false, so "off" removes the key instead of writing
    // `= false`, which keeps config.toml free of a flag the user never opted
    // into.
    nextTomlText = upsertTomlSectionBooleanKey(
      nextTomlText,
      "features",
      CODEX_DEFAULT_MODE_REQUEST_USER_INPUT_KEY,
      patch.defaultModeRequestUserInput ? true : null
    )
  }
  const trimmed = nextTomlText.trim()
  return trimmed ? `${trimmed}\n` : ""
}

/**
 * Turn the root `suppress_unstable_features_warning` key on (`= true`) or off
 * (removed — upstream default is false).
 *
 * Deliberately NOT a {@link patchCodexConfigTomlText} option: that one trims
 * the text. A cosmetic switch must leave every other line exactly as the user
 * wrote it, down to whitespace and line endings.
 */
export function patchCodexSuppressUnstableFeaturesWarning(
  configTomlText: string,
  enabled: boolean
): string {
  return updateTomlRootPlainKey(
    configTomlText,
    CODEX_SUPPRESS_UNSTABLE_FEATURES_WARNING_KEY,
    enabled ? true : null
  )
}

/** What the "1M context" switch writes. */
export const CODEX_LARGE_CONTEXT_WINDOW = 1_000_000

/** How long a conversation may get, in tokens; `null`: config.toml doesn't
 *  say. */
export interface CodexContextLimits {
  /** Stands in for every model's own window, up to the most the model takes. */
  contextWindow: number | null
  /** Codex compacts here, and at 90 % of the window at the latest. */
  autoCompactAt: number | null
}

const CODEX_CONTEXT_LIMIT_KEYS = {
  contextWindow: "model_context_window",
  autoCompactAt: "model_auto_compact_token_limit",
} as const satisfies Record<keyof CodexContextLimits, string>

export function codexContextLimitsOf(
  configTomlText: string
): CodexContextLimits {
  const read = (limit: keyof CodexContextLimits) =>
    readTomlRootInteger(configTomlText, CODEX_CONTEXT_LIMIT_KEYS[limit])
  return {
    contextWindow: read("contextWindow"),
    autoCompactAt: read("autoCompactAt"),
  }
}

/** Sets one of them; `null` takes it out, for Codex's own default. Every other
 *  line stays as the user wrote it. */
export function setCodexContextLimit(
  configTomlText: string,
  limit: keyof CodexContextLimits,
  tokens: number | null
): string {
  return updateTomlRootPlainKey(
    configTomlText,
    CODEX_CONTEXT_LIMIT_KEYS[limit],
    tokens
  )
}

/** A number of tokens as typed, `800,000` and `800_000` too: empty is `null`
 *  (not set), anything that is no whole number above zero `undefined`. */
export function parseCodexTokens(text: string): number | null | undefined {
  if (!text.trim()) return null
  const digits = text.replace(/[\s,_]/g, "")
  if (!/^\d+$/.test(digits)) return undefined
  const tokens = Number(digits)
  return tokens > 0 && Number.isSafeInteger(tokens) ? tokens : undefined
}

/** Codeg's own switch for asking Codex, after a turn, what the user may say
 *  next (`SUGGESTIONS_VAR` in the driver): off only by a literal `false`. */
const PROMPT_SUGGESTIONS = "CODEX_ACP_PROMPT_SUGGESTIONS"
const OFF = "false"

export function codexPromptSuggestions({
  env,
}: Pick<AcpAgentInfo, "env">): boolean {
  return env[PROMPT_SUGGESTIONS]?.trim().toLowerCase() !== OFF
}

export function codexPromptSuggestionsChange(on: boolean): EnvPatch {
  return { [PROMPT_SUGGESTIONS]: on ? null : OFF }
}
