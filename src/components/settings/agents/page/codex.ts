// Codex helpers: config.toml and auth.json reading and patching.

import { parse as parseTomlDocument } from "smol-toml"
import type { CodexModelConfig } from "@/lib/types"
import { toErrorMessage } from "@/lib/app-error"

import { acpText } from "./common"
import { pickFirstString } from "./config-json"
import {
  parseTomlStringAssignment,
  parseTomlAssignmentKey,
  parseTomlNamedBooleanAssignment,
  parseTomlBooleanAssignment,
  isTomlSectionHeader,
  tomlSectionHeaderName,
  tomlLinesInsideMultilineString,
  updateTomlRootStringKey,
  updateTomlRootBooleanKey,
  findTomlSectionRange,
  findTomlKeyInRange,
  upsertTomlSectionBooleanKey,
} from "./toml-text"

interface CodexTomlImportantValues {
  model: string
  modelProvider: string
  providerNames: string[]
  providerBaseUrls: Record<string, string>
  providerSupportsWebsockets: Record<string, boolean>
  featureDefaultModeRequestUserInput: boolean
  suppressUnstableFeaturesWarning: boolean
}

interface CodexImportantValues {
  apiBaseUrl: string
  apiKey: string | null
  model: string
  modelProvider: string
  providerOptions: string[]
  supportsWebsockets: boolean
  defaultModeRequestUserInput: boolean
  suppressUnstableFeaturesWarning: boolean
}

export const CODEX_DEFAULT_MODEL_PROVIDER = "codeg"

/** `text` with root `model` as `baseline` has it; untouched when the two
 *  already agree, so formatting and comments stay. */
export function withRootModelOf(text: string, baseline: string): string {
  const loaded = extractCodexTomlImportantValues(baseline).model
  return extractCodexTomlImportantValues(text).model === loaded
    ? text
    : updateTomlRootStringKey(text, "model", loaded)
}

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

/**
 * Whether the panel's WebSocket switch means anything for this auth mode and
 * active provider.
 *
 * Since codex 0.116.0 the Responses-over-WebSocket transport is decided by the
 * active provider's `supports_websockets` alone (the `responses_websockets*`
 * feature flags are `Stage::Removed` no-ops). The switch writes that key onto
 * `[model_providers.<active>]`, which only a configured provider reads.
 *
 * Official Subscription runs on the built-in OpenAI provider, which already
 * declares `supports_websockets: true` and cannot be overridden. Worse, the
 * write path pins `model_provider` before it writes, so the switch used to
 * move a subscription onto a `[model_providers.codeg]` with an empty
 * `base_url` — after which every turn failed with "builder error". A
 * hand-written `model_provider` naming another built-in provider is the same
 * dead end (see {@link CODEX_BUILT_IN_PROVIDER_IDS}).
 */
export function codexWebsocketSwitchApplies(
  authMode: CodexAuthMode,
  activeProvider: string
): boolean {
  return (
    authMode !== "chatgpt_subscription" &&
    !CODEX_BUILT_IN_PROVIDER_IDS.has(activeProvider.trim())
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

export const CODEX_AUTH_MODES = [
  "api_key",
  "chatgpt_subscription",
  "model_provider",
] as const
export type CodexAuthMode = (typeof CODEX_AUTH_MODES)[number]

function buildCodexProviderOptions(
  activeProvider: string,
  providerNames: string[]
): string[] {
  const result: string[] = []
  const seen = new Set<string>()
  for (const raw of [
    activeProvider,
    ...providerNames,
    CODEX_DEFAULT_MODEL_PROVIDER,
  ]) {
    const provider = raw.trim()
    if (!provider || seen.has(provider)) continue
    seen.add(provider)
    result.push(provider)
  }
  return result
}

function extractCodexTomlImportantValues(
  configTomlText: string
): CodexTomlImportantValues {
  const providerBaseUrls: Record<string, string> = {}
  const providerSupportsWebsockets: Record<string, boolean> = {}
  const providerNames = new Set<string>()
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
        providerNames.add(providerName)
      } else {
        currentProviderSection = null
        inFeaturesSection = headerName === "features"
      }
      continue
    }

    const assignment = parseTomlStringAssignment(rawLine)
    // Root table only, which is where the writers put these two. The same keys
    // inside `[profiles.<name>]` apply to that profile alone, yet a later
    // profile used to override the root value here. Every patch writes the
    // model it reads back to the root, and the WebSocket switch and the API
    // URL field write back the provider, so one edit copied the profile's
    // values over the user's root keys.
    if (assignment && inRootTable) {
      if (assignment.key === "model") {
        model = assignment.value
        continue
      }
      if (assignment.key === "model_provider") {
        modelProvider = assignment.value
        continue
      }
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
        providerNames.add(currentProviderSection.trim())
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
        const providerName = dottedProviderWebsocketMatch[1].trim()
        providerNames.add(providerName)
        providerSupportsWebsockets[providerName] = boolAssignment.value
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

    const rawAssignmentKey = parseTomlAssignmentKey(rawLine)
    const dottedProviderMatch = rawAssignmentKey?.match(
      /^model_providers\.([A-Za-z0-9_-]+)\./
    )
    if (dottedProviderMatch && dottedProviderMatch[1]) {
      providerNames.add(dottedProviderMatch[1].trim())
    }
    if (
      currentProviderSection &&
      assignment.key === "base_url" &&
      assignment.value
    ) {
      providerBaseUrls[currentProviderSection] = assignment.value
      providerNames.add(currentProviderSection.trim())
      continue
    }
    const dottedMatch = assignment.key.match(
      /^model_providers\.([A-Za-z0-9_-]+)\.base_url$/
    )
    if (dottedMatch && assignment.value) {
      providerBaseUrls[dottedMatch[1]] = assignment.value
      providerNames.add(dottedMatch[1].trim())
    }
  }
  if (modelProvider.trim()) {
    providerNames.add(modelProvider.trim())
  }
  providerNames.add(CODEX_DEFAULT_MODEL_PROVIDER)
  for (const providerName of Object.keys(providerBaseUrls)) {
    if (providerName.trim()) {
      providerNames.add(providerName.trim())
    }
  }

  return {
    model,
    modelProvider,
    providerNames: Array.from(providerNames),
    providerBaseUrls,
    providerSupportsWebsockets,
    featureDefaultModeRequestUserInput,
    suppressUnstableFeaturesWarning,
  }
}

function parseCodexAuthJsonObject(authJsonText: string): {
  authObject: Record<string, unknown> | null
  error: string | null
} {
  const trimmed = authJsonText.trim()
  if (!trimmed) return { authObject: {}, error: null }
  try {
    const parsed = JSON.parse(trimmed) as unknown
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return {
        authObject: null,
        error: acpText(
          "errors.authMustBeObject",
          "auth.json must be a JSON object"
        ),
      }
    }
    return { authObject: parsed as Record<string, unknown>, error: null }
  } catch (err) {
    const message = toErrorMessage(err)
    return {
      authObject: null,
      error: acpText(
        "errors.authInvalid",
        "auth.json format error: {message}",
        {
          message,
        }
      ),
    }
  }
}

export function parseCodexAuthJsonText(authJsonText: string): string | null {
  return parseCodexAuthJsonObject(authJsonText).error
}

export function inferCodexAuthMode(authJsonText: string): CodexAuthMode {
  const { authObject } = parseCodexAuthJsonObject(authJsonText)
  if (authObject) {
    // 官网订阅：auth_mode 为 chatgpt，或没有 OPENAI_API_KEY，或值为 null
    if (
      authObject.auth_mode === "chatgpt" ||
      !("OPENAI_API_KEY" in authObject) ||
      authObject.OPENAI_API_KEY === null
    ) {
      return "chatgpt_subscription"
    }
  }
  return "api_key"
}

export function hasCodexChatgptTokens(authJsonText: string): boolean {
  const { authObject } = parseCodexAuthJsonObject(authJsonText)
  if (!authObject) return false
  const tokens = authObject.tokens as Record<string, unknown> | undefined
  if (tokens && typeof tokens === "object") {
    return (
      typeof tokens.access_token === "string" && tokens.access_token.length > 0
    )
  }
  return false
}

/** Exported so tests can assert the reader and
 * {@link patchCodexConfigTomlText} agree on every key — the two halves are what
 * make a toggle round-trip through config.toml instead of snapping back. */
export function extractCodexImportantValues(
  authJsonText: string,
  configTomlText: string
): CodexImportantValues {
  const parsedAuth = parseCodexAuthJsonObject(authJsonText)
  const authObject = parsedAuth.authObject ?? {}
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
    apiBaseUrl: providerBaseUrl,
    apiKey:
      parsedAuth.error === null
        ? (pickFirstString(authObject, [
            "OPENAI_API_KEY",
            "OPENAI_API_TOKEN",
            "API_KEY",
          ]) ?? "")
        : null,
    model: toml.model,
    modelProvider: activeProvider,
    providerOptions: buildCodexProviderOptions(
      activeProvider,
      toml.providerNames
    ),
    supportsWebsockets: providerSupportsWebsockets,
    defaultModeRequestUserInput: toml.featureDefaultModeRequestUserInput,
    suppressUnstableFeaturesWarning: toml.suppressUnstableFeaturesWarning,
  }
}

function patchCodexProviderBaseUrl(
  configTomlText: string,
  provider: string,
  apiBaseUrl: string
): string {
  const trimmedProvider = provider.trim()
  if (!trimmedProvider) return configTomlText.trim()

  const nextApiBaseUrl = apiBaseUrl.trim()
  const lines = configTomlText.split(/\r?\n/)
  const section = findCodexProviderSectionRange(lines, trimmedProvider)

  if (section) {
    const { start: sectionStart, end: sectionEnd } = section
    const baseUrlIndex = findTomlKeyInRange(
      lines,
      sectionStart + 1,
      sectionEnd,
      "base_url"
    )
    if (!nextApiBaseUrl) {
      if (baseUrlIndex >= 0) {
        lines.splice(baseUrlIndex, 1)
      }
      return lines.join("\n").trim()
    }

    const lineText = `base_url = ${JSON.stringify(nextApiBaseUrl)}`
    if (baseUrlIndex >= 0) {
      lines[baseUrlIndex] = lineText
    } else {
      lines.splice(sectionEnd, 0, lineText)
    }
    return lines.join("\n").trim()
  }

  if (!nextApiBaseUrl) return configTomlText.trim()

  const appended = configTomlText.trimEnd()
  const sectionText = `[model_providers.${trimmedProvider}]\nbase_url = ${JSON.stringify(nextApiBaseUrl)}`
  if (!appended) return sectionText
  return `${appended}\n\n${sectionText}`.trim()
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
  // (key in auth.json, no env_key), never for one the user configured.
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
  if (!alreadyDeclared && !codexProviderUsesActorAuthorization(providerTable)) {
    next = patchCodexProviderField(
      next,
      CODEX_DEFAULT_MODEL_PROVIDER,
      "requires_openai_auth",
      "requires_openai_auth = true"
    )
  }
  return next
}

export function patchCodexAuthJsonText(
  authJsonText: string,
  patch: { apiKey?: string; authMode?: "chatgpt" | null }
): {
  authJsonText: string
  recoveredFromInvalid: boolean
} {
  const parsed = parseCodexAuthJsonObject(authJsonText)
  const authObject =
    parsed.error === null && parsed.authObject ? { ...parsed.authObject } : {}
  if (typeof patch.apiKey === "string") {
    const apiKey = patch.apiKey.trim()
    if (apiKey) {
      authObject.OPENAI_API_KEY = apiKey
      delete authObject.API_KEY
    } else {
      delete authObject.OPENAI_API_KEY
      delete authObject.OPENAI_API_TOKEN
      delete authObject.API_KEY
    }
  }
  if ("authMode" in patch) {
    if (patch.authMode === "chatgpt") {
      authObject.auth_mode = "chatgpt"
      authObject.OPENAI_API_KEY = null
    } else {
      delete authObject.auth_mode
    }
  }
  return {
    authJsonText:
      Object.keys(authObject).length === 0
        ? ""
        : JSON.stringify(authObject, null, 2),
    recoveredFromInvalid: Boolean(parsed.error),
  }
}

/**
 * Apply the panel's structured Codex controls to a config.toml draft.
 *
 * Touches only the keys a patch names (plus the provider defaults
 * `ensureCodexProviderDefaults` supplies). It deliberately writes nothing on
 * its own initiative: the panel used to force `disable_response_storage =
 * true` and re-derive `[features].responses_websockets_v2` on every patch,
 * and current codex reads neither (the first was removed in 0.30.0, the
 * second has been a no-op since 0.116.0).
 */
export function patchCodexConfigTomlText(
  configTomlText: string,
  patch: {
    apiBaseUrl?: string
    model?: string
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
  if (typeof patch.model === "string") {
    nextTomlText = updateTomlRootStringKey(nextTomlText, "model", patch.model)
  }
  if (typeof patch.apiBaseUrl === "string") {
    const tomlValues = extractCodexTomlImportantValues(nextTomlText)
    const modelProvider =
      patch.modelProvider?.trim() ||
      tomlValues.modelProvider.trim() ||
      CODEX_DEFAULT_MODEL_PROVIDER
    if (!tomlValues.modelProvider.trim() && patch.apiBaseUrl.trim()) {
      nextTomlText = updateTomlRootStringKey(
        nextTomlText,
        "model_provider",
        modelProvider
      )
    }
    nextTomlText = patchCodexProviderBaseUrl(
      nextTomlText,
      modelProvider,
      patch.apiBaseUrl
    )
    nextTomlText = ensureCodexProviderDefaults(nextTomlText, modelProvider)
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
  const normalizedTomlValues = extractCodexTomlImportantValues(nextTomlText)
  if (normalizedTomlValues.model.trim()) {
    nextTomlText = updateTomlRootStringKey(
      nextTomlText,
      "model",
      normalizedTomlValues.model
    )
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
 * Deliberately NOT a {@link patchCodexConfigTomlText} option: that function
 * re-serializes the root `model` on every call, which can rewrite a model ID
 * written with escapes or an inline comment. A cosmetic switch must leave
 * every other line exactly as the user wrote it, down to whitespace and line
 * endings.
 */
export function patchCodexSuppressUnstableFeaturesWarning(
  configTomlText: string,
  enabled: boolean
): string {
  return updateTomlRootBooleanKey(
    configTomlText,
    CODEX_SUPPRESS_UNSTABLE_FEATURES_WARNING_KEY,
    enabled ? true : null
  )
}
