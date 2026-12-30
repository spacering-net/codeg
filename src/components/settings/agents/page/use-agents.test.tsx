import { act, renderHook, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { toast } from "sonner"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import {
  acpListAgents,
  acpReorderAgents,
  acpUpdateAgentConfig,
  acpUpdateAgentEnv,
} from "@/lib/api"
import type { AcpAgentInfo, AgentType } from "@/lib/types"

import { agentInfo } from "./test-fixtures"
import { useAgents } from "./use-agents"

vi.mock("@/lib/api", () => ({
  acpListAgents: vi.fn(),
  acpReorderAgents: vi.fn(),
  acpUpdateAgentConfig: vi.fn(),
  acpUpdateAgentEnv: vi.fn(),
}))
const events = vi.hoisted(() => ({ updated: () => {}, back: () => {} }))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(async (_event: string, handler: () => void) => {
    events.updated = handler
    return () => {}
  }),
  onTransportReconnect: (callback: () => void) => {
    events.back = callback
    return () => {}
  },
}))
vi.mock("sonner", () => ({ toast: { error: vi.fn(), info: vi.fn() } }))

/** What the backend has. */
let stored: AcpAgentInfo[] = []

function store(agentType: AgentType, known: Partial<AcpAgentInfo>) {
  stored = stored.map((agent) =>
    agent.agent_type === agentType ? { ...agent, ...known } : agent
  )
}
const storedOf = (agentType: AgentType) =>
  stored.find((agent) => agent.agent_type === agentType)

function wrapper({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {children}
    </NextIntlClientProvider>
  )
}

async function start() {
  const view = renderHook(() => useAgents(), { wrapper })
  await waitFor(() => expect(view.result.current.loading).toBe(false))
  return view
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (error: Error) => void
  const promise = new Promise<T>((done, fail) => {
    resolve = done
    reject = fail
  })
  return { promise, resolve, reject }
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.spyOn(console, "error").mockImplementation(() => {})
  stored = [
    agentInfo({ agent_type: "codex", sort_order: 1, env: { A: "1" } }),
    agentInfo({ agent_type: "gemini", sort_order: 0, env: { B: "1" } }),
  ]
  vi.mocked(acpListAgents).mockImplementation(async () => stored)
  vi.mocked(acpReorderAgents).mockImplementation(async (order) => {
    order.forEach((type, index) => store(type, { sort_order: index }))
  })
  vi.mocked(acpUpdateAgentConfig).mockResolvedValue(0)
  vi.mocked(acpUpdateAgentEnv).mockImplementation(async (type, params) => {
    store(type, params)
    return 0
  })
})

describe("reading the agents", () => {
  it("has them in their order, and reads them again when they change", async () => {
    const { result } = await start()
    expect(result.current.agents.map((agent) => agent.agent_type)).toEqual([
      "gemini",
      "codex",
    ])

    stored = stored.map((agent) => ({ ...agent, enabled: false }))
    act(() => events.updated())
    await waitFor(() => expect(result.current.agents[0].enabled).toBe(false))
  })

  it("reads them again once a lost connection is back", async () => {
    const { result } = await start()
    store("gemini", { installed_version: "2.0.0" })
    act(() => events.back())
    await waitFor(() =>
      expect(result.current.agents[0].installed_version).toBe("2.0.0")
    )
  })

  it("keeps what it had when they can't be read", async () => {
    const { result } = await start()
    vi.mocked(acpListAgents).mockRejectedValueOnce(new Error("no answer"))
    await act(() => result.current.refresh())
    expect(result.current.error).toContain("no answer")
    expect(result.current.agents).toHaveLength(2)

    await act(() => result.current.refresh())
    expect(result.current.error).toBeNull()
  })
})

describe("a write", () => {
  /** The next one is stored once `open` is called. */
  function holdEnv() {
    const gate = deferred<void>()
    vi.mocked(acpUpdateAgentEnv).mockImplementationOnce(
      async (type, params) => {
        await gate.promise
        store(type, params)
        return 0
      }
    )
    return gate
  }

  it("is shown at once, and stores the whole row", async () => {
    const { result } = await start()
    const gate = holdEnv()
    let done!: Promise<void>
    act(() => {
      done = result.current.writeEnv("gemini", { C: " 2 ", B: null })
    })
    expect(result.current.agents[0].env).toEqual({ C: "2" })

    await act(async () => {
      gate.resolve()
      await done
    })
    expect(acpUpdateAgentEnv).toHaveBeenCalledWith("gemini", {
      enabled: true,
      env: { C: "2" },
    })
    expect(result.current.agents[0].env).toEqual({ C: "2" })
  })

  it("waits to be shown when it is a text's", async () => {
    const { result } = await start()
    const gate = holdEnv()
    let done!: Promise<void>
    act(() => {
      done = result.current.writeEnv("gemini", { C: "2" }, false)
    })
    expect(result.current.agents[0].env).toEqual({ B: "1" })
    await act(async () => {
      gate.resolve()
      await done
    })
    expect(result.current.agents[0].env).toEqual({ B: "1", C: "2" })
  })

  it("runs after the one before it, and sends what both changed", async () => {
    const { result } = await start()
    const gate = holdEnv()
    let done!: Promise<unknown>
    act(() => {
      done = Promise.all([
        result.current.writeEnv("gemini", { C: "2" }, false),
        result.current.setEnabled("gemini", false),
      ])
    })
    await waitFor(() => expect(acpUpdateAgentEnv).toHaveBeenCalledTimes(1))
    await act(async () => {
      gate.resolve()
      await done
    })
    expect(acpUpdateAgentEnv).toHaveBeenLastCalledWith("gemini", {
      enabled: false,
      env: { B: "1", C: "2" },
    })
  })

  it("leaves out what a failed one before it had shown", async () => {
    const { result } = await start()
    const gate = holdEnv()
    let turbo!: Promise<void>
    let telemetry!: Promise<void>
    act(() => {
      turbo = result.current.writeEnv("gemini", { TURBO: "1" })
      telemetry = result.current.writeEnv("gemini", { TELEMETRY: "0" })
    })
    expect(result.current.agents[0].env).toEqual({
      B: "1",
      TURBO: "1",
      TELEMETRY: "0",
    })
    await waitFor(() => expect(acpUpdateAgentEnv).toHaveBeenCalledTimes(1))
    await act(async () => {
      gate.reject(new Error("disk full"))
      await expect(turbo).rejects.toThrow("disk full")
      await telemetry
    })
    expect(storedOf("gemini")?.env).toEqual({ B: "1", TELEMETRY: "0" })
    expect(result.current.agents[0].env).toEqual({ B: "1", TELEMETRY: "0" })
  })

  it("changes the text the one before it left", async () => {
    const { result } = await start()
    // The backend works the sandbox's change into the file itself.
    vi.mocked(acpUpdateAgentConfig).mockImplementation(async (type, params) => {
      store(type, {
        codex_config_toml: params.codex_sandbox
          ? 'sandbox_mode = "read-only"'
          : (params.codex_config_toml ?? null),
      })
      return 0
    })
    store("codex", { codex_config_toml: 'sandbox_mode = "danger-full-access"' })
    await act(async () => {
      await Promise.all([
        result.current.writeConfig("codex", () => ({
          params: { codex_sandbox: { sandboxMode: "read-only" } },
        })),
        result.current.writeConfig("codex", (now) => ({
          params: { codex_config_toml: `${now.codex_config_toml}\nweb = true` },
        })),
      ])
    })
    expect(storedOf("codex")?.codex_config_toml).toBe(
      'sandbox_mode = "read-only"\nweb = true'
    )
  })

  it("stores the variables of a change before its files", async () => {
    const { result } = await start()
    await act(() =>
      result.current.writeConfig("gemini", () => ({
        env: { C: "2" },
        params: { config_json: "{}" },
      }))
    )
    expect(storedOf("gemini")?.env).toEqual({ B: "1", C: "2" })
    const [env] = vi.mocked(acpUpdateAgentEnv).mock.invocationCallOrder
    const [files] = vi.mocked(acpUpdateAgentConfig).mock.invocationCallOrder
    expect(env).toBeLessThan(files)
  })

  it("sends nothing where there is nothing to change, or it can't be made", async () => {
    const { result } = await start()
    await act(() => result.current.writeConfig("gemini", () => null))
    await act(async () => {
      await expect(
        result.current.writeConfig("gemini", () => {
          throw new Error("unreadable")
        })
      ).rejects.toThrow("unreadable")
    })
    expect(acpUpdateAgentConfig).not.toHaveBeenCalled()
    expect(acpUpdateAgentEnv).not.toHaveBeenCalled()
  })

  it("is not undone by an answer that was on its way", async () => {
    const { result } = await start()
    const older = deferred<AcpAgentInfo[]>()
    vi.mocked(acpListAgents).mockReturnValueOnce(older.promise)
    const before = stored
    act(() => events.updated())
    await act(() => result.current.setEnabled("gemini", false))
    await act(async () => older.resolve(before))
    expect(result.current.agents[0].enabled).toBe(false)
  })

  it("goes back to what is stored when it fails, and says so", async () => {
    const { result } = await start()
    vi.mocked(acpUpdateAgentEnv).mockRejectedValueOnce(new Error("disk full"))
    let ok: boolean | undefined
    await act(async () => {
      ok = await result.current.save(
        result.current.writeEnv("gemini", { B: "2" })
      )
    })
    expect(ok).toBe(false)
    expect(toast.error).toHaveBeenCalledWith(
      enMessages.AcpAgentSettings.saves.failed,
      { description: expect.stringContaining("disk full") }
    )
    await waitFor(() =>
      expect(result.current.agents[0].env).toEqual({ B: "1" })
    )
  })

  it("doesn't hold up the next one when it fails", async () => {
    const { result } = await start()
    vi.mocked(acpUpdateAgentConfig).mockRejectedValueOnce(new Error("no"))
    await act(async () => {
      const failed = result.current.writeConfig("gemini", () => ({
        params: { config_json: "{}" },
      }))
      const next = result.current.setEnabled("gemini", false)
      await expect(failed).rejects.toThrow("no")
      await next
    })
    expect(acpUpdateAgentEnv).toHaveBeenCalledTimes(1)
  })

  it("says once how many running sessions a burst of them left as they were", async () => {
    const { result } = await start()
    vi.mocked(acpUpdateAgentEnv).mockResolvedValueOnce(1).mockResolvedValue(3)
    await act(async () => {
      await result.current.writeEnv("gemini", { C: "1" })
      await result.current.writeEnv("gemini", { C: "2" })
    })
    await waitFor(() => expect(toast.info).toHaveBeenCalledTimes(1))
    expect(vi.mocked(toast.info).mock.calls[0][0]).toContain("3")
  })
})

describe("setOrder", () => {
  it("stores the whole order, the agents not named after the others", async () => {
    const { result } = await start()
    await act(() => result.current.setOrder(["codex"]))
    expect(acpReorderAgents).toHaveBeenCalledWith(["codex", "gemini"])
  })

  it("reads the order again when it could not be stored", async () => {
    const { result } = await start()
    vi.mocked(acpReorderAgents).mockRejectedValueOnce(new Error("no"))
    await act(() => result.current.setOrder(["codex", "gemini"]))
    expect(toast.error).toHaveBeenCalled()
    await waitFor(() =>
      expect(result.current.agents[0].agent_type).toBe("gemini")
    )
  })

  describe("asked for several times at once", () => {
    const FIRST: AgentType[] = ["codex", "gemini", "claude_code"]
    const LAST: AgentType[] = ["claude_code", "gemini", "codex"]

    /** Three orders, the first of them still on its way. */
    async function askThree() {
      stored = [
        ...stored,
        agentInfo({ agent_type: "claude_code", sort_order: 2 }),
      ]
      const view = await start()
      const first = deferred<void>()
      vi.mocked(acpReorderAgents).mockReturnValueOnce(first.promise)
      let done!: Promise<unknown>
      act(() => {
        const { setOrder } = view.result.current
        done = Promise.all([
          setOrder(FIRST),
          setOrder(["claude_code", "codex", "gemini"]),
          setOrder(LAST),
        ])
      })
      const shown = () =>
        view.result.current.agents.map((agent) => agent.agent_type)
      return { first, done, shown }
    }

    it("sends one at a time, and of those that waited only the last", async () => {
      const { first, done, shown } = await askThree()
      expect(shown()).toEqual(LAST)
      expect(vi.mocked(acpReorderAgents).mock.calls).toEqual([[FIRST]])

      await act(async () => {
        first.resolve()
        await done
      })
      expect(vi.mocked(acpReorderAgents).mock.calls).toEqual([[FIRST], [LAST]])
      expect(shown()).toEqual(LAST)
    })

    it("says nothing of one that failed with another behind it", async () => {
      const { first, done, shown } = await askThree()
      await act(async () => {
        first.reject(new Error("no"))
        await done
      })
      expect(toast.error).not.toHaveBeenCalled()
      expect(shown()).toEqual(LAST)
    })
  })
})
