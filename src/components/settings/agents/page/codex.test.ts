/**
 * What the Codex switches read from and write to config.toml, and what they
 * leave alone.
 *
 * About codex itself, checked against codex 0.160.1 both in source and live:
 * `[features].responses_websockets_v2` is `Stage::Removed` since 0.116.0; only
 * the provider's `supports_websockets` decides the transport.
 */
import { parse as parseTomlDocument } from "smol-toml"
import { describe, expect, it } from "vitest"

import { parseCodexModelConfig } from "@/lib/types"

import {
  codexContextLimitsOf,
  codexListIsManaged,
  codexRouteOf,
  extractCodexImportantValues,
  parseCodexTokens,
  patchCodexConfigTomlText,
  patchCodexSuppressUnstableFeaturesWarning,
  setCodexContextLimit,
} from "./codex"

describe("codexRouteOf", () => {
  const BY_KEY = JSON.stringify({ OPENAI_API_KEY: "••••a1b2" })
  const CHATGPT = JSON.stringify({ auth_mode: "chatgpt", tokens: {} })
  /** config.toml with `relay` as the provider, and these keys of it. */
  const relay = (...keys: string[]) =>
    ['model_provider = "relay"', "[model_providers.relay]", ...keys].join("\n")

  it("uses auth.json where config.toml names no provider", () => {
    const byKey = (auth: string) => codexRouteOf("", auth).byKey
    expect(codexRouteOf("", BY_KEY)).toEqual({ provider: null, byKey: true })
    expect(byKey(CHATGPT)).toBe(false)
    expect(byKey(JSON.stringify({ OPENAI_API_KEY: null }))).toBe(false)
    expect(byKey("")).toBe(false)
    // Signed in to ChatGPT with an old key still in the file.
    expect(
      byKey(
        JSON.stringify({ auth_mode: "chatgpt", OPENAI_API_KEY: "••••a1b2" })
      )
    ).toBe(false)
  })

  it("goes by the provider's own key, whatever auth.json says", () => {
    for (const key of [
      'env_key = "RELAY_KEY"',
      'experimental_bearer_token = "••••a1b2"',
      'auth = { command = "print-token" }',
    ]) {
      expect(
        codexRouteOf(relay(key, "requires_openai_auth = true"), CHATGPT)
      ).toEqual({ provider: "relay", byKey: true })
    }
  })

  it("goes by auth.json for a provider that asks for it", () => {
    const toml = relay("requires_openai_auth = true")
    expect(codexRouteOf(toml, BY_KEY).byKey).toBe(true)
    expect(codexRouteOf(toml, CHATGPT)).toEqual({
      provider: "relay",
      byKey: false,
    })
    // One that asks for nothing isn't used with the ChatGPT account.
    expect(codexRouteOf(relay(), CHATGPT).byKey).toBe(true)
  })

  // codex keeps its built-in entry whatever `[model_providers.<id>]` says, and
  // the Bedrock ids and `gcp` reject the whole config over a
  // `supports_websockets`.
  it("has no provider where it is one of codex's built-ins, or not described", () => {
    for (const id of [
      "openai",
      "amazon-bedrock",
      "amazon-bedrock-runtime",
      "gcp",
      "ollama",
      "lmstudio",
    ]) {
      const toml = `model_provider = "${id}"\n[model_providers.${id}]\nname = "x"`
      expect(codexRouteOf(toml, BY_KEY).provider).toBeNull()
    }
    expect(codexRouteOf('model_provider = "gone"', BY_KEY).provider).toBeNull()
    expect(codexRouteOf("not [ toml", BY_KEY).provider).toBeNull()
  })
})

describe("codexListIsManaged", () => {
  it("is Codeg's once anything in the list differs from codex's own", () => {
    const list = parseCodexModelConfig(null)
    expect(codexListIsManaged(list)).toBe(false)
    expect(codexListIsManaged({ ...list, default: "gpt-6-astra" })).toBe(false)
    expect(codexListIsManaged({ ...list, excludedOfficials: ["gpt-5"] })).toBe(
      true
    )
  })
})

describe("patchCodexConfigTomlText — codeg's requires_openai_auth default", () => {
  /** Read `model_providers.codeg.requires_openai_auth` back out of a result. */
  function authFlagOf(configTomlText: string): boolean | undefined {
    const parsed = parseTomlDocument(configTomlText) as {
      model_providers?: Record<string, { requires_openai_auth?: unknown }>
    }
    const value = parsed.model_providers?.codeg?.requires_openai_auth
    return typeof value === "boolean" ? value : undefined
  }

  // The switches that reach ensureCodexProviderDefaults must behave
  // identically.
  const ENTRY_POINTS: Array<{
    label: string
    patch: Parameters<typeof patchCodexConfigTomlText>[1]
  }> = [
    { label: "model provider", patch: { modelProvider: "codeg" } },
    { label: "WebSocket toggle", patch: { supportsWebsockets: true } },
  ]

  const BOUND_PROVIDER = [
    'model_provider = "codeg"',
    "",
    "[model_providers.codeg]",
    'base_url = "https://old.example/v1"',
    'name = "codeg"',
    'wire_api = "responses"',
  ].join("\n")

  for (const { label, patch } of ENTRY_POINTS) {
    describe(`via the ${label} control`, () => {
      it("keeps an explicit false", () => {
        const toml = `${BOUND_PROVIDER}\nrequires_openai_auth = false\n`
        expect(authFlagOf(patchCodexConfigTomlText(toml, patch))).toBe(false)
      })

      it("keeps an explicit true", () => {
        const toml = `${BOUND_PROVIDER}\nrequires_openai_auth = true\n`
        expect(authFlagOf(patchCodexConfigTomlText(toml, patch))).toBe(true)
      })

      it("supplies the default when the field is absent", () => {
        expect(
          authFlagOf(patchCodexConfigTomlText(BOUND_PROVIDER, patch))
        ).toBe(true)
      })

      it("seeds a brand-new provider from an empty config", () => {
        expect(authFlagOf(patchCodexConfigTomlText("", patch))).toBe(true)
      })

      it("adds none to a provider that brings its key", () => {
        for (const key of [
          'env_key = "RELAY_KEY"',
          'experimental_bearer_token = "sk-1"',
        ]) {
          expect(
            authFlagOf(
              patchCodexConfigTomlText(`${BOUND_PROVIDER}\n${key}\n`, patch)
            )
          ).toBeUndefined()
        }
      })

      it("stands down for a provider using actor authorization", () => {
        const toml = [
          BOUND_PROVIDER,
          "",
          "[model_providers.codeg.http_headers]",
          'x-openai-actor-authorization = "local-image-extension"',
        ].join("\n")
        expect(
          authFlagOf(patchCodexConfigTomlText(toml, patch))
        ).toBeUndefined()
      })
    })
  }

  const ENTRY = ENTRY_POINTS[0].patch

  it("preserves user comments around the managed provider", () => {
    const toml = [
      "# my hand-written codex config",
      'model_provider = "codeg"',
      "",
      "[model_providers.codeg]",
      'base_url = "https://old.example/v1"',
      "# keep the actor-authorization arrangement intact",
      "requires_openai_auth = false",
    ].join("\n")
    const result = patchCodexConfigTomlText(toml, ENTRY)
    expect(result).toContain("# my hand-written codex config")
    expect(result).toContain(
      "# keep the actor-authorization arrangement intact"
    )
    expect(authFlagOf(result)).toBe(false)
  })

  it("matches the actor-authorization header case-insensitively", () => {
    const toml = [
      BOUND_PROVIDER,
      "",
      "[model_providers.codeg.http_headers]",
      'X-OpenAI-Actor-Authorization = "local-image-extension"',
    ].join("\n")
    expect(authFlagOf(patchCodexConfigTomlText(toml, ENTRY))).toBeUndefined()
  })

  it("reads the header out of an inline table too", () => {
    const toml = [
      'model_provider = "codeg"',
      "",
      "[model_providers.codeg]",
      'base_url = "https://old.example/v1"',
      'http_headers = { "x-openai-actor-authorization" = "local-image-extension" }',
    ].join("\n")
    expect(authFlagOf(patchCodexConfigTomlText(toml, ENTRY))).toBeUndefined()
  })

  // Asserted on the text, not the parse: the text writers predate this change
  // and cannot patch a provider spelled with root-level dotted keys — they
  // append a `[model_providers.codeg]` section that redefines the same table.
  // That limitation is pre-existing and out of scope here; what matters is
  // that the header is still recognized, so no auth default is added.
  it("reads the header out of a root-level dotted key too", () => {
    const toml = [
      'model_provider = "codeg"',
      'model_providers.codeg.base_url = "https://old.example/v1"',
      'model_providers.codeg.http_headers."x-openai-actor-authorization" = "local-image-extension"',
    ].join("\n")
    expect(patchCodexConfigTomlText(toml, ENTRY)).not.toContain(
      "requires_openai_auth"
    )
  })

  // Upstream's predicate is `!value.trim().is_empty()`, so a blank header does
  // NOT enable actor authorization and the default still applies.
  it("ignores an actor-authorization header with a blank value", () => {
    const toml = [
      BOUND_PROVIDER,
      "",
      "[model_providers.codeg.http_headers]",
      'x-openai-actor-authorization = "   "',
    ].join("\n")
    expect(authFlagOf(patchCodexConfigTomlText(toml, ENTRY))).toBe(true)
  })

  it("never rewrites an explicit true that sits beside the header", () => {
    const toml = [
      BOUND_PROVIDER,
      "requires_openai_auth = true",
      "",
      "[model_providers.codeg.http_headers]",
      'x-openai-actor-authorization = "local-image-extension"',
    ].join("\n")
    expect(authFlagOf(patchCodexConfigTomlText(toml, ENTRY))).toBe(true)
  })

  it("ignores another provider's actor-authorization header", () => {
    const toml = [
      BOUND_PROVIDER,
      "",
      "[model_providers.other.http_headers]",
      'x-openai-actor-authorization = "local-image-extension"',
    ].join("\n")
    expect(authFlagOf(patchCodexConfigTomlText(toml, ENTRY))).toBe(true)
  })

  // Regression (review round 1): `"http_headers.x-..." = "v"` is ONE literal
  // key, not an http_headers sub-table. Mistaking it for the nested path would
  // suppress the default and break codeg's own auth.json-based auth.
  it("does not mistake a quoted dotted key for the header table", () => {
    const toml = [
      BOUND_PROVIDER,
      '"http_headers.x-openai-actor-authorization" = "local-image-extension"',
    ].join("\n")
    expect(authFlagOf(patchCodexConfigTomlText(toml, ENTRY))).toBe(true)
  })

  // Regression (review round 2): an escaped key still declares the field, so
  // writing the default would produce a duplicate-key TOML the backend rejects.
  it("recognizes a field declared through an escaped quoted key", () => {
    const toml = [BOUND_PROVIDER, '"requires\\u005fopenai_auth" = false'].join(
      "\n"
    )
    const result = patchCodexConfigTomlText(toml, ENTRY)
    expect(authFlagOf(result)).toBe(false)
    expect(() => parseTomlDocument(result)).not.toThrow()
  })

  // A draft can be mid-edit in the raw editor. We cannot tell what is declared,
  // so we touch nothing — the backend refuses to persist invalid TOML anyway.
  it("leaves an unparsable draft's auth field alone", () => {
    const toml = [BOUND_PROVIDER, 'base_url = "unterminated'].join("\n")
    const result = patchCodexConfigTomlText(toml, ENTRY)
    expect(result).not.toContain("requires_openai_auth")
  })
})

// These belong to the user (or, `disable_response_storage`, to no codex since
// 0.30.0): a switch neither writes them nor changes what is there.
describe("codex keys no switch is about", () => {
  const PATCHES: Parameters<typeof patchCodexConfigTomlText>[1][] = [
    {},
    { modelProvider: "codeg" },
    { supportsWebsockets: true },
    { supportsWebsockets: false },
    { defaultModeRequestUserInput: true },
  ]

  it.each([
    "model_reasoning_effort",
    "disable_response_storage",
    "suppress_unstable_features_warning",
  ])("%s is not added", (key) => {
    for (const patch of PATCHES) {
      expect(patchCodexConfigTomlText("", patch)).not.toContain(key)
    }
  })

  it("are left as they were written", () => {
    const own = [
      'model = "gpt-5.5"',
      'model_reasoning_effort = "low"',
      "disable_response_storage = false",
    ]
    for (const patch of PATCHES) {
      const lines = patchCodexConfigTomlText(own.join("\n"), patch).split("\n")
      expect(lines).toEqual(expect.arrayContaining(own))
    }
  })
})

describe("codex [features].default_mode_request_user_input toggle", () => {
  const KEY = "default_mode_request_user_input"

  /** What the panel's Switch will show after writing `configTomlText`. */
  function readsBackAs(configTomlText: string): boolean {
    return extractCodexImportantValues(configTomlText)
      .defaultModeRequestUserInput
  }

  it("is off for a config that never mentions the flag", () => {
    expect(readsBackAs('model = "gpt-5"')).toBe(false)
    expect(readsBackAs("")).toBe(false)
  })

  it("writes the key and reads it straight back", () => {
    const result = patchCodexConfigTomlText("", {
      defaultModeRequestUserInput: true,
    })
    expect(result).toContain(`${KEY} = true`)
    expect(readsBackAs(result)).toBe(true)
  })

  it("reads a hand-written flag in either TOML spelling", () => {
    expect(readsBackAs(`[features]\n${KEY} = true\n`)).toBe(true)
    expect(readsBackAs(`features.${KEY} = true\n`)).toBe(true)
  })

  // The panel ships a raw config.toml editor, so the dotted spelling is
  // reachable by hand even though `codex features enable` writes the section
  // form. It has to WRITE as well as read, or the switch is a lie: TOML cannot
  // hold `features.x = true` and `[features]` at once — the header is a hard
  // "trying to redefine an already defined table" error — so a half-supported
  // dotted key either snaps back on OFF or produces a file the backend refuses.
  describe("the dotted spelling round-trips, not just reads", () => {
    it("clears a dotted flag when switched off", () => {
      const off = patchCodexConfigTomlText(
        `model = "gpt-5"\nfeatures.${KEY} = true\n`,
        { defaultModeRequestUserInput: false }
      )
      expect(off).not.toContain(KEY)
      expect(readsBackAs(off)).toBe(false)
    })

    it("replaces a dotted flag instead of colliding with it", () => {
      const on = patchCodexConfigTomlText(
        `model = "gpt-5"\nfeatures.${KEY} = false\n`,
        { defaultModeRequestUserInput: true }
      )
      expect(() => parseTomlDocument(on)).not.toThrow()
      expect(
        (parseTomlDocument(on) as { features?: Record<string, unknown> })
          .features
      ).toEqual({ [KEY]: true })
      expect(readsBackAs(on)).toBe(true)
    })

    // `features.x` under `[model_providers.codeg]` is
    // `model_providers.codeg.features.x` — a key codex ignores. Reading it
    // would show a value no save could ever clear.
    it("ignores the same text nested inside another section", () => {
      expect(
        readsBackAs(
          `model_provider = "codeg"\n\n[model_providers.codeg]\nfeatures.${KEY} = true\n`
        )
      ).toBe(false)
    })

    // A dotted SIBLING also defines the `features` table implicitly, so
    // opening a `[features]` header next to it is the same redefinition error.
    // Join the sibling's spelling instead — and leave the sibling itself, which
    // is somebody else's setting, exactly where it is.
    it("joins a dotted sibling instead of opening a colliding section", () => {
      const src = `model = "gpt-5"\nfeatures.skills = true\nfeatures.${KEY} = false\n`
      const on = patchCodexConfigTomlText(src, {
        defaultModeRequestUserInput: true,
      })
      expect(() => parseTomlDocument(on)).not.toThrow()
      expect(
        (parseTomlDocument(on) as { features?: Record<string, unknown> })
          .features
      ).toEqual({ skills: true, [KEY]: true })

      const off = patchCodexConfigTomlText(on, {
        defaultModeRequestUserInput: false,
      })
      expect(() => parseTomlDocument(off)).not.toThrow()
      expect(
        (parseTomlDocument(off) as { features?: Record<string, unknown> })
          .features
      ).toEqual({ skills: true })
    })
  })

  // TOML allows a comment after a table header. Treating `[features] # flags`
  // as an ordinary line makes the scanner miss the table entirely, so an upsert
  // opens a second one and the file stops parsing — and a root-scoped scan runs
  // on past the header into a table it must not touch.
  describe("headers carrying a trailing comment are still headers", () => {
    it("reuses a commented [features] instead of duplicating it", () => {
      const src = `model = "gpt-5"\n\n[features] # flags\nskills = true\n`
      const out = patchCodexConfigTomlText(src, {
        defaultModeRequestUserInput: true,
      })
      expect(() => parseTomlDocument(out)).not.toThrow()
      // Exactly one header line, and it is still the user's commented one.
      const headers = out
        .split("\n")
        .filter((line) => /^\s*\[features\]/.test(line))
      expect(headers).toEqual(["[features] # flags"])
    })

    it("does not reach past one into another table's keys", () => {
      const src = `model = "gpt-5"\n\n[model_providers.codeg] # my gateway\nfeatures.${KEY} = true\n`
      // Nested, so the switch reads off — and switching it off must not go
      // delete the provider-local key it never owned.
      expect(readsBackAs(src)).toBe(false)
      const off = patchCodexConfigTomlText(src, {
        defaultModeRequestUserInput: false,
      })
      expect(off).toContain(`features.${KEY} = true`)
      expect(() => parseTomlDocument(off)).not.toThrow()
    })
  })

  // Upstream's default is false, so "off" removes the key rather than writing
  // `= false`. Writing false would be equivalent to codex but would leave an
  // under-development flag pinned in a config the user opted out of.
  it("removes the key instead of writing false", () => {
    const on = patchCodexConfigTomlText("", {
      defaultModeRequestUserInput: true,
    })
    const off = patchCodexConfigTomlText(on, {
      defaultModeRequestUserInput: false,
    })
    expect(off).not.toContain(KEY)
    expect(readsBackAs(off)).toBe(false)
  })

  it("shares [features] with another key without disturbing it", () => {
    const withSkills = "[features]\nskills = true\n"
    const both = patchCodexConfigTomlText(withSkills, {
      defaultModeRequestUserInput: true,
    })
    const features = (
      parseTomlDocument(both) as { features?: Record<string, unknown> }
    ).features
    expect(features).toMatchObject({ skills: true, [KEY]: true })

    // Turning this one off must not take `skills` — or the section — with it.
    const onlySkills = patchCodexConfigTomlText(both, {
      defaultModeRequestUserInput: false,
    })
    expect(
      (parseTomlDocument(onlySkills) as { features?: Record<string, unknown> })
        .features
    ).toEqual({ skills: true })
  })

  // `[features].responses_websockets_v2` shares this table, but codex retired
  // it in 0.116.0 and the panel no longer manages it: turning on questions
  // must neither conjure it from the provider's `supports_websockets` (as the
  // writer once did on every patch) nor drop one the user still has.
  it("neither adds nor drops the retired websocket feature key", () => {
    const toml = [
      'model_provider = "codeg"',
      "",
      "[model_providers.codeg]",
      'base_url = "https://example.test/v1"',
      "supports_websockets = true",
    ].join("\n")
    const result = patchCodexConfigTomlText(toml, {
      defaultModeRequestUserInput: true,
    })
    expect(
      (parseTomlDocument(result) as { features?: Record<string, unknown> })
        .features
    ).toEqual({ [KEY]: true })
    expect(readsBackAs(result)).toBe(true)

    const handWritten = `${toml}\n\n[features]\nresponses_websockets_v2 = true\n`
    const kept = patchCodexConfigTomlText(handWritten, {
      defaultModeRequestUserInput: true,
    })
    expect(
      (parseTomlDocument(kept) as { features?: Record<string, unknown> })
        .features
    ).toEqual({ responses_websockets_v2: true, [KEY]: true })
  })
})

// Since codex 0.116.0 the WebSocket transport follows the active provider's
// `supports_websockets` alone; `[features].responses_websockets_v2` is a
// `Stage::Removed` no-op. The switch must read and write exactly that key.
describe("codex WebSocket switch follows supports_websockets alone", () => {
  function websocketsOf(configTomlText: string): boolean {
    return extractCodexImportantValues(configTomlText).supportsWebsockets
  }

  const BOUND = [
    'model_provider = "codeg"',
    "",
    "[model_providers.codeg]",
    'base_url = "https://example.test/v1"',
  ].join("\n")

  // The panel used to fall back to the feature key and show the switch on,
  // while codex — which ignores that key — kept talking HTTPS.
  it("reads off when only the retired feature key is set", () => {
    expect(
      websocketsOf(`${BOUND}\n\n[features]\nresponses_websockets_v2 = true\n`)
    ).toBe(false)
    expect(
      websocketsOf(
        'model = "gpt-5"\n\n[features]\nresponses_websockets_v2 = true\n'
      )
    ).toBe(false)
  })

  it("reads the active provider's key", () => {
    expect(websocketsOf(`${BOUND}\nsupports_websockets = true\n`)).toBe(true)
    expect(websocketsOf(`${BOUND}\nsupports_websockets = false\n`)).toBe(false)
    // Another provider's key is not the active one's.
    expect(
      websocketsOf(
        `${BOUND}\n\n[model_providers.other]\nsupports_websockets = true\n`
      )
    ).toBe(false)
  })

  it("writes only the provider key when switched on", () => {
    const on = patchCodexConfigTomlText(BOUND, {
      modelProvider: "codeg",
      supportsWebsockets: true,
    })
    expect(websocketsOf(on)).toBe(true)
    const parsed = parseTomlDocument(on) as {
      features?: unknown
      model_providers?: Record<string, Record<string, unknown>>
    }
    expect(parsed.model_providers?.codeg?.supports_websockets).toBe(true)
    expect(parsed.features).toBeUndefined()
  })

  // Absent is codex's default (`serde(default)` false), so "off" removes the
  // key like the other switches instead of pinning `= false`.
  it("removes the provider key when switched off", () => {
    const on = `${BOUND}\nsupports_websockets = true\n`
    const off = patchCodexConfigTomlText(on, {
      modelProvider: "codeg",
      supportsWebsockets: false,
    })
    expect(websocketsOf(off)).toBe(false)
    expect(off).not.toContain("supports_websockets")
  })

  // Cleaning the retired key is the obsolete-keys notice's job, not a side
  // effect of the switch.
  it("leaves a hand-written feature key alone in either direction", () => {
    const src = `${BOUND}\n\n[features]\nresponses_websockets_v2 = true\n`
    for (const supportsWebsockets of [true, false]) {
      const out = patchCodexConfigTomlText(src, {
        modelProvider: "codeg",
        supportsWebsockets,
      })
      expect(out).toContain("responses_websockets_v2 = true")
    }
  })

  it("is not touched by another switch", () => {
    const src = `${BOUND}\nsupports_websockets = true\n`
    const after = patchCodexConfigTomlText(src, {
      defaultModeRequestUserInput: true,
    })
    expect(websocketsOf(after)).toBe(true)
    expect(after).not.toContain("responses_websockets_v2")
  })

  // A header may carry a trailing comment. The provider writers matched
  // headers exactly, so they missed a commented provider header (and appended
  // a second `[model_providers.codeg]`, which TOML rejects) and a commented
  // NEXT header (and wrote the key into that other table).
  it("finds a provider header that carries a comment", () => {
    const src = [
      'model_provider = "codeg"',
      "",
      "[model_providers.codeg] # my gateway",
      'base_url = "https://example.test/v1"',
    ].join("\n")
    const on = patchCodexConfigTomlText(src, {
      modelProvider: "codeg",
      supportsWebsockets: true,
    })
    expect(() => parseTomlDocument(on)).not.toThrow()
    expect(on.match(/\[model_providers\.codeg\]/g)).toHaveLength(1)
    expect(websocketsOf(on)).toBe(true)
  })

  it("stops at a following header that carries a comment", () => {
    const src = [
      'model_provider = "codeg"',
      "",
      "[model_providers.codeg]",
      'base_url = "https://example.test/v1"',
      "",
      "[features] # flags",
      "default_mode_request_user_input = true",
    ].join("\n")
    const on = patchCodexConfigTomlText(src, {
      modelProvider: "codeg",
      supportsWebsockets: true,
    })
    const parsed = parseTomlDocument(on) as {
      features?: Record<string, unknown>
      model_providers?: Record<string, Record<string, unknown>>
    }
    expect(parsed.model_providers?.codeg?.supports_websockets).toBe(true)
    expect(parsed.features).toEqual({ default_mode_request_user_input: true })
  })
})

// A header- or key-shaped line inside a multi-line string is neither, so the
// scanners must reach the real structure and leave the string, closing
// delimiter included, alone.
describe("config.toml scanners skip multi-line string content", () => {
  it("reads the root key, not a look-alike in a later string", () => {
    const toml = [
      'model_provider = "relay"',
      'developer_instructions = """',
      'model_provider = "not-a-key"',
      '"""',
      "",
    ].join("\n")
    expect(extractCodexImportantValues(toml).modelProvider).toBe("relay")
  })

  const TOML = [
    'model_provider = "relay"',
    'developer_instructions = """',
    "[model_providers.relay] # example",
    'supports_websockets = true"""',
    "",
    "[model_providers.relay]",
    'name = "relay"',
    'wire_api = "responses"',
    'base_url = "https://relay.example/v1"',
    "supports_websockets = true",
    "",
  ].join("\n")
  const INSTRUCTIONS =
    "[model_providers.relay] # example\nsupports_websockets = true"

  type Doc = {
    developer_instructions?: string
    model_providers?: Record<string, Record<string, unknown>>
  }

  it("switches the real table off", () => {
    const off = parseTomlDocument(
      patchCodexConfigTomlText(TOML, { supportsWebsockets: false })
    ) as Doc
    expect(off.model_providers?.relay?.supports_websockets).toBeUndefined()
    expect(off.model_providers?.relay?.name).toBe("relay")
    expect(off.developer_instructions).toBe(INSTRUCTIONS)
  })
})

// A `[profiles.<name>]` may set its own model and provider, for that profile
// only.
describe("model and model_provider are read from the root table", () => {
  const TOML = [
    'model = "gpt-5.5"',
    'model_provider = "relay"',
    "",
    "[model_providers.relay]",
    'base_url = "https://relay.example/v1"',
    "",
    "[profiles.fast]",
    'model = "gpt-5.5-mini"',
    'model_provider = "other"',
    "",
  ].join("\n")

  it("ignores a profile's values", () => {
    const values = extractCodexImportantValues(TOML)
    expect(values.model).toBe("gpt-5.5")
    expect(values.modelProvider).toBe("relay")
    expect(values.apiBaseUrl).toBe("https://relay.example/v1")
  })

  // What the WebSocket switch does: it passes the provider it reads.
  it("keeps the root keys through the WebSocket switch", () => {
    const { modelProvider } = extractCodexImportantValues(TOML)
    const doc = parseTomlDocument(
      patchCodexConfigTomlText(TOML, {
        modelProvider,
        supportsWebsockets: true,
      })
    ) as {
      model?: string
      model_provider?: string
      model_providers?: Record<string, Record<string, unknown>>
    }
    expect(doc.model).toBe("gpt-5.5")
    expect(doc.model_provider).toBe("relay")
    expect(Object.keys(doc.model_providers ?? {})).toEqual(["relay"])
    expect(doc.model_providers?.relay?.supports_websockets).toBe(true)
  })
})

// Root `suppress_unstable_features_warning` — the key codex's own
// "Under-development features enabled" warning tells the user to set. It is a
// top-level `ConfigToml` field (codex-cli 0.170.0), so it must land in the
// ROOT table: written below a `[section]` header it would become that
// section's key and silence nothing.
describe("codex suppress_unstable_features_warning toggle", () => {
  const KEY = "suppress_unstable_features_warning"

  function readsBackAs(configTomlText: string): boolean {
    return extractCodexImportantValues(configTomlText)
      .suppressUnstableFeaturesWarning
  }

  function rootValue(configTomlText: string): unknown {
    return (parseTomlDocument(configTomlText) as Record<string, unknown>)[KEY]
  }

  it("is off for a config that never mentions it", () => {
    expect(readsBackAs("")).toBe(false)
    expect(readsBackAs('model = "gpt-5"')).toBe(false)
  })

  it("writes a root key and reads it straight back", () => {
    const on = patchCodexSuppressUnstableFeaturesWarning("", true)
    expect(rootValue(on)).toBe(true)
    expect(readsBackAs(on)).toBe(true)
  })

  it("stays in the root table when the file has sections", () => {
    const toml = [
      'model = "gpt-5"',
      "",
      "[features]",
      "default_mode_request_user_input = true",
      "",
      "[model_providers.codeg]",
      'base_url = "https://api.example/v1"',
    ].join("\n")
    const on = patchCodexSuppressUnstableFeaturesWarning(toml, true)
    const doc = parseTomlDocument(on) as {
      features: Record<string, unknown>
      model_providers: { codeg: Record<string, unknown> }
    }
    expect(doc[KEY as keyof typeof doc]).toBe(true)
    expect(doc.features).toEqual({ default_mode_request_user_input: true })
    expect(doc.model_providers.codeg).not.toHaveProperty(KEY)
    expect(readsBackAs(on)).toBe(true)
  })

  it("stays in the root table when the file opens with a section", () => {
    const toml = "[features]\ndefault_mode_request_user_input = true\n"
    const on = patchCodexSuppressUnstableFeaturesWarning(toml, true)
    expect(rootValue(on)).toBe(true)
    expect(
      (parseTomlDocument(on) as { features: Record<string, unknown> }).features
    ).toEqual({ default_mode_request_user_input: true })
    // On then off is a no-op: no separator line is left behind.
    expect(patchCodexSuppressUnstableFeaturesWarning(on, false)).toBe(toml)
  })

  it("does not duplicate the key when switched on twice", () => {
    const once = patchCodexSuppressUnstableFeaturesWarning(
      'model = "gpt-5"\n',
      true
    )
    const twice = patchCodexSuppressUnstableFeaturesWarning(once, true)
    expect(twice).toBe(once)
    expect(() => parseTomlDocument(twice)).not.toThrow()
  })

  it("flips a hand-written false instead of adding a second line", () => {
    const on = patchCodexSuppressUnstableFeaturesWarning(
      `${KEY} = false\nmodel = "gpt-5"\n`,
      true
    )
    expect(on.match(new RegExp(KEY, "g"))).toHaveLength(1)
    expect(rootValue(on)).toBe(true)
  })

  it("removes the key when switched off and leaves the rest alone", () => {
    const toml = `model = "gpt-5"\n${KEY} = true\n\n[features]\ndefault_mode_request_user_input = true\n`
    const off = patchCodexSuppressUnstableFeaturesWarning(toml, false)
    expect(off).not.toContain(KEY)
    expect(off).toContain("default_mode_request_user_input = true")
    expect(readsBackAs(off)).toBe(false)
  })

  // `"x" = true` and `'x' = true` are the same TOML key as `x = true`. Missing
  // them showed the switch off, and switching it on appended a bare duplicate
  // that made the whole save fail to parse.
  it("treats a quoted spelling as the same key", () => {
    for (const spelling of [`"${KEY}"`, `'${KEY}'`]) {
      const toml = `model = "gpt-5"\n${spelling} = true\n`
      expect(readsBackAs(toml)).toBe(true)
      const on = patchCodexSuppressUnstableFeaturesWarning(
        toml.replace("= true", "= false"),
        true
      )
      expect(() => parseTomlDocument(on)).not.toThrow()
      expect(rootValue(on)).toBe(true)
      const off = patchCodexSuppressUnstableFeaturesWarning(toml, false)
      expect(off).not.toContain(KEY)
    }
  })

  // A quoted key containing a dot is ONE key, not the dotted path.
  it("does not read a quoted dotted key as a dotted path", () => {
    const toml = `"features.default_mode_request_user_input" = true\n`
    expect(extractCodexImportantValues(toml).defaultModeRequestUserInput).toBe(
      false
    )
  })

  it("reads a value with a comment hard against it", () => {
    expect(readsBackAs(`${KEY} = true# quiet\n`)).toBe(true)
    const off = patchCodexSuppressUnstableFeaturesWarning(
      `${KEY} = true# quiet\n`,
      false
    )
    expect(off).not.toContain(KEY)
  })

  // patchCodexConfigTomlText re-serializes `model` on every call; this switch
  // must not go through it and touch a line the user did not ask to change.
  it("leaves every other line byte-for-byte as written", () => {
    const toml = [
      '  model = "\\U00000067pt-5"  # escaped on purpose  ',
      "",
      "[features]",
      "default_mode_request_user_input = true",
      "",
    ].join("\n")
    const on = patchCodexSuppressUnstableFeaturesWarning(toml, true)
    expect(on.split("\n").filter((line) => !line.includes(KEY))).toEqual(
      toml.split("\n")
    )
    expect(rootValue(on)).toBe(true)
    expect(patchCodexSuppressUnstableFeaturesWarning(on, false)).toBe(toml)
  })

  it("keeps CRLF line endings", () => {
    const toml = 'model = "gpt-5"\r\n\r\n[features]\r\nx = true\r\n'
    const on = patchCodexSuppressUnstableFeaturesWarning(toml, true)
    expect(on.replace(/\r\n/g, "")).not.toContain("\n")
    expect(rootValue(on)).toBe(true)
    expect(patchCodexSuppressUnstableFeaturesWarning(on, false)).toBe(toml)
  })

  it("reads a comment holding a Unicode line separator", () => {
    const toml = `${KEY} = true # a\u2028b\n`
    expect(readsBackAs(toml)).toBe(true)
    expect(
      patchCodexSuppressUnstableFeaturesWarning(toml, false)
    ).not.toContain(KEY)
  })

  // Under `[profiles.x]` the key applies to that profile only, and inside any
  // other table it is not the root key at all; the writer never edits either,
  // so reading them would show a value no save could clear.
  it("ignores the same key outside the root table", () => {
    expect(readsBackAs(`[profiles.fast]\n${KEY} = true\n`)).toBe(false)
    expect(readsBackAs(`[features]\n${KEY} = true\n`)).toBe(false)
  })
})

describe("codex's context window and auto-compact threshold", () => {
  const PROFILE = "[profiles.small]\nmodel_context_window = 128000\n"

  it("are the root keys, not a profile's", () => {
    expect(codexContextLimitsOf(PROFILE)).toEqual({
      contextWindow: null,
      autoCompactAt: null,
    })
    const toml = [
      "model_context_window = 1_000_000",
      "model_auto_compact_token_limit = 800000 # mine",
      PROFILE,
    ].join("\n")
    expect(codexContextLimitsOf(toml)).toEqual({
      contextWindow: 1000000,
      autoCompactAt: 800000,
    })
  })

  it("are set and taken out one by one", () => {
    const large = setCodexContextLimit(PROFILE, "contextWindow", 1000000)
    const both = setCodexContextLimit(large, "autoCompactAt", 800000)
    expect(parseTomlDocument(both)).toEqual({
      model_context_window: 1000000,
      model_auto_compact_token_limit: 800000,
      profiles: { small: { model_context_window: 128000 } },
    })
    expect(setCodexContextLimit(both, "autoCompactAt", null)).toBe(large)
    expect(setCodexContextLimit(large, "contextWindow", null)).toBe(PROFILE)
  })

  it.each([
    ["", null],
    ["  ", null],
    ["800000", 800000],
    [" 800,000 ", 800000],
    ["800_000", 800000],
    ["800 000", 800000],
    ["0", undefined],
    ["-5", undefined],
    ["1.5", undefined],
    ["800k", undefined],
    [",", undefined],
    ["9".repeat(30), undefined],
  ])("take %j as typed for %j", (text, tokens) => {
    expect(parseCodexTokens(text)).toBe(tokens)
  })
})
