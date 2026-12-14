import type {
  OpenCodeCatalogProvider,
  TokenUsageBreakdownItem,
} from "@/lib/types"

/**
 * Public API list rates from the models.dev catalog Codeg already fetches.
 *
 * These are catalog list rates per million tokens (input, output, cache
 * read, cache write). It is not what a subscription plan charged, and it is
 * not a live remaining-quota figure.
 */

export interface ModelApiRate {
  providerId: string
  id: string
  name: string
  /** USD per 1M tokens. `null` means that bucket is unpublished. */
  input: number | null
  output: number | null
  cacheRead: number | null
  cacheWrite: number | null
}

export interface RateIndex {
  /** `provider/id` -> that provider's own listing of the model. */
  own: Map<string, ModelApiRate[]>
  /** Same, with digit.digit version separators canonicalized to digit-digit. */
  ownByVersion: Map<string, ModelApiRate[]>
  /** Same, keyed with any date suffix stripped from the id. */
  ownByKey: Map<string, ModelApiRate[]>
  /** Date-stripped `own` keys with canonicalized version separators. */
  ownByKeyVersion: Map<string, ModelApiRate[]>
  /**
   * Raw catalog ids, kept apart from the provider-scoped keys above: many
   * resellers' ids carry a `vendor/` namespace of their own (OpenRouter's
   * `openai/gpt-5`), which would otherwise collide with `provider/id`.
   */
  exact: Map<string, ModelApiRate[]>
  exactByVersion: Map<string, ModelApiRate[]>
  byKey: Map<string, ModelApiRate[]>
  byKeyVersion: Map<string, ModelApiRate[]>
  byName: Map<string, ModelApiRate[]>
  byNameVersion: Map<string, ModelApiRate[]>
  ids: string[]
}

export interface ItemCost {
  /** `null` when no published rate applied to any token. */
  usd: number | null
  pricedTokens: number
  unpricedTokens: number
}

export interface ReportCost {
  usd: number
  pricedTokens: number
  unpricedTokens: number
  /** priced / (priced + unpriced). 0 when nothing was recorded. */
  coverage: number
  pricedModels: number
  unpricedModels: number
}

/**
 * Model makers whose catalog listings are all their own models. A maker's own
 * listing IS the API list price of its model, so when one lists the id it
 * wins outright, even when a cloud or reseller (Azure, Bedrock, OpenCode Zen,
 * OpenRouter...) sells the same id at another price: that is a different
 * product, not a competing list price.
 *
 * Only makers that sell nothing but their own models belong here. Makers that
 * also host other labs' models live in `MULTI_HOST_MAKERS` below, gated to
 * their own model families. The order only matters between a maker's
 * international and China endpoints.
 */
const LAB_PROVIDERS = [
  "anthropic",
  "openai",
  "google",
  "xai",
  "deepseek",
  "moonshotai",
  "moonshotai-cn",
  "zai",
  "zhipuai",
  "minimax",
  "minimax-cn",
  "xiaomi",
  "cohere",
  "perplexity",
  "stepfun",
  "meta",
  "inception",
  "upstage",
]

/**
 * Makers whose catalog also hosts third-party models (Alibaba lists Kimi, GLM
 * and DeepSeek; Mistral lists GLM and DeepSeek). They outrank resellers and
 * hosts ONLY for models matching their own family prefix, never for third-party
 * models they host.
 */
const MULTI_HOST_MAKERS: ReadonlyArray<{
  providerId: string
  pattern: RegExp
}> = [
  { providerId: "alibaba", pattern: /^(?:qwen|qwq|qvq|tongyi)/i },
  { providerId: "alibaba-cn", pattern: /^(?:qwen|qwq|qvq|tongyi)/i },
  {
    providerId: "mistral",
    pattern:
      /^(?:(?:open-)?(?:mistral|mixtral)|ministral|codestral|devstral|pixtral|magistral|voxtral)/i,
  },
]

/**
 * Hosts preferred over other resellers, but never over a maker. Used only
 * when no maker lists the id: a single host's price decides, and hosts that
 * disagree leave the price ambiguous.
 */
const HOST_PROVIDERS = ["groq", "mistral", "amazon-bedrock", "azure"]

const LABS = new Set(LAB_PROVIDERS)
const MULTI_HOST_PATTERNS = new Map(
  MULTI_HOST_MAKERS.map(({ providerId, pattern }) => [providerId, pattern])
)
const MAKER_RANK = new Map(
  [...LAB_PROVIDERS, ...MULTI_HOST_MAKERS.map((m) => m.providerId)].map(
    (id, rank) => [id, rank]
  )
)
const HOST_RANK = new Map(
  HOST_PROVIDERS.map((id, rank) => [id, MAKER_RANK.size + rank])
)

const DATE_SUFFIX = /[-@](?:\d{8}|\d{4}-\d{2}-\d{2})$/
const AT_DATE_SUFFIX = /@(\d{8}|\d{4}-\d{2}-\d{2})$/
const PROVIDER_PREFIX = /^[a-z0-9][a-z0-9._-]*\//
const VERSION_DOT = /(\d)\.(?=\d)/g

/**
 * Runtime modifiers appended by harnesses onto a base catalog model id:
 * - context-window tags (`[1m]`, `[200k]`) from Claude Code / ACP adapters
 * - colon thinking variants (`:thinking`, `:extended`) from Cline / routers
 * - AWS Bedrock version suffixes (`-v1:0`)
 * - `-thinking` suffix from Antigravity and similar harnesses
 *
 * Hyphenated effort levels (`-minimal`, `-none`, `-low`, `-medium`, `-high`,
 * `-xhigh`) are stripped separately in `stripModifiers` only when the remaining
 * bare model name is multi-segment or versioned (`/[-\d]/`), so single-word
 * model tiers like `mistral-medium` or `magistral-medium` never collapse to
 * `mistral` / `magistral`.
 *
 * Intentionally excludes model tiers (`-max`, `-fast`, `-pro`, `-mini`,
 * `-lite`, `-flash`) and pricing tiers (`:free`, `:nitro`, `:floor`, `:online`)
 * which change the underlying model or billing rate.
 */
const ALWAYS_MODIFIER_SUFFIX =
  /(?:\[\d+(?:\.\d+)?[km]\]|:(?:thinking|extended)|-thinking|-v\d+:\d+)$/
const EFFORT_MODIFIER_SUFFIX = /-(?:minimal|none|low|medium|high|xhigh)$/

/**
 * Trailing parenthetical effort/thinking qualifiers in legacy display names
 * (e.g. `Claude Opus 4.6 (Thinking)`, `Gemini 4 Neon (XHigh)`).
 */
const PARENS_MODIFIER_SUFFIX =
  /\s*\((?:thinking|minimal|none|low|medium|high|xhigh)(?:[\s,/]+(?:thinking|minimal|none|low|medium|high|xhigh))*\)$/i

function finiteOrNull(n: number | null | undefined): number | null {
  return typeof n === "number" && Number.isFinite(n) && n >= 0 ? n : null
}

export function normalizeModelKey(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/[_\s]+/g, "-")
}

function normalizeDateSep(key: string): string {
  return key.replace(AT_DATE_SUFFIX, "-$1")
}

function canonicalVersionKey(key: string): string {
  return key.replace(VERSION_DOT, "$1-")
}

function stripProvider(key: string): string {
  return key.replace(PROVIDER_PREFIX, "")
}

function stripDate(key: string): string {
  return key.replace(DATE_SUFFIX, "")
}

function stripModifiers(key: string): string {
  let cur = key
  while (true) {
    let next = cur.replace(ALWAYS_MODIFIER_SUFFIX, "")
    if (next === cur) {
      const candidate = cur.replace(EFFORT_MODIFIER_SUFFIX, "")
      if (candidate !== cur) {
        // Guard against stripping a size-tier word off a single-word family
        // name (`mistral-medium` -> `mistral`, `vision-medium` -> `vision`).
        const bare = stripProvider(candidate)
        if (/[-\d]/.test(bare)) {
          next = candidate
        }
      }
    }
    if (next === cur || !next) return normalizeDateSep(cur)
    cur = next
  }
}

function stripTrailingParensModifier(raw: string): string {
  let cur = raw.trim()
  while (true) {
    const next = cur.replace(PARENS_MODIFIER_SUFFIX, "").trim()
    if (next === cur) return cur
    cur = next
  }
}

function lookupKeys(raw: string): string[] {
  const n = normalizeDateSep(normalizeModelKey(raw))
  if (!n) return []
  const noProv = stripProvider(n)
  const keys = [n, noProv, stripDate(n), stripDate(noProv)]
  return [...new Set(keys.filter(Boolean))]
}

function priceKey(rate: ModelApiRate): string {
  return [rate.input, rate.output, rate.cacheRead, rate.cacheWrite].join("|")
}

function isMakerListing(rate: ModelApiRate): boolean {
  const providerKey = normalizeModelKey(rate.providerId)
  if (LABS.has(providerKey)) return true
  const pattern = MULTI_HOST_PATTERNS.get(providerKey)
  if (!pattern) return false
  return pattern.test(stripProvider(normalizeModelKey(rate.id)))
}

function rateRank(rate: ModelApiRate): number {
  const providerKey = normalizeModelKey(rate.providerId)
  if (isMakerListing(rate)) {
    return MAKER_RANK.get(providerKey) ?? 100
  }
  return HOST_RANK.get(providerKey) ?? 100
}

function hasMaker(rates: ModelApiRate[]): boolean {
  return rates.some(isMakerListing)
}

function hasRankedProvider(rates: ModelApiRate[]): boolean {
  return rates.some((r) => rateRank(r) < 100)
}

/** The first hit when every hit carries the same prices, else `null`. */
function agreed(rates: ModelApiRate[]): ModelApiRate | null {
  if (rates.length === 0) return null
  return new Set(rates.map(priceKey)).size === 1 ? rates[0] : null
}

function push(
  map: Map<string, ModelApiRate[]>,
  key: string,
  rate: ModelApiRate
): void {
  if (!key) return
  const existing = map.get(key)
  if (existing) existing.push(rate)
  else map.set(key, [rate])
}

function toRate(
  providerId: string,
  model: OpenCodeCatalogProvider["models"][number]
): ModelApiRate {
  const input = finiteOrNull(model.cost_in)
  const output = finiteOrNull(model.cost_out)
  const cacheRead = finiteOrNull(model.cost_cache_read)
  const cacheWrite = finiteOrNull(model.cost_cache_write)
  return {
    providerId,
    id: model.id,
    name: model.name,
    input,
    output,
    cacheRead,
    cacheWrite,
  }
}

/**
 * Collapse several catalog hits to one rate, or none if the price is
 * ambiguous. A maker's own listing decides outright (see `LAB_PROVIDERS` and
 * `MULTI_HOST_MAKERS`), including any bucket it leaves unpublished, unless
 * that maker's own hits disagree (a date-stripped key reaching two of its
 * snapshots). Without a maker, hits that agree on every bucket collapse, a
 * lone preferred host decides, and anything else stays unpriced.
 */
export function pickRate(rates: ModelApiRate[]): ModelApiRate | null {
  if (rates.length === 0) return null
  if (rates.length === 1) return rates[0]

  const ranked = [...rates].sort(
    (a, b) =>
      rateRank(a) - rateRank(b) || a.providerId.localeCompare(b.providerId)
  )
  if (isMakerListing(ranked[0])) {
    const maker = ranked[0].providerId
    return agreed(ranked.filter((r) => r.providerId === maker))
  }

  const uniquePrices = new Set(rates.map(priceKey))
  if (uniquePrices.size === 1) return ranked[0]

  return agreed(ranked.filter((r) => rateRank(r) < 100))
}

function pickMakerOnly(rates: ModelApiRate[]): ModelApiRate | null {
  return pickRate(rates.filter(isMakerListing))
}

export function buildRateIndex(
  providers: OpenCodeCatalogProvider[]
): RateIndex {
  const own = new Map<string, ModelApiRate[]>()
  const ownByVersion = new Map<string, ModelApiRate[]>()
  const ownByKey = new Map<string, ModelApiRate[]>()
  const ownByKeyVersion = new Map<string, ModelApiRate[]>()
  const exact = new Map<string, ModelApiRate[]>()
  const exactByVersion = new Map<string, ModelApiRate[]>()
  const byKey = new Map<string, ModelApiRate[]>()
  const byKeyVersion = new Map<string, ModelApiRate[]>()
  const byName = new Map<string, ModelApiRate[]>()
  const byNameVersion = new Map<string, ModelApiRate[]>()
  const idSet = new Set<string>()

  for (const provider of providers) {
    const providerKey = normalizeModelKey(provider.id)
    for (const model of provider.models) {
      const rate = toRate(provider.id, model)
      const id = normalizeDateSep(normalizeModelKey(model.id))
      const idVersion = canonicalVersionKey(id)
      const prefixed = `${providerKey}/${id}`
      const prefixedVersion = `${providerKey}/${idVersion}`
      push(own, prefixed, rate)
      push(ownByVersion, prefixedVersion, rate)
      push(ownByKey, stripDate(prefixed), rate)
      push(ownByKeyVersion, stripDate(prefixedVersion), rate)
      for (const key of lookupKeys(id)) {
        push(byKey, key, rate)
        push(byKeyVersion, canonicalVersionKey(key), rate)
      }
      push(exact, id, rate)
      push(exactByVersion, idVersion, rate)
      idSet.add(id)
      const name = normalizeModelKey(model.name)
      if (name.length >= 3) {
        push(byName, name, rate)
        push(byNameVersion, canonicalVersionKey(name), rate)
      }
    }
  }

  return {
    own,
    ownByVersion,
    ownByKey,
    ownByKeyVersion,
    exact,
    exactByVersion,
    byKey,
    byKeyVersion,
    byName,
    byNameVersion,
    ids: [...idSet],
  }
}

function uniqueKeys(keys: string[]): string[] {
  return [...new Set(keys.filter(Boolean))]
}

interface UnscopedMatch {
  rate: ModelApiRate | null
  /**
   * True when a maker or preferred host participated in the decision (including
   * when a maker's own snapshots disagreed, which must stay ambiguous rather
   * than falling through to a looser fallback).
   */
  authoritative: boolean
  /**
   * True when any catalog entry matched this exact key (or its date-stripped
   * key), even if disagreeing resellers left the rate null. Prevents an
   * ambiguous exact model (`qwen3-235b-a22b-2507`, `grok-4-0709`) from falling
   * through to numeric-suffix or display-name lookups for a different model.
   */
  matched: boolean
}

function resolveUnscopedKey(
  index: RateIndex,
  key: string,
  allowPreview: boolean
): UnscopedMatch {
  const versionKey = canonicalVersionKey(key)
  const exactHits = index.exact.get(key) ?? []
  const versionHits = index.exactByVersion.get(versionKey) ?? []
  let hadCatalogHits = exactHits.length > 0 || versionHits.length > 0

  if (exactHits.length > 0) {
    if (hasMaker(exactHits)) {
      return { rate: pickRate(exactHits), authoritative: true, matched: true }
    }
    if (hasMaker(versionHits)) {
      return {
        rate: pickRate(versionHits),
        authoritative: true,
        matched: true,
      }
    }
    const exactRate = pickRate(exactHits)
    if (exactRate) {
      return {
        rate: exactRate,
        authoritative: hasRankedProvider(exactHits),
        matched: true,
      }
    }
    // Resellers disagree on the id as spelled: a respelling decides only when
    // it reaches the maker (above), never a host or another reseller.
  } else if (
    versionHits.length > 0 &&
    // A key the catalog already lists as spelled (`x-ai/grok-4.20` reached as
    // `grok-4.20`) is decided by those hits below, unless the respelling
    // reaches the maker.
    (hasMaker(versionHits) ||
      !uniqueKeys([key, stripDate(key)]).some((k) => index.byKey.has(k)))
  ) {
    const versionRate = pickRate(versionHits)
    if (versionRate || hasMaker(versionHits)) {
      return {
        rate: versionRate,
        authoritative: hasMaker(versionHits) || hasRankedProvider(versionHits),
        matched: true,
      }
    }
  }

  for (const candidate of uniqueKeys([key, stripDate(key)])) {
    const hits = index.byKey.get(candidate) ?? []
    const vHits = index.byKeyVersion.get(canonicalVersionKey(candidate)) ?? []
    if (hits.length === 0 && vHits.length === 0) continue
    hadCatalogHits = true
    if (hasMaker(hits)) {
      return { rate: pickRate(hits), authoritative: true, matched: true }
    }
    if (hasMaker(vHits)) {
      return { rate: pickRate(vHits), authoritative: true, matched: true }
    }
    // Hits on the key as spelled decide; its respelling only stands in when
    // nothing lists that spelling.
    const decisive = hits.length > 0 ? hits : vHits
    const picked = pickRate(decisive)
    if (picked) {
      return {
        rate: picked,
        authoritative: hasRankedProvider(decisive),
        matched: true,
      }
    }
    if (candidate !== key) {
      return { rate: null, authoritative: false, matched: true }
    }
    // Listings that disagree on a dated key never fall back to the undated
    // alias's price; only a maker's preview listing may still decide.
    if (hits.length > 0) break
  }

  if (allowPreview && !key.endsWith("-preview")) {
    const previewHits =
      index.exactByVersion.get(canonicalVersionKey(`${key}-preview`)) ?? []
    const previewRate = pickMakerOnly(previewHits)
    if (previewRate) {
      return { rate: previewRate, authoritative: true, matched: true }
    }
  }

  return { rate: null, authoritative: false, matched: hadCatalogHits }
}

function resolveScoped(
  index: RateIndex,
  normalized: string
): ModelApiRate | null {
  const modStripped = stripModifiers(normalized)
  const dateStripped = stripDate(normalized)
  const bothStripped = stripModifiers(stripDate(modStripped))

  // 1. Exact `provider/model` on that provider wins outright; a reseller whose
  //    raw id is the same string does not get a vote. Neither does it against
  //    the provider's own snapshots reached by stripping a date, and those
  //    snapshots that disagree stay ambiguous.
  const exactOwn =
    index.own.get(normalized) ??
    index.ownByVersion.get(canonicalVersionKey(normalized)) ??
    index.ownByKey.get(dateStripped) ??
    index.ownByKeyVersion.get(canonicalVersionKey(dateStripped))
  if (exactOwn) return agreed(exactOwn)

  // 2. If the exact unstripped string is a literal catalog model id (e.g. a
  //    router's own `google/gemini-x:thinking` with separate thinking pricing,
  //    or `acme/model-x`), honor it before stripping modifiers.
  const exactLiteral = index.exact.get(normalized)
  if (exactLiteral) return pickRate(exactLiteral)

  // 3. Same provider after stripping runtime modifiers (keeping dates), then
  //    modifiers and dates both (so disagreeing snapshots stay ambiguous).
  if (modStripped !== normalized) {
    const ownMod =
      index.own.get(modStripped) ??
      index.ownByVersion.get(canonicalVersionKey(modStripped))
    if (ownMod) return agreed(ownMod)
  }
  if (bothStripped !== dateStripped) {
    const ownBoth =
      index.ownByKey.get(bothStripped) ??
      index.ownByKeyVersion.get(canonicalVersionKey(bothStripped))
    if (ownBoth) return agreed(ownBoth)
  }
  for (const candidate of uniqueKeys([normalized, modStripped])) {
    if (candidate.endsWith("-preview")) continue
    const previewKey = `${candidate}-preview`
    const own =
      index.own.get(previewKey) ??
      index.ownByVersion.get(canonicalVersionKey(previewKey))
    if (own && hasMaker(own)) return agreed(own)
  }

  // 4. Version-normalized or modifier-stripped literal reseller ids.
  for (const candidate of uniqueKeys([normalized, modStripped])) {
    const exactHits =
      index.exact.get(candidate) ??
      index.exactByVersion.get(canonicalVersionKey(candidate))
    if (exactHits) return pickRate(exactHits)
  }
  for (const candidate of uniqueKeys([dateStripped, bothStripped])) {
    const keyHits =
      index.byKey.get(candidate) ??
      index.byKeyVersion.get(canonicalVersionKey(candidate))
    if (keyHits) return pickRate(keyHits)
  }
  return null
}

/** A catalog display name equal to the raw key, as spelled. */
function exactNameRate(index: RateIndex, raw: string): ModelApiRate | null {
  for (const key of lookupKeys(raw)) {
    const hit = pickRate(index.byName.get(key) ?? [])
    if (hit) return hit
  }
  return null
}

export function resolveRate(
  index: RateIndex,
  raw: string | null | undefined
): ModelApiRate | null {
  if (!raw) return null
  const trimmed = raw.trim()
  if (!trimmed || trimmed === "__unknown__" || trimmed === "__other__") {
    return null
  }

  // An exact model/version or explicit provider must not inherit another
  // listing's cheaper rate, even when its own rate is unpublished.
  const normalized = normalizeDateSep(normalizeModelKey(trimmed))
  if (normalized.includes("/")) {
    return resolveScoped(index, normalized)
  }

  // When the raw key is itself a catalog id, its own hits decide, ambiguous
  // or not. Otherwise every id hit below came from a looser spelling (version
  // punctuation, a stripped modifier): only a maker's listing may outrank a
  // catalog display name that matches the raw key as spelled, and an
  // ambiguous loose hit must not hide one.
  const literal =
    index.exact.has(normalized) ||
    lookupKeys(normalized).some((key) => index.byKey.has(key))
  const settle = (rate: ModelApiRate | null): ModelApiRate | null => {
    if (rate && (literal || isMakerListing(rate))) return rate
    // An id whose own listings disagree still takes a maker's display name
    // that equals it outright (no date strip: `gpt-4o-2024-05-13` is not
    // `GPT-4o`).
    if (literal) {
      const maker = pickMakerOnly(
        index.byName.get(normalizeModelKey(trimmed)) ?? []
      )
      return maker ?? rate
    }
    return exactNameRate(index, trimmed) ?? rate
  }

  const stripped = stripModifiers(normalized)
  const direct = resolveUnscopedKey(index, normalized, false)
  if (direct.authoritative) {
    return settle(direct.rate)
  }
  if (direct.matched) {
    // The catalog already knows this exact id (via unranked resellers). Never
    // fall through to a different model's reseller/date/numeric-suffix price;
    // only upgrade to an official maker listing when stripping a runtime
    // modifier or matching a preview-only maker model resolves to one.
    if (stripped !== normalized) {
      const base = resolveUnscopedKey(index, stripped, true)
      if (base.rate && isMakerListing(base.rate)) {
        return base.rate
      }
    }
    if (!normalized.endsWith("-preview")) {
      const preview = pickMakerOnly(
        index.exactByVersion.get(
          canonicalVersionKey(`${normalized}-preview`)
        ) ?? []
      )
      if (preview) return preview
    }
    return settle(direct.rate)
  }

  if (stripped !== normalized) {
    const base = resolveUnscopedKey(index, stripped, true)
    if (base.rate || base.authoritative || base.matched) {
      return settle(base.rate)
    }
  }

  const dateThenMod = stripModifiers(stripDate(stripped))
  if (dateThenMod !== normalized && dateThenMod !== stripped) {
    const base = resolveUnscopedKey(index, dateThenMod, true)
    if (base.rate || base.authoritative || base.matched) {
      return settle(base.rate)
    }
  }

  if (!normalized.endsWith("-preview")) {
    const preview = pickMakerOnly(
      index.exactByVersion.get(canonicalVersionKey(`${normalized}-preview`)) ??
        []
    )
    if (preview) return preview
  }

  const parensStripped = stripTrailingParensModifier(trimmed)
  let resellerNameHit: ModelApiRate | null = null
  for (const nameCandidate of uniqueKeys([trimmed, parensStripped])) {
    for (const key of lookupKeys(nameCandidate)) {
      const hits = index.byName.get(key) ?? []
      const vHits = index.byNameVersion.get(canonicalVersionKey(key)) ?? []
      if (hasMaker(hits)) {
        const picked = pickRate(hits)
        if (picked) return picked
      }
      if (hasMaker(vHits)) {
        const picked = pickRate(vHits)
        if (picked) return picked
      }
      const picked = pickRate(hits) ?? pickRate(vHits)
      if (picked) {
        if (hasRankedProvider(hits) || hasRankedProvider(vHits)) return picked
        resellerNameHit ??= picked
      }
    }
  }
  if (resellerNameHit) return resellerNameHit

  // `claude-sonnet-4-5-20250929` already matches via the date strip. This
  // last pass only accepts a numeric build suffix (`grok-4-0709`) so
  // `gpt-5` never steals `gpt-5.3` or `gpt-5-mini`.
  for (const candidate of uniqueKeys([normalized, stripped])) {
    const bare = stripProvider(candidate)
    const prefixHits: ModelApiRate[] = []
    for (const id of index.ids) {
      if (!bare.startsWith(`${id}-`)) continue
      if (!/^-\d{4,8}$/.test(bare.slice(id.length))) continue
      prefixHits.push(...(index.byKey.get(id) ?? []))
    }
    const picked = pickRate(prefixHits)
    if (picked) return picked
  }
  return null
}

function priceBucket(
  tokens: number,
  perMillion: number | null
): { usd: number; priced: number; unpriced: number } {
  if (tokens <= 0) return { usd: 0, priced: 0, unpriced: 0 }
  if (perMillion == null) return { usd: 0, priced: 0, unpriced: tokens }
  return {
    usd: (tokens / 1_000_000) * perMillion,
    priced: tokens,
    unpriced: 0,
  }
}

export function estimateItemCost(
  item: Pick<
    TokenUsageBreakdownItem,
    | "input_tokens"
    | "output_tokens"
    | "cache_creation_tokens"
    | "cache_read_tokens"
  >,
  rate: ModelApiRate | null
): ItemCost {
  if (!rate) {
    const unpriced =
      item.input_tokens +
      item.output_tokens +
      item.cache_creation_tokens +
      item.cache_read_tokens
    return { usd: null, pricedTokens: 0, unpricedTokens: unpriced }
  }

  const input = priceBucket(item.input_tokens, rate.input)
  const output = priceBucket(item.output_tokens, rate.output)
  const cacheWrite = priceBucket(item.cache_creation_tokens, rate.cacheWrite)
  const cacheRead = priceBucket(item.cache_read_tokens, rate.cacheRead)
  const pricedTokens =
    input.priced + output.priced + cacheWrite.priced + cacheRead.priced
  const unpricedTokens =
    input.unpriced + output.unpriced + cacheWrite.unpriced + cacheRead.unpriced
  if (pricedTokens <= 0) {
    return { usd: null, pricedTokens: 0, unpricedTokens }
  }
  return {
    usd: input.usd + output.usd + cacheWrite.usd + cacheRead.usd,
    pricedTokens,
    unpricedTokens,
  }
}

export function estimateReportCost(
  items: TokenUsageBreakdownItem[],
  index: RateIndex
): ReportCost {
  let usd = 0
  let pricedTokens = 0
  let unpricedTokens = 0
  let pricedModels = 0
  let unpricedModels = 0

  for (const item of items) {
    const cost = estimateItemCost(item, resolveRate(index, item.key))
    if (cost.usd != null) {
      usd += cost.usd
      pricedModels += 1
    } else if (cost.unpricedTokens > 0) {
      unpricedModels += 1
    }
    pricedTokens += cost.pricedTokens
    unpricedTokens += cost.unpricedTokens
  }

  const total = pricedTokens + unpricedTokens
  return {
    usd,
    pricedTokens,
    unpricedTokens,
    coverage: total > 0 ? pricedTokens / total : 0,
    pricedModels,
    unpricedModels,
  }
}

/**
 * The share of tokens a partial estimate covers, as the whole percent in its
 * "N% of tokens" label. Floored, so a partial estimate never reads as 100%;
 * "<1" rather than "0" once anything was priced, so a dollar amount is never
 * shown next to "0% of tokens".
 */
export function coveragePercent(
  pricedTokens: number,
  unpricedTokens: number
): string {
  const total = pricedTokens + unpricedTokens
  if (pricedTokens <= 0 || total <= 0) return "0"
  const percent = Math.floor((100 * pricedTokens) / total)
  if (percent < 1) return "<1"
  // Float division can round up to 100 with a handful of unpriced tokens
  // among quadrillions.
  return String(unpricedTokens > 0 ? Math.min(percent, 99) : percent)
}
