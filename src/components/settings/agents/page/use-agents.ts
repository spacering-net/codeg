"use client"

// The agents and every write to them. A setting is saved the moment it is
// changed: the page shows the new value at once, the writes of one agent run
// one after another, and once they are done the agents are read again.
//
// A write starts from what is stored when its turn comes, never from what the
// page shows: that may include the change of another write that then fails.

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  acpListAgents,
  acpReorderAgents,
  acpUpdateAgentConfig,
  acpUpdateAgentEnv,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { setCustomAgentDisplay } from "@/lib/custom-agents"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import type { AcpAgentInfo, AgentType } from "@/lib/types"

import { sortAgents, withOrder } from "./agent-row"

const AGENTS_UPDATED_EVENT = "app://acp-agents-updated"

export type AgentConfigParams = Parameters<typeof acpUpdateAgentConfig>[1]

/** Variables to set; `null` removes one. */
export type EnvPatch = Record<string, string | null>

export function applyEnvPatch(
  env: Record<string, string>,
  patch: EnvPatch
): Record<string, string> {
  const next = { ...env }
  for (const [key, value] of Object.entries(patch)) {
    const trimmed = value?.trim() ?? ""
    if (trimmed === "") delete next[key]
    else next[key] = trimmed
  }
  return next
}

/** What an agent holds once a change of it is stored. */
type Known = (agent: AcpAgentInfo) => Partial<AcpAgentInfo>

/** One change of an agent's files. */
export interface ConfigChange {
  params?: AgentConfigParams
  /** Variables that change with them; they are stored first. */
  env?: EnvPatch
  /** What the page shows of the agent until it is read again. */
  known?: Partial<AcpAgentInfo>
}

/**
 * The writes a section makes. Each rejects when it failed, after the page
 * went back to what is stored. What a write is given to work with is the
 * agent as it is stored when its turn comes; it is asked before that too, for
 * what the page shows meanwhile. `eager` is `false` for a text field, which
 * keeps what was typed until it is stored.
 */
export interface AgentWrites {
  /** Sets or removes these variables of the agent; the others stay. */
  writeEnv: (
    agentType: AgentType,
    patch: EnvPatch,
    eager?: boolean
  ) => Promise<void>
  /** Replaces all of them, by a text that was typed. */
  replaceEnv: (
    agentType: AgentType,
    env: Record<string, string>
  ) => Promise<void>
  /** Writes the agent's own files; `null`: there is nothing to write. */
  writeConfig: (
    agentType: AgentType,
    change: (agent: AcpAgentInfo) => ConfigChange | null,
    eager?: boolean
  ) => Promise<void>
  /** Any other write to the agent; answers how many running sessions keep
   *  what they started with. */
  write: (
    agentType: AgentType,
    work: (agent: AcpAgentInfo) => Promise<number | void>,
    known?: Known,
    eager?: boolean
  ) => Promise<void>
  /** Waits for a write and says so when it failed: for the settings that
   *  have no place of their own for an error. */
  save: (pending: Promise<void>) => Promise<boolean>
}

export interface AgentsState extends AgentWrites {
  /** In their order. */
  agents: AcpAgentInfo[]
  loading: boolean
  /** Why they could not be read; those there were stay. */
  error: string | null
  refresh: () => Promise<void>
  /** Takes what is known of an agent without reading it again. */
  update: (agentType: AgentType, known: Partial<AcpAgentInfo>) => void
  setEnabled: (agentType: AgentType, enabled: boolean) => Promise<void>
  /** Puts these first, in this order; the others follow as they were. */
  setOrder: (order: AgentType[]) => Promise<void>
}

const nothingKnown: Known = () => ({})

/** A change that can't be made (the file can't be read) shows nothing: its
 *  write says why. */
function ifKnown(agent: AcpAgentInfo, known: Known): Partial<AcpAgentInfo> {
  try {
    return known(agent)
  } catch {
    return {}
  }
}

export function useAgents(): AgentsState {
  const t = useTranslations("AcpAgentSettings")
  const [agents, setAgents] = useState<AcpAgentInfo[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)

  // The agents as they were last read, with what was written since. What is
  // shown is these with the changes on their way on top: one that fails is
  // gone again by not being there any more.
  const stored = useRef<AcpAgentInfo[]>([])
  const pending = useRef<{ agentType: AgentType; known: Known }[]>([])
  // The order asked for last, until it is stored.
  const wantedOrder = useRef<AgentType[] | null>(null)
  const show = useCallback(() => {
    const shown = stored.current.map((agent) =>
      pending.current
        .filter(({ agentType }) => agentType === agent.agent_type)
        .reduce(
          (held, { known }) => ({ ...held, ...ifKnown(held, known) }),
          agent
        )
    )
    setAgents(
      wantedOrder.current ? withOrder(shown, wantedOrder.current) : shown
    )
  }, [])

  const alive = useRef(true)
  // Counted up whenever a write starts or ends: an answer that was on its way
  // meanwhile may be older than what the page shows.
  const changes = useRef(0)
  const writing = useRef(0)
  const reading = useRef(0)

  const refresh = useCallback(async () => {
    reading.current += 1
    const request = reading.current
    const seen = changes.current
    try {
      const next = await acpListAgents()
      if (!alive.current || request !== reading.current) return
      // Read again once the last write is done.
      if (seen !== changes.current || writing.current > 0) return
      stored.current = sortAgents(next)
      show()
      // The names and icons the rest of the window shows custom agents with.
      setCustomAgentDisplay(
        next.map((agent) => ({
          agentType: agent.agent_type,
          name: agent.name,
          iconUrl: agent.icon_url,
        }))
      )
      setError(null)
    } catch (err) {
      if (!alive.current || request !== reading.current) return
      setError(toErrorMessage(err))
    }
    setLoading(false)
  }, [show])

  useEffect(() => {
    alive.current = true
    // eslint-disable-next-line react-hooks/set-state-in-effect -- the first read; its state is set when it answers
    void refresh()
    let off: (() => void) | undefined
    let gone = false
    subscribe<unknown>(AGENTS_UPDATED_EVENT, () => void refresh())
      .then((unsubscribe) => {
        if (gone) unsubscribe()
        else off = unsubscribe
      })
      .catch((err) => {
        console.warn("[Settings] agents subscription failed:", err)
      })
    const offReconnect = onTransportReconnect(() => void refresh())
    return () => {
      gone = true
      offReconnect?.()
      alive.current = false
      off?.()
    }
  }, [refresh])

  const update = useCallback(
    (agentType: AgentType, known: Partial<AcpAgentInfo>) => {
      stored.current = stored.current.map((agent) =>
        agent.agent_type === agentType ? { ...agent, ...known } : agent
      )
      show()
    },
    [show]
  )

  // Running sessions keep what they started with: one notice for a burst of
  // saves, not one for each.
  const affected = useRef<{
    count: number
    timer: ReturnType<typeof setTimeout> | null
  }>({ count: 0, timer: null })
  const reportAffected = useCallback(
    (count: number) => {
      const held = affected.current
      held.count = Math.max(held.count, count)
      if (held.timer) clearTimeout(held.timer)
      held.timer = setTimeout(() => {
        const most = affected.current.count
        affected.current = { count: 0, timer: null }
        if (most > 0) {
          toast.info(t("toasts.affectedRunningSessions", { count: most }))
        }
      }, 150)
    },
    [t]
  )

  const begin = useCallback(() => {
    changes.current += 1
    writing.current += 1
  }, [])
  const finish = useCallback(() => {
    changes.current += 1
    writing.current -= 1
    if (writing.current === 0) void refresh()
  }, [refresh])

  const queues = useRef(new Map<AgentType, Promise<void>>())
  const write = useCallback(
    (
      agentType: AgentType,
      work: (agent: AcpAgentInfo) => Promise<number | void>,
      known: Known = nothingKnown,
      eager = true
    ): Promise<void> => {
      const change = { agentType, known }
      begin()
      if (eager) {
        pending.current = [...pending.current, change]
        show()
      }
      const before = queues.current.get(agentType) ?? Promise.resolve()
      const running = before.then(async () => {
        try {
          const agent = (await acpListAgents()).find(
            (one) => one.agent_type === agentType
          )
          // It was removed meanwhile.
          if (!agent) return
          update(agentType, agent)
          const count = await work(agent)
          update(agentType, known(agent))
          if (typeof count === "number") reportAffected(count)
        } finally {
          pending.current = pending.current.filter((one) => one !== change)
          show()
          finish()
        }
      })
      // The next write runs whether this one failed or not.
      queues.current.set(
        agentType,
        running.catch(() => {})
      )
      return running
    },
    [begin, finish, reportAffected, show, update]
  )

  /** Stores the agent's switch and variables. */
  const writeRow = useCallback(
    (agentType: AgentType, known: Known, eager: boolean) =>
      write(
        agentType,
        (agent) => {
          const { enabled, env } = { ...agent, ...known(agent) }
          return acpUpdateAgentEnv(agentType, { enabled, env })
        },
        known,
        eager
      ),
    [write]
  )

  const replaceEnv = useCallback(
    (agentType: AgentType, env: Record<string, string>) =>
      writeRow(agentType, () => ({ env }), false),
    [writeRow]
  )

  const writeEnv = useCallback(
    (agentType: AgentType, patch: EnvPatch, eager = true) =>
      writeRow(
        agentType,
        (agent) => ({ env: applyEnvPatch(agent.env, patch) }),
        eager
      ),
    [writeRow]
  )

  const setEnabled = useCallback(
    (agentType: AgentType, enabled: boolean) =>
      writeRow(agentType, () => ({ enabled }), true),
    [writeRow]
  )

  const writeConfig = useCallback(
    (
      agentType: AgentType,
      change: (agent: AcpAgentInfo) => ConfigChange | null,
      eager = true
    ) =>
      write(
        agentType,
        async (agent) => {
          const next = change(agent)
          const byEnv = next?.env
            ? await acpUpdateAgentEnv(agentType, {
                enabled: agent.enabled,
                env: applyEnvPatch(agent.env, next.env),
              })
            : 0
          const byFiles = next?.params
            ? await acpUpdateAgentConfig(agentType, next.params)
            : 0
          return Math.max(byEnv, byFiles)
        },
        (agent) => {
          const next = change(agent)
          return {
            ...next?.known,
            ...(next?.env ? { env: applyEnvPatch(agent.env, next.env) } : {}),
          }
        },
        eager
      ),
    [write]
  )

  // One request at a time: of the orders asked for while one is on its way,
  // only the last is sent, and none can arrive after a later one.
  const ordering = useRef<Promise<void> | null>(null)
  const setOrder = useCallback(
    (order: AgentType[]) => {
      const send = async () => {
        begin()
        try {
          let asked = wantedOrder.current
          while (asked) {
            const next = withOrder(stored.current, asked)
            try {
              await acpReorderAgents(next.map((agent) => agent.agent_type))
              stored.current = withOrder(stored.current, asked)
            } catch (err) {
              // Another order is sent next: this one isn't missed.
              if (wantedOrder.current === asked) {
                toast.error(t("toasts.saveAgentOrderFailed"), {
                  description: toErrorMessage(err),
                })
              }
            }
            if (wantedOrder.current === asked) wantedOrder.current = null
            asked = wantedOrder.current
          }
          show()
        } finally {
          ordering.current = null
          finish()
        }
      }
      wantedOrder.current = order
      show()
      ordering.current ??= send()
      return ordering.current
    },
    [begin, finish, show, t]
  )

  const save = useCallback(
    async (pending: Promise<void>) => {
      try {
        await pending
        return true
      } catch (err) {
        console.error("[Settings] save failed:", err)
        toast.error(t("saves.failed"), { description: toErrorMessage(err) })
        return false
      }
    },
    [t]
  )

  return useMemo(
    () => ({
      agents,
      loading,
      error,
      refresh,
      update,
      write,
      writeEnv,
      replaceEnv,
      writeConfig,
      save,
      setEnabled,
      setOrder,
    }),
    [
      agents,
      loading,
      error,
      refresh,
      update,
      write,
      writeEnv,
      replaceEnv,
      writeConfig,
      save,
      setEnabled,
      setOrder,
    ]
  )
}

/** What the sections of the open agent work with. */
export interface AgentPage extends AgentWrites {
  agent: AcpAgentInfo
  refresh: () => Promise<void>
}

const AgentPageContext = createContext<AgentPage | null>(null)

export const AgentPageProvider = AgentPageContext.Provider

/** The agent whose settings these are, and the writes to it. */
export function useAgentPage(): AgentPage {
  const page = useContext(AgentPageContext)
  if (!page) throw new Error("useAgentPage: no agent's page around it")
  return page
}
