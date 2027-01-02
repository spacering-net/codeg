// Codeg's extension for Pi, loaded with `-e` by Codeg's Pi driver
// (`drivers::pi::extension`). It does two things:
//
// It registers the MCP servers Codeg hands the session, Codeg's own under the
// name "codeg", so their tools are declared to the model like any other tool
// (`mcp__codeg__*`). They come from the CODEG_PI_MCP variable: a JSON object
// of `mcpServers` entries by name (`{ command, args, env, timeout }` or
// `{ url, headers }`), `timeout` being the seconds one call may take.
//
// It limits the session to one model provider, when CODEG_PI_SOURCE
// (`drivers::pi::source`) names one: a provider set up in Codeg, whose
// definition is in there and whose key is in CODEG_PI_KEY, or one of Pi's own.
//
// Without a variable the extension leaves that part of Pi as it is. The
// variables carry a session token and a key: they are never printed, and they
// are removed from the environment once read, so the commands the agent runs
// don't inherit them.
//
// Codeg writes this file; changes to it are overwritten.

import * as piAi from "@earendil-works/pi-ai"
import type {
  ExtensionAPI,
  McpServerConfig,
  ProviderConfig,
} from "@earendil-works/pi-coding-agent"

const CONFIG_VAR = "CODEG_PI_MCP"
const SOURCE_VAR = "CODEG_PI_SOURCE"
const KEY_VAR = "CODEG_PI_KEY"

/** Where the servers stay once read, for a reload of the extension. */
const STASH_KEY = "__codegPiMcpServers"
/** The same for the provider and its key. */
const SOURCE_STASH_KEY = "__codegPiSource"

type Servers = Record<string, unknown>

type Model = NonNullable<ProviderConfig["models"]>[number]

/** What CODEG_PI_SOURCE holds, and the key. */
interface Source {
  /** The id of the one provider the session may use. */
  only: string
  name: string
  /** A provider set up in Codeg; none for one of Pi's own. */
  provider?: {
    api: string
    baseUrl: string
    models: { id: string; name?: string; contextWindow?: number }[]
  } | null
  key: string
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

/** The servers to register: read from the variable once per process. */
function readServers(problems: string[]): Servers {
  const shared = globalThis as Record<string, unknown>
  const stashed = shared[STASH_KEY]
  if (isRecord(stashed)) {
    return stashed
  }
  const raw = process.env[CONFIG_VAR]
  delete process.env[CONFIG_VAR]
  let servers: Servers = {}
  if (raw) {
    try {
      const parsed: unknown = JSON.parse(raw)
      if (isRecord(parsed)) {
        servers = parsed
      } else {
        problems.push("the MCP server list is not a JSON object")
      }
    } catch {
      // Not the parser's message: it may quote the token.
      problems.push("the MCP server list is not valid JSON")
    }
  }
  shared[STASH_KEY] = servers
  return servers
}

/** The provider to limit the session to: read once per process. */
function readSource(problems: string[]): Source | undefined {
  const shared = globalThis as Record<string, unknown>
  const stashed = shared[SOURCE_STASH_KEY]
  if (isRecord(stashed)) {
    return stashed as unknown as Source
  }
  const raw = process.env[SOURCE_VAR]
  const key = process.env[KEY_VAR] ?? ""
  delete process.env[SOURCE_VAR]
  delete process.env[KEY_VAR]
  if (!raw) {
    return undefined
  }
  try {
    const source = { ...(JSON.parse(raw) as Source), key }
    shared[SOURCE_STASH_KEY] = source
    return source
  } catch {
    problems.push("the model provider is not valid JSON")
    return undefined
  }
}

/** The chat models Pi ships with; none when this Pi has no such list. */
function builtInModels(): Model[] {
  try {
    return piAi
      .getProviders()
      .flatMap((provider) => piAi.getModels(provider) as unknown as Model[])
  } catch {
    return []
  }
}

/**
 * What goes for a model wherever it runs, of what Pi knows about it at another
 * service: what it needs and what it refuses. What that service offers on top
 * ("supports…: true") and how it words things, this one may not take.
 */
function compatElsewhere(api: string, model?: Model): Model["compat"] {
  const kept = Object.entries(model?.compat ?? {}).filter(
    ([name, value]) =>
      value === false ||
      name === "forceAdaptiveThinking" ||
      name.startsWith("requires")
  )
  return {
    ...Object.fromEntries(kept),
    // An older Pi gives the prompt of a model that thinks this role anywhere,
    // and few services but OpenAI's own know it. All of them know "system".
    ...(api === "openai-completions" ? { supportsDeveloperRole: false } : {}),
  } as Model["compat"]
}

/**
 * The provider's models, each with what Pi knows about the model of that id:
 * how to ask it to think, how much it can answer, whether it sees images. How
 * to ask belongs to the format, so a model Pi only knows in another one gives
 * its sizes alone. A model that isn't known to think isn't asked to: a service
 * that doesn't know the question refuses the whole request.
 */
function describe(
  provider: NonNullable<Source["provider"]>,
  known: Model[]
): Model[] {
  return provider.models.map((model) => {
    const same = known.filter((entry) => entry.id === model.id)
    const alike = same.filter((entry) => entry.api === provider.api)
    const here = alike.find((entry) => entry.baseUrl === provider.baseUrl)
    const found = here ?? alike[0]
    const sizes = found ?? same[0]
    return {
      reasoning: false,
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      ...found,
      id: model.id,
      name: model.name ?? found?.name ?? model.id,
      input: sizes?.input ?? ["text", "image"],
      contextWindow: model.contextWindow ?? sizes?.contextWindow ?? 128000,
      maxTokens: sizes?.maxTokens ?? 16384,
      compat: here ? here.compat : compatElsewhere(provider.api, found),
      // Those of the service Pi knows it from.
      baseUrl: undefined,
      headers: undefined,
    } as Model
  })
}

/** Limit the session to `source`'s provider. */
function limitTo(pi: ExtensionAPI, source: Source) {
  const { only, name, provider, key } = source
  if (provider) {
    pi.registerProvider(only, {
      name,
      baseUrl: provider.baseUrl,
      api: provider.api as ProviderConfig["api"],
      // Pi reads a leading "!" as a command and "$" as a variable.
      apiKey: key.replace(/\$/g, "$$$$").replace(/^!/, "$!"),
      models: describe(provider, builtInModels()),
    })
  }
  pi.on("session_start", async (_event, ctx) => {
    const others = new Set(
      ctx.modelRegistry
        .getAll()
        .map((model) => model.provider)
        .filter((id) => id !== only)
    )
    for (const id of others) {
      pi.registerProvider(id, { models: [] })
    }
    // Pi drops them from what it offers in the background. A session that
    // starts without waiting for it can still offer them.
    await ctx.modelRegistry.refresh({ allowNetwork: false })
  })
}

export default function codeg(pi: ExtensionAPI) {
  const problems: string[] = []
  const source = readSource(problems)
  if (source) {
    limitTo(pi, source)
  }
  const servers = readServers(problems)
  for (const [name, entry] of Object.entries(servers)) {
    if (!isRecord(entry)) {
      problems.push(`MCP server "${name}" has no configuration`)
      continue
    }
    const config = { ...entry, exposure: "direct" } as McpServerConfig
    try {
      pi.registerMcpServer(name, config)
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error)
      problems.push(`MCP server "${name}" was not registered: ${message}`)
    }
  }
  if (problems.length > 0) {
    pi.on("session_start", async (_event, ctx) => {
      for (const problem of problems) {
        ctx.ui.notify(`Codeg: ${problem}`, "warning")
      }
    })
  }
}
