"use client"

import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import type {
  AgentSwitchView,
  ComposerAgentPicker,
} from "@/components/chat/settings-agent-rail"
import { useNotInstalledAgents } from "@/hooks/use-agent-availability"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
} from "@/lib/agent-contract"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { parseSourceError, whyNotSwitched } from "@/lib/source-error"
import type { AgentType, DbConversationSummary } from "@/lib/types"
import {
  readAgentOptions,
  standingPick,
  useConversationSourceStore,
  type AgentPickChange,
  type PickAgentInput,
} from "@/stores/conversation-source-store"

import { BusyQuestion } from "./busy-question"
import { useAgentToSetUp } from "./use-agent-to-set-up"
import { useIsSubAgent, type NextAgentSource } from "./use-composer-source"
import {
  useConversationAgents,
  type ConversationAgents,
  type PendingAgent,
} from "./use-conversation-agents"

export interface UseAgentSwitchOptions {
  /** The conversation's row; `null` for a draft, whose agent is picked
   *  otherwise. */
  conversationId: number | null
  /** The agent its row names, or the draft's. */
  rowAgent: AgentType
  /** The row as the open conversation loaded it, for one the workspace list
   *  doesn't carry (an ask). */
  loadedRow: Pick<DbConversationSummary, "kind"> | null | undefined
  /** Its folder; `null` for a chat without one. */
  folderId: number | null
}

/** What becomes of a message that couldn't take the conversation along. */
export interface RefusedMessage {
  /** Sends it once more: the user agreed to what stood in its way, and it goes
   *  where it was to go. */
  again: () => void
  /** It stands unsent, with the reason. */
  giveUp: () => void
}

/** Whether what a message was refused with is about going to another agent:
 *  then what is to be asked is asked, and the message is dealt with. */
export type TakesRefusal = (error: unknown, message: RefusedMessage) => boolean

export interface AgentSwitch extends Pick<
  ConversationAgents,
  "composerAgent" | "sessionAgent" | "pending"
> {
  /** Which source of the agent picked the next message goes to; `null` while
   *  none is picked. */
  nextAgent: NextAgentSource | null
  /** The agents down the side of the settings of an open conversation, and
   *  what is shown beside them. */
  picker: Pick<
    ComposerAgentPicker,
    "onSelect" | "locked" | "followsParent" | "next"
  >
  /** The pick is on its way to the backend, or an answer is awaited, the
   *  user's or on what the agent begins with: nothing goes out by itself. */
  held: boolean
  /** One of them is told, and settled, in the settings: the mode of the agent
   *  picked, or that it couldn't be read. */
  waitsInSettings: boolean
  /** Opens the settings at the agent picked. */
  openSettings: () => void
  /** Takes a press of send while something has to be known or said first;
   *  absent otherwise. The message stays in the composer, and `send` runs once
   *  by itself when it turns out that there is nothing to say. */
  onSendHeld: ((send: () => void) => void) | undefined
  /** Called as a message is sent, for what it may be refused with. */
  trackSend: () => TakesRefusal
  /** Rendered once by the surface: the question, and what an agent is set up
   *  with. */
  dialogs: ReactNode
}

/** An agent picked for the next message. */
type Picked = Pick<PendingAgent, "agent" | "instance" | "start">
type Target = Pick<Picked, "agent" | "instance">

/** What a pick begins with, as far as its mode goes. */
function startOf({ agent, start }: Picked): string {
  return JSON.stringify([agent, start?.mode, start?.unlisted_ok === true])
}

/** Whether a message goes to the same one. Right after a pick its source may
 *  not be known yet. */
function sameTarget(a: Target, b: Target): boolean {
  return (
    a.agent === b.agent &&
    (!a.instance || !b.instance || a.instance === b.instance)
  )
}

const NOTHING = () => {}

/**
 * Going on with another agent from the next message on: picked in the
 * composer's settings as a new conversation's is, with what has to be asked or
 * put right first.
 */
export function useAgentSwitch({
  conversationId,
  rowAgent,
  loadedRow,
  folderId,
}: UseAgentSwitchOptions): AgentSwitch {
  const t = useTranslations("SourceMenu")
  const agents = useConversationAgents(conversationId, rowAgent)
  const { composerAgent, sessionAgent, pending, options, readOptions } = agents
  const saving = useConversationSourceStore(
    (s) => conversationId !== null && s.wishes[conversationId] !== undefined
  )
  const followsParent = useIsSubAgent(conversationId, loadedRow)
  const notInstalled = useNotInstalledAgents()

  // One that can't be used as it is, clicked: shown, not picked.
  const [shown, setShown] = useState<AgentType | null>(null)
  const [panel, setPanel] = useState<AgentSwitchView["panel"]>(null)
  const [question, setQuestion] = useState<{
    agent: AgentType
    tasks: readonly string[]
  } | null>(null)
  // The mode an agent began in that nobody had agreed to, and for what start.
  const [refused, setRefused] = useState<{
    start: string
    mode: string | null
  } | null>(null)

  const latest = useRef({ agents, notInstalled })
  useEffect(() => {
    latest.current = { agents, notInstalled }
  })
  /** The agent picked as of now, rendered or not. */
  const target = useCallback((): Picked | null => {
    const pick = conversationId === null ? null : standingPick(conversationId)
    if (!pick?.agent || pick.agent === latest.current.agents.sessionAgent) {
      return null
    }
    const { agent, instance, start } = pick
    return { agent, instance: instance ?? null, start: start ?? null }
  }, [conversationId])

  const closePanel = useCallback(() => setPanel({ open: false }), [])
  const openSettings = useCallback(() => {
    setShown(null)
    setPanel({ open: true })
    readOptions()
  }, [readOptions])

  // Who waits for the answer to the question.
  const asker = useRef<((mayStop: boolean) => void) | null>(null)
  const answer = useCallback((mayStop: boolean) => {
    const told = asker.current
    asker.current = null
    setQuestion(null)
    told?.(mayStop)
  }, [])
  // Once the surface is gone nobody can answer any more: that is a no.
  const mounted = useRef(false)
  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
      answer(false)
    }
  }, [answer])
  /** Asks whether the work in the background may end. */
  const ask = useCallback(
    (agent: AgentType, tasks: readonly string[]) =>
      new Promise<boolean>((resolve) => {
        if (!mounted.current) {
          resolve(false)
          return
        }
        answer(false)
        asker.current = resolve
        setQuestion({ agent, tasks })
        closePanel()
      }),
    [answer, closePanel]
  )

  const tellFailure = useCallback(
    (agent: AgentType, error: unknown) => {
      toast.error(t("failed", { name: getAgentLabel(agent) }), {
        description: whyNotSwitched(error) ?? toErrorMessage(error),
      })
    },
    [t]
  )

  // What came of an earlier click shows nothing over a later one.
  const clicks = useRef(0)
  const pickAgent = useCallback(
    async (input: PickAgentInput): Promise<boolean> => {
      clicks.current += 1
      const click = clicks.current
      setShown(null)
      let how = await latest.current.agents.pick(input)
      if (how.type === "busy") {
        if (!(await ask(input.agent, how.tasks))) return false
        const agreed = { ...input, stopBackgroundWork: true }
        how = await latest.current.agents.pick(agreed)
      }
      if (how.type === "failed") tellFailure(input.agent, how.error)
      if (how.type === "not_ready" && click === clicks.current) {
        setShown(input.agent)
      }
      return how.type === "picked"
    },
    [ask, tellFailure]
  )
  // The pick being made, the user's answer to its question included.
  const going = useRef<{ to: Picked; went: Promise<boolean> } | null>(null)
  /** Resolves to whether the next message goes there. */
  const go = useCallback(
    (input: PickAgentInput) => {
      const { agent, instance = null } = input
      const mine = {
        to: { agent, instance, start: null },
        went: pickAgent(input),
      }
      going.current = mine
      void mine.went.then(() => {
        if (going.current === mine) going.current = null
      })
      return mine.went
    },
    [pickAgent]
  )

  const select = useCallback(
    (agent: AgentType) => {
      const { agents: now, notInstalled: missing } = latest.current
      const option = now.options?.agents?.find((one) => one.agent === agent)
      if (agent === now.composerAgent) {
        clicks.current += 1
        setShown(null)
      } else if (
        agent !== now.sessionAgent &&
        (missing.includes(agent) || (option && !option.instance))
      ) {
        clicks.current += 1
        setShown(agent)
      } else {
        void go({ agent })
      }
    },
    [go]
  )

  const goTo = useCallback(
    (instance: AgentInstanceId) => {
      const agent = parseAgentInstanceId(instance)?.kind
      if (agent) void go({ agent, instance })
    },
    [go]
  )

  /** The work in the background may end for the agent picked, if the user says
   *  so while it still is. */
  const stopFor = useCallback(
    async (to: Picked, tasks: readonly string[]) => {
      if (!(await ask(to.agent, tasks))) return false
      // Another window may have picked another one meanwhile.
      const now = target()
      if (!now || !sameTarget(now, to)) return false
      return go({
        agent: to.agent,
        instance: to.instance ?? undefined,
        stopBackgroundWork: true,
      })
    },
    [ask, go, target]
  )

  const agree = useCallback(
    (mode: string | null) => {
      const { pending: to, change } = latest.current.agents
      const agreed: AgentPickChange = mode
        ? { mode, unlistedOk: true }
        : { unlistedOk: true }
      if (!to) return
      void (async () => {
        let how = await change(agreed)
        if (how.type === "busy") {
          if (!(await stopFor(to, how.tasks))) return
          how = await change(agreed)
        }
        if (how.type === "failed") tellFailure(to.agent, how.error)
      })()
    },
    [stopFor, tellFailure]
  )

  const trackSend = useCallback((): TakesRefusal => {
    const sentTo = target()
    /** Whether it still goes where it was sent. */
    const stands = (to: Picked | null) =>
      sentTo !== null && to !== null && sameTarget(to, sentTo)
    return (error, { again, giveUp }) => {
      const told = parseSourceError(error)
      if (!sentTo || !told) return false
      if (told.code === "source_busy") {
        void (async () => {
          // Sent while the pick was still on its way, it waits for the answer
          // that is asked for that.
          const made = going.current
          const to = made ? made.to : target()
          const goes =
            to !== null &&
            stands(to) &&
            (await (made ? made.went : stopFor(to, told.tasks)))
          if (goes && stands(target())) again()
          else giveUp()
        })()
        return true
      }
      if (told.code !== "source_not_switched") return false
      const { sessionAgent: from } = latest.current.agents
      // Another source of the agent it is with is told as ever.
      if (parseAgentInstanceId(told.to)?.kind === from) return false
      giveUp()
      const to = target()
      if (to && stands(to) && told.why === "mode") {
        setRefused({ start: startOf(to), mode: told.mode ?? null })
        openSettings()
      }
      return true
    }
  }, [openSettings, stopFor, target])

  const began =
    pending !== null && refused?.start === startOf(pending) ? refused : null
  const agreed = began === null && pending?.start?.unlisted_ok === true
  const asks =
    began !== null ||
    (pending?.option?.asks_mode === true && !pending.start?.mode)
  const asksMode = asks && !agreed
  const startedIn = began?.mode ?? null

  // Whether the user has to say something on the mode comes with what there is
  // to pick, which isn't read yet for a pick that was made earlier.
  const nextKind = pending?.agent ?? null
  const nextInstance = pending?.instance ?? pending?.option?.instance ?? null
  const unknown =
    pending !== null && !pending.option && !pending.start?.mode && !agreed
  const [unread, setUnread] = useState<AgentType | null>(null)
  const lookUp = useCallback(
    (agent: AgentType): Promise<void> => {
      const id = conversationId
      if (id === null) return Promise.resolve()
      return readAgentOptions(id).then(() => {
        const { agentOptions } = useConversationSourceStore.getState()
        const read = agentOptions[id]?.agents ?? []
        const found = read.some((option) => option.agent === agent)
        setUnread(found ? null : agent)
      })
    },
    [conversationId]
  )
  // Not before the pick is saved: what was read until then may not have it.
  const toRead = unknown && !saving ? nextKind : null
  useEffect(() => {
    if (toRead) void lookUp(toRead)
  }, [lookUp, toRead])
  const failed = toRead !== null && unread === toRead
  const [retrying, setRetrying] = useState(false)
  const retry = useCallback(() => {
    if (!nextKind) return
    setRetrying(true)
    void lookUp(nextKind).then(() => setRetrying(false))
  }, [lookUp, nextKind])
  const waitsInSettings = asksMode || failed

  // A press of send that came before it was known.
  const pressed = useRef<{
    to: Target
    goOn: (toSettings: boolean) => void
  } | null>(null)
  const sendOnceKnown = useCallback(
    (send: () => void) => {
      if (!nextKind) return
      pressed.current = {
        to: { agent: nextKind, instance: nextInstance },
        goOn: (toSettings) => (toSettings ? openSettings() : send()),
      }
    },
    [nextInstance, nextKind, openSettings]
  )
  const reading = unknown && !failed
  useEffect(() => {
    const press = pressed.current
    if (!press) return
    const { to } = press
    const same =
      nextKind !== null &&
      sameTarget(to, { agent: nextKind, instance: nextInstance })
    if (same && reading) {
      // Its source may only turn out after the press.
      to.instance ??= nextInstance
      return
    }
    pressed.current = null
    // For another agent or source by now, the user presses it again.
    if (same) press.goOn(waitsInSettings)
  }, [nextInstance, nextKind, reading, waitsInSettings])

  const nextAgent = useMemo<NextAgentSource | null>(
    () => (nextKind ? { instance: nextInstance, onPick: goTo } : null),
    [goTo, nextInstance, nextKind]
  )

  const setUp = useAgentToSetUp({
    agent: shown,
    fallback: sessionAgent,
    option:
      options === undefined
        ? undefined
        : (options?.agents?.find((one) => one.agent === shown) ?? null),
    readOptions,
    folderId,
    onUse: goTo,
    onLeave: closePanel,
  })
  const { ready, missing } = setUp
  const shownView = useMemo<AgentSwitchView["shown"]>(
    () =>
      shown && {
        agent: shown,
        missing,
        onSwitch: ready ? () => void go({ agent: shown }) : null,
      },
    [go, missing, ready, shown]
  )

  const pendingView = useMemo<AgentSwitchView["pending"]>(() => {
    if (!pending) return null
    const { option, instance } = pending
    // What goes along to one source needn't to another. And where nothing was
    // said yet, nothing has to.
    const carried =
      option?.carried === "native" ||
      (instance && instance !== option?.instance)
        ? null
        : (option?.carried ?? null)
    return {
      carried,
      mode: asks
        ? { startedIn, agreed, onAgree: () => agree(startedIn) }
        : null,
      unread: failed ? { retrying, onRetry: retry } : undefined,
    }
  }, [agree, agreed, asks, failed, pending, retry, retrying, startedIn])

  const notReady = useMemo(
    () =>
      (options?.agents ?? [])
        .filter((option) => !option.instance)
        .map((option) => option.agent),
    [options]
  )
  const onOpenChange = useCallback(
    (open: boolean) => {
      if (open) readOptions()
      else setShown(null)
    },
    [readOptions]
  )
  // One picked can be taken back, whatever could be read.
  const locked =
    conversationId === null ||
    followsParent ||
    (options === null && nextKind === null) ||
    options?.refused !== undefined
  const picker = useMemo<AgentSwitch["picker"]>(
    () => ({
      onSelect: select,
      locked,
      followsParent,
      next: {
        inUse: sessionAgent,
        notReady,
        shown: shownView,
        pending: pendingView,
        panel,
        onOpenChange,
      },
    }),
    [
      followsParent,
      locked,
      notReady,
      onOpenChange,
      panel,
      pendingView,
      select,
      sessionAgent,
      shownView,
    ]
  )

  const unsettled = agents.unsettled !== null
  return {
    composerAgent,
    sessionAgent,
    pending,
    nextAgent,
    picker,
    held: saving || asksMode || unknown || unsettled || question !== null,
    waitsInSettings,
    openSettings,
    // What became of the message before is asked over the composer.
    onSendHeld: waitsInSettings
      ? openSettings
      : unsettled
        ? NOTHING
        : unknown
          ? sendOnceKnown
          : undefined,
    trackSend,
    dialogs: (
      <>
        <BusyQuestion
          asked={
            question && {
              name: getAgentLabel(question.agent),
              tasks: question.tasks,
            }
          }
          onStop={() => answer(true)}
          onCancel={() => answer(false)}
        />
        {setUp.dialogs}
      </>
    ),
  }
}
