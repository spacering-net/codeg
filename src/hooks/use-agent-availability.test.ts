import { act, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  needsSignIn,
  notInstalled,
  ready,
  readinessFor,
} from "@/components/agents/readiness-row/test-fixtures"
import type { ReadinessSnapshot } from "@/lib/agent-contract"
import type { AcpAgentInfo } from "@/lib/types"

vi.mock("next-intl", () => ({
  useTranslations: () => (key: string) => key,
}))

const registry = vi.hoisted(() => ({ agents: [] as AcpAgentInfo[] }))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({ agents: registry.agents, fresh: true }),
}))

const backend = vi.hoisted(() => ({
  list: vi.fn<() => Promise<ReadinessSnapshot[]>>(),
  refresh: vi.fn<(instance?: string) => Promise<ReadinessSnapshot[]>>(),
  changed: null as ((snapshot: ReadinessSnapshot) => void) | null,
  reconnected: null as (() => void) | null,
  stopped: vi.fn(),
}))
vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: () => backend.list(),
  refreshAgentReadiness: (instance?: string) => backend.refresh(instance),
  subscribeAgentReadiness: (
    listener: (snapshot: ReadinessSnapshot) => void
  ) => {
    backend.changed = listener
    return backend.stopped
  },
}))
vi.mock("@/lib/platform", () => ({
  onTransportReconnect: (callback: () => void) => {
    backend.reconnected = callback
    return () => {}
  },
}))

import {
  resetAgentAvailability,
  useAgentAvailability,
  useAgentSnapshots,
  useNotInstalledAgents,
} from "./use-agent-availability"

function agent(
  agentType: string,
  overrides: Partial<AcpAgentInfo> = {}
): AcpAgentInfo {
  return {
    agent_type: agentType,
    enabled: true,
    available: true,
    installed_version: null,
    ...overrides,
  } as AcpAgentInfo
}

async function availability(agentType = "codex") {
  const view = renderHook(() => useAgentAvailability(agentType))
  await act(async () => {})
  return view
}

beforeEach(() => {
  registry.agents = [agent("codex")]
  backend.list.mockReset().mockResolvedValue([])
  backend.refresh.mockReset().mockResolvedValue([])
  backend.changed = null
  backend.reconnected = null
  resetAgentAvailability()
  backend.stopped.mockClear()
})

describe("useAgentAvailability", () => {
  it("lets an agent connect that was found without a version", async () => {
    backend.list.mockResolvedValue([{ ...ready("codex"), version: undefined }])
    const { result } = await availability()
    expect(result.current).toEqual({
      usable: true,
      notInstalled: false,
      noneEnabled: false,
      blockedMessage: null,
    })
  })

  it("says so of an agent that wasn't found, whatever version is listed", async () => {
    registry.agents = [agent("codex", { installed_version: "2.0.0" })]
    backend.list.mockResolvedValue([notInstalled("codex")])
    const { result } = await availability()
    expect(result.current.notInstalled).toBe(true)
    expect(result.current.blockedMessage).toBe("agentNotInstalled")
  })

  it("leaves everything else about it to the backend's answer", async () => {
    backend.list.mockResolvedValue([needsSignIn("codex")])
    const { result } = await availability()
    expect(result.current.notInstalled).toBe(false)
    expect(result.current.blockedMessage).toBeNull()
  })

  it("stops no agent as long as nothing is known", async () => {
    backend.list.mockRejectedValue(new Error("offline"))
    const { result } = await availability()
    expect(result.current.notInstalled).toBe(false)

    // Known once the link is back.
    backend.list.mockResolvedValue([notInstalled("codex")])
    await act(async () => backend.reconnected?.())
    expect(result.current.notInstalled).toBe(true)
  })

  it("follows an install, and keeps its answer while it is looked at again", async () => {
    backend.list.mockResolvedValue([notInstalled("codex")])
    const { result } = await availability()

    act(() => backend.changed?.(readinessFor("codex", "checking")))
    expect(result.current.notInstalled).toBe(true)
    backend.list.mockResolvedValue([readinessFor("codex", "checking")])
    await act(async () => backend.reconnected?.())
    expect(result.current.notInstalled).toBe(true)

    act(() => backend.changed?.(ready("codex")))
    expect(result.current.notInstalled).toBe(false)
  })

  it("keeps a change that came while the list was on its way", async () => {
    let answer: (list: ReadinessSnapshot[]) => void = () => {}
    backend.list.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    const { result } = await availability()
    act(() => backend.changed?.(ready("codex")))
    await act(async () => answer([notInstalled("codex")]))
    expect(result.current.notInstalled).toBe(false)
  })

  it("leaves one that is too old on another source to the backend", async () => {
    backend.list.mockResolvedValue([
      notInstalled("codex"),
      {
        ...notInstalled("codex@work"),
        launch: { type: "blocked", reason: "too_old" },
        fix: "use_managed",
      },
    ])
    const { result } = await availability()
    expect(result.current.notInstalled).toBe(false)
  })

  it("still says so when installing it failed", async () => {
    backend.list.mockResolvedValue([
      {
        ...notInstalled("codex"),
        install: { type: "failed", log: "npm ERR!" },
      },
    ])
    const { result } = await availability()
    expect(result.current.notInstalled).toBe(true)
  })
})

describe("coming back to the window", () => {
  let now = 1_000_000
  beforeEach(() => {
    vi.spyOn(Date, "now").mockImplementation(() => now)
  })
  afterEach(() => vi.restoreAllMocks())

  const focus = () =>
    act(async () => void window.dispatchEvent(new Event("focus")))

  it("has a missing agent looked for again, and takes what is found", async () => {
    backend.list.mockResolvedValue([
      notInstalled("codex"),
      notInstalled("gemini"),
    ])
    const { result } = await availability()
    expect(backend.refresh).not.toHaveBeenCalled()

    // Installed in a terminal meanwhile.
    backend.refresh.mockImplementation(async (instance) => {
      backend.changed?.(readinessFor("codex", "checking"))
      return [ready(instance ?? "")]
    })
    await focus()
    expect(backend.refresh.mock.calls).toEqual([["codex"]])
    expect(result.current.notInstalled).toBe(false)

    // Found: nothing more to ask.
    now += 60_000
    await focus()
    expect(backend.refresh).toHaveBeenCalledTimes(1)
  })

  it("holds a draft back until every source has its answer", async () => {
    backend.list.mockResolvedValue([
      notInstalled("codex@work"),
      notInstalled("codex"),
    ])
    const { result } = await availability()
    const answers = new Map<string, () => void>()
    backend.refresh.mockImplementation(
      (instance = "") =>
        new Promise((resolve) =>
          answers.set(instance, () => resolve([ready(instance)]))
        )
    )
    await focus()
    expect([...answers.keys()]).toEqual(["codex@work", "codex"])

    // The backend would still take the first for missing, and pick this one.
    act(() => backend.changed?.(ready("codex")))
    await act(async () => answers.get("codex")?.())
    expect(result.current.notInstalled).toBe(true)

    await act(async () => answers.get("codex@work")?.())
    expect(result.current.notInstalled).toBe(false)
  })

  it("asks once for every surface, and only every few seconds", async () => {
    backend.list.mockResolvedValue([notInstalled("codex")])
    backend.refresh.mockRejectedValue(new Error("offline"))
    const { result } = await availability()
    await availability()

    await focus()
    now += 1000
    await focus()
    expect(backend.refresh).toHaveBeenCalledTimes(1)

    now += 10_000
    await focus()
    expect(backend.refresh).toHaveBeenCalledTimes(2)
    // What was found before stands.
    expect(result.current.notInstalled).toBe(true)
  })

  it.each(["too_old", "needs_runtime"] as const)(
    "has one that is there, but %s, looked at again",
    async (reason) => {
      backend.list.mockResolvedValue([
        {
          ...notInstalled("codex"),
          launch: { type: "blocked", reason },
          version: "0.1.0",
        },
      ])
      backend.refresh.mockResolvedValue([ready("codex")])
      const { result } = await availability()

      await focus()
      expect(backend.refresh.mock.calls).toEqual([["codex"]])
      expect(result.current.notInstalled).toBe(false)

      now += 60_000
      await focus()
      expect(backend.refresh).toHaveBeenCalledTimes(1)
    }
  )

  it("asks nothing about an agent that is there", async () => {
    backend.list.mockResolvedValue([needsSignIn("codex"), notInstalled("pi")])
    await availability()
    await focus()
    expect(backend.refresh).not.toHaveBeenCalled()
  })
})

describe("useNotInstalledAgents", () => {
  it("lists an agent only if none of its sources has it", async () => {
    backend.list.mockResolvedValue([
      notInstalled("codex"),
      needsSignIn("codex@work"),
      notInstalled("gemini"),
      ready("claude_code"),
    ])
    const { result } = renderHook(() => useNotInstalledAgents())
    await act(async () => {})
    expect(result.current).toEqual(["gemini"])
  })

  it("reads once for every surface, and stops following after the last", async () => {
    const first = renderHook(() => useNotInstalledAgents())
    const second = renderHook(() => useNotInstalledAgents())
    await act(async () => {})
    expect(backend.list).toHaveBeenCalledTimes(1)

    first.unmount()
    expect(backend.stopped).not.toHaveBeenCalled()
    second.unmount()
    expect(backend.stopped).toHaveBeenCalledTimes(1)
  })
})

describe("useAgentSnapshots", () => {
  it("follows what is done to an agent while it is looked at again", async () => {
    const upgrading = { type: "installing", upgrading: true } as const
    backend.list.mockResolvedValue([{ ...ready("gemini"), install: upgrading }])
    const { result } = renderHook(() => useAgentSnapshots())
    await act(async () => {})
    expect(result.current[0]?.install).toEqual(upgrading)

    // Upgraded: what was found before stands until it was looked at.
    act(() => backend.changed?.(readinessFor("gemini", "checking")))
    expect(result.current).toEqual([ready("gemini")])
  })
})
