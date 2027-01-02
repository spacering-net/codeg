import { act, renderHook } from "@testing-library/react"
import { useSyncExternalStore } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const backend = vi.hoisted(() => ({ key: "local" }))
vi.mock("@/lib/backend-storage-key", () => ({
  backendStorageKey: () => backend.key,
}))

import {
  getKnownAgentOptions,
  knownStartIn,
  MAX_STORED_CHARS,
  rememberAgentOptions,
  resetKnownAgentOptionsForTest,
  subscribeKnownAgentOptions,
} from "@/lib/known-agent-options"
import type { ComposerConfigOption } from "@/lib/session-settings"
import type { PromptCapabilitiesInfo } from "@/lib/types"

const PREFIX = "codeg:agent-options:"
const keyOf = (agentType: string, source: string) =>
  PREFIX + JSON.stringify([2, backend.key, agentType, source])

// A clock that ticks per read keeps the order of use deterministic.
let clock = 0
beforeEach(() => {
  localStorage.clear()
  resetKnownAgentOptionsForTest()
  backend.key = "local"
  clock = 1_000
  vi.spyOn(Date, "now").mockImplementation(() => (clock += 1))
})

afterEach(() => {
  vi.restoreAllMocks()
})

function select(
  id: string,
  current: string,
  values: string[],
  more: Partial<ComposerConfigOption> = {}
): ComposerConfigOption {
  return {
    id,
    name: id,
    kind: {
      type: "select",
      current_value: current,
      options: values.map((value) => ({ value, name: value })),
      groups: [],
    },
    ...more,
  }
}

const offering = (...options: ComposerConfigOption[]) => ({
  modes: [],
  options,
})
const startedIn = (folder: string | null, model: string) => ({
  folder,
  values: { mode: null, options: { model } },
})

/** The models an agent is known to offer. */
function modelsOf(agentType: "claude_code" | "codex", source: string | null) {
  const model = getKnownAgentOptions(agentType, source)?.options[0]
  return model?.kind.type === "select"
    ? model.kind.options.map((option) => option.value)
    : null
}

describe("rememberAgentOptions", () => {
  it("keeps what each source of an agent offers apart, and each backend's", () => {
    const remember = (source: string, model: string) =>
      rememberAgentOptions(
        "codex",
        source,
        offering(select("model", model, [model]))
      )
    remember("codex", "gpt-6")
    remember("codex@work", "glm-6")
    expect(modelsOf("codex", "codex")).toEqual(["gpt-6"])
    expect(modelsOf("codex", "codex@work")).toEqual(["glm-6"])
    expect(modelsOf("claude_code", "codex")).toBeNull()

    backend.key = "remote-https%3A%2F%2Fother"
    expect(modelsOf("codex", "codex")).toBeNull()
    remember("codex", "gpt-5")
    expect(modelsOf("codex", "codex")).toEqual(["gpt-5"])
    backend.key = "local"
    expect(modelsOf("codex", "codex")).toEqual(["gpt-6"])
  })

  it("keeps the list, not what the session was set to or held up by", () => {
    rememberAgentOptions("codex", "codex", {
      modes: [{ id: "auto", name: "Auto", description: null }],
      options: [
        select("model", "gpt-6", ["gpt-6"], { lock: "models_loading" }),
        {
          id: "fast",
          name: "Fast",
          kind: { type: "boolean", current_value: true },
        },
      ],
    })
    const known = getKnownAgentOptions("codex", "codex")
    expect(known?.modes).toEqual([
      { id: "auto", name: "Auto", description: null },
    ])
    expect(known?.options.map((option) => option.kind.current_value)).toEqual([
      "",
      false,
    ])
    expect(known?.options[0]).not.toHaveProperty("lock")
  })

  it("keeps what the agent takes in a message until a session says otherwise", () => {
    const offer = (prompt?: PromptCapabilitiesInfo) => {
      rememberAgentOptions("codex", "codex", { ...offering(), prompt })
      // Read back as after a restart.
      resetKnownAgentOptionsForTest()
      return getKnownAgentOptions("codex", "codex")?.prompt
    }
    const images = { image: true, audio: false, embedded_context: false }
    expect(offer()).toBeNull()
    expect(offer(images)).toEqual(images)
    expect(offer()).toEqual(images)
    expect(offer({ ...images, image: false })).toMatchObject({ image: false })
  })

  it("keeps an option the last session lacked, beside what it had", () => {
    const effort = select("effort", "high", ["low", "high"])
    rememberAgentOptions(
      "codex",
      "codex",
      offering(select("model", "gpt-6", ["gpt-6", "mini"]), effort)
    )
    rememberAgentOptions(
      "codex",
      "codex",
      offering(select("model", "mini", ["gpt-6", "mini"]))
    )
    const known = getKnownAgentOptions("codex", "codex")
    expect(known?.options.map((option) => option.id)).toEqual(["model"])
    expect(known?.others.map((option) => option.id)).toEqual(["effort"])

    rememberAgentOptions("codex", "codex", offering(effort))
    const next = getKnownAgentOptions("codex", "codex")
    expect(next?.options.map((option) => option.id)).toEqual(["effort"])
    expect(next?.others.map((option) => option.id)).toEqual(["model"])
  })

  it("tells the readers of a change only, and hands them the same list till then", () => {
    const listener = vi.fn()
    const unsubscribe = subscribeKnownAgentOptions(listener)
    const remember = (current: string, ...models: string[]) =>
      rememberAgentOptions(
        "codex",
        "codex",
        offering(select("model", current, models))
      )
    remember("gpt-6", "gpt-6", "mini")
    expect(listener).toHaveBeenCalledTimes(1)
    const known = getKnownAgentOptions("codex", "codex")

    // Another session of it, set to another model.
    remember("mini", "gpt-6", "mini")
    expect(listener).toHaveBeenCalledTimes(1)
    expect(getKnownAgentOptions("codex", "codex")).toBe(known)

    // Its CLI was updated.
    remember("gpt-6", "gpt-6", "gpt-6.2")
    expect(listener).toHaveBeenCalledTimes(2)
    expect(modelsOf("codex", "codex")).toEqual(["gpt-6", "gpt-6.2"])
    unsubscribe()
  })

  it("drops the ones used least recently when there are too many", () => {
    const description = "x".repeat(Math.ceil(MAX_STORED_CHARS / 2.5))
    const remember = (source: string) =>
      rememberAgentOptions(
        "codex",
        source,
        offering(select("model", "m", ["m"], { description }))
      )
    remember("codex")
    remember("codex@a")
    // Used again, an hour on: now `codex@a` is the older one.
    clock += 60 * 60 * 1000
    remember("codex")
    remember("codex@b")

    resetKnownAgentOptionsForTest()
    expect(modelsOf("codex", "codex")).toEqual(["m"])
    expect(modelsOf("codex", "codex@a")).toBeNull()
    expect(modelsOf("codex", "codex@b")).toEqual(["m"])
  })
})

describe("getKnownAgentOptions", () => {
  it("goes by the source the last new conversation began on when none is named", () => {
    const model = (id: string) => offering(select("model", id, [id]))
    rememberAgentOptions("codex", "codex", model("own"))
    // No new conversation began on it: nothing says one would.
    expect(getKnownAgentOptions("codex", null)).toBeNull()

    rememberAgentOptions("codex", "codex", model("own"), startedIn("/a", "own"))
    rememberAgentOptions(
      "codex",
      "codex@work",
      model("work"),
      startedIn("/a", "work")
    )
    expect(modelsOf("codex", null)).toEqual(["work"])
    // An old conversation on the other one changes nothing about that.
    rememberAgentOptions("codex", "codex", model("own.2"))
    expect(modelsOf("codex", null)).toEqual(["work"])
    expect(getKnownAgentOptions("claude_code", null)).toBeNull()
  })

  it("is still there after a restart", () => {
    rememberAgentOptions(
      "codex",
      "codex",
      offering(select("model", "gpt-6", ["gpt-6"])),
      startedIn("/a", "gpt-6")
    )
    const known = getKnownAgentOptions("codex", "codex")
    resetKnownAgentOptionsForTest()
    expect(getKnownAgentOptions("codex", null)).toEqual(known)
  })

  it("takes what it can't read as nothing remembered", () => {
    const good = {
      at: 1,
      startedAt: 1,
      modes: [],
      options: [select("model", "", ["gpt-6"])],
      others: [],
      starts: [],
      prompt: null,
    }
    const damaged: unknown[] = [
      "{",
      null,
      [],
      { ...good, at: "1" },
      { ...good, options: [{ id: "model" }] },
      { ...good, options: [{ ...good.options[0], kind: { type: "color" } }] },
      { ...good, starts: [{ folder: 1, values: { mode: null, options: {} } }] },
      { ...good, starts: undefined },
      { ...good, prompt: { image: "yes" } },
    ]
    damaged.forEach((value, index) => {
      localStorage.setItem(
        keyOf("codex", `codex@${index}`),
        typeof value === "string" ? value : JSON.stringify(value)
      )
    })
    localStorage.setItem(keyOf("codex", "codex"), JSON.stringify(good))
    // Another version of the app's.
    localStorage.setItem(
      PREFIX + JSON.stringify([1, "local", "claude_code", "claude_code"]),
      JSON.stringify(good)
    )
    resetKnownAgentOptionsForTest()

    expect(modelsOf("codex", "codex")).toEqual(["gpt-6"])
    damaged.forEach((_, index) => {
      expect(getKnownAgentOptions("codex", `codex@${index}`)).toBeNull()
    })
    expect(getKnownAgentOptions("claude_code", "claude_code")).toBeNull()
  })

  it("follows what another window of the app learns", () => {
    rememberAgentOptions(
      "codex",
      "codex",
      offering(select("model", "gpt-6", ["gpt-6"]))
    )
    const { result } = renderHook(() =>
      useSyncExternalStore(subscribeKnownAgentOptions, () =>
        getKnownAgentOptions("codex", "codex")
      )
    )
    const key = keyOf("codex", "codex")
    const stored = JSON.parse(localStorage.getItem(key)!)
    act(() => {
      const newValue = JSON.stringify({
        ...stored,
        at: stored.at + 1,
        options: [select("model", "", ["gpt-6", "gpt-6.2"])],
      })
      localStorage.setItem(key, newValue)
      window.dispatchEvent(new StorageEvent("storage", { key, newValue }))
    })
    expect(result.current?.options).toEqual([
      select("model", "", ["gpt-6", "gpt-6.2"]),
    ])
  })
})

describe("knownStartIn", () => {
  it("is the folder's own, else the last one anywhere", () => {
    const model = offering(select("model", "a", ["a", "b"]))
    rememberAgentOptions("codex", "codex", model, startedIn("/a", "a"))
    rememberAgentOptions("codex", "codex", model, startedIn("/b", "b"))
    const known = getKnownAgentOptions("codex", "codex")!
    expect(knownStartIn(known, "/a")?.options).toEqual({ model: "a" })
    expect(knownStartIn(known, "/b")?.options).toEqual({ model: "b" })
    expect(knownStartIn(known, null)?.options).toEqual({ model: "b" })
  })

  it("is nothing when no new conversation has been seen", () => {
    rememberAgentOptions("codex", "codex", offering())
    const known = getKnownAgentOptions("codex", "codex")!
    expect(knownStartIn(known, "/a")).toBeNull()
  })
})
