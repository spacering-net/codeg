"use client"

import { useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { useSourceName } from "@/components/agents/source-picker"
import {
  needsModel,
  SourceModelDialog,
  useConversationAgents,
} from "@/components/chat/source-menu"
import { billingOf } from "@/components/settings/agents/sources/source-view"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type ConversationStop,
  type SourceSummary,
  type StopAction,
  type StopAnswered,
} from "@/lib/agent-contract"
import { subscribeAgentSignIn } from "@/lib/api/agent-auth"
import { listAgentReadiness } from "@/lib/api/agent-readiness"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { findSource } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import {
  useConversationSource,
  type AgentPicked,
} from "@/stores/conversation-source-store"
import {
  answerConversationStop,
  useConversationStop,
  useConversationStopsStore,
} from "@/stores/conversation-stops-store"
import { useSources, useSourcesStore } from "@/stores/sources-store"

import type { ReadyAgent } from "./agent-options"
import { useSourceFixes } from "./source-fixes"
import {
  NOTHING_TICKED,
  StopCard,
  type StopChoice,
  type StopFix,
} from "./stop-card"
import { switchOptionOf } from "./switch-option"

/**
 * Whether what `stop` stopped on for want of a sign-in was signed in to since:
 * in a window that was closed meanwhile, in settings, on another device.
 */
function useSignedInSince(stop: ConversationStop | null): boolean {
  const [since, setSince] = useState<string | null>(null)
  const of = stop?.reason === "signed_out" ? stop.attempt_id : null
  const instance = stop?.instance
  useEffect(() => {
    if (of === null) return
    let live = true
    const isIn = () => {
      if (live) setSince(of)
    }
    // It reads signed out from the refusal on, until there is another login.
    listAgentReadiness().then(
      (list) => {
        const one = list.find((snapshot) => snapshot.instance === instance)
        if (one?.launch.type === "ready") isIn()
      },
      () => {}
    )
    const off = subscribeAgentSignIn((flow) => {
      if (flow.instance === instance && flow.phase === "succeeded") isIn()
    })
    return () => {
      live = false
      off()
    }
  }, [of, instance])
  return of !== null && since === of
}

/**
 * Over the composer of a conversation that is stopped (`StopCard`), and
 * nothing over any other. Each stop is answered once, by whichever device is
 * first.
 */
export function ConversationStopCard({
  conversationId,
  agentType,
  folderId,
  onAskMode,
}: {
  conversationId: number
  agentType: AgentType
  folderId: number | null
  /** Has the user pick the mode another agent starts in, where the settings
   *  of the next message are. Without it, those that need one aren't
   *  offered. */
  onAskMode?: (agent: AgentType) => void
}) {
  const t = useTranslations("StopCard")
  const tMenu = useTranslations("SourceMenu")
  const nameOf = useSourceName()
  const stop = useConversationStop(conversationId)
  const kind = (stop && parseAgentInstanceId(stop.instance)?.kind) ?? agentType
  const { kinds } = useSources(kind)
  const gone = useConversationSource(conversationId)?.gone
  const fixes = useSourceFixes(kind)
  const { options, readOptions, pending, pick, takeBack } =
    useConversationAgents(conversationId, agentType)
  const attemptId = stop?.attempt_id
  useEffect(() => {
    if (attemptId !== undefined) readOptions()
  }, [attemptId, readOptions])
  const signedIn = useSignedInSince(stop)
  const [answering, setAnswering] = useState<StopAction | null>(null)
  /** Of the attempt it was said about: the next stop is another matter. */
  const [failed, setFailed] = useState<{ of: string; why: string } | null>(null)
  /** One just added has neither the conversation's model nor one to use in
   *  its place. */
  const [asking, setAsking] = useState<{
    of: string
    action: Extract<StopAction, { type: "switch" }>
    choice: StopChoice
  } | null>(null)

  /** Put before the best offer, to be looked at with what goes there too. */
  const [front, setFront] = useState<{
    of: string
    to: AgentInstanceId
  } | null>(null)

  /** What was set or done besides, which nothing on screen shows. */
  const tell = (
    action: StopAction,
    choice: StopChoice,
    rest: readonly StopAnswered[],
    to: SourceSummary | null
  ) => {
    const name = action.type === "switch" ? nameOf(action.to) : ""
    if (choice.remember && action.type === "wait") {
      toast.success(t("saved.wait"))
    } else if (choice.remember && action.type === "switch") {
      const said = to?.auto_use
        ? t("saved.switch")
        : t("saved.switchAuto", { name })
      if (to && billingOf(to) === "metered") {
        toast.success(said, { description: t("saved.paid", { name }) })
      } else toast.success(said)
    }
    const done = rest.filter((one) => one.done).length
    if (done > 0) {
      toast.success(
        action.type === "switch"
          ? t("others.switched", { count: done, name })
          : action.type === "wait"
            ? t("others.waiting", { count: done })
            : t("others.goingOn", { count: done })
      )
    }
    const left = rest.filter((one) => one.error).length
    if (left > 0) toast.error(t("others.left", { count: left }))
  }

  /** Answers the attempt it is meant for. What a dialog was opened for may be
   *  over by the time it is done, and what stopped since is another matter. */
  const answer = async (of: string, action: StopAction, choice: StopChoice) => {
    const { open } = useConversationStopsStore.getState()
    if (open[conversationId]?.attempt_id !== of) return
    const fail = (why: string) => setFailed({ of, why })
    // As it was before: the answer may turn its automatic use on.
    const { kinds: held } = useSourcesStore.getState()
    const to = action.type === "switch" ? findSource(held, action.to) : null
    setAnswering(action)
    setFailed(null)
    try {
      const [own, ...rest] = await answerConversationStop({
        conversationId,
        attemptId: of,
        action,
        remember:
          choice.remember &&
          (action.type === "switch" || action.type === "wait"),
        others: choice.others?.refs,
      })
      if (own?.error) fail(own.error)
      else if (!own?.done) toast.info(t("answeredElsewhere"))
      else tell(action, choice, rest, to)
    } catch (error) {
      fail(toErrorMessage(error))
    } finally {
      setAnswering(null)
    }
  }

  const goOnWith = async (
    of: string,
    to: AgentInstanceId,
    choice: StopChoice
  ) => {
    const option = await switchOptionOf(conversationId, to)
    const { model } = option
    const action = {
      type: "switch" as const,
      to,
      ...(model ? { model } : {}),
      ...(choice.keepAll ? { keep_all: true } : {}),
    }
    if (needsModel(option)) setAsking({ of, action, choice })
    else await answer(of, action, choice)
  }

  const ready = (options?.agents ?? []).flatMap((option): ReadyAgent[] => {
    const { agent, instance } = option
    if (!instance || (option.asks_mode && !onAskMode)) return []
    // What the user picked for it counts.
    const picked = pending?.agent === agent ? pending : null
    return [
      {
        ...option,
        instance: picked?.instance ?? instance,
        model: picked?.model ?? option.model,
      },
    ]
  })
  const picked = ready.find(({ agent }) => agent === pending?.agent) ?? null

  const whyNot = (
    how: Exclude<AgentPicked, { type: "picked" | "replaced" }>,
    agent: AgentType
  ) => {
    switch (how.type) {
      case "busy":
        return t("detail.tasksFirst", { count: how.tasks.length })
      case "not_ready":
        return tMenu("failed", { name: getAgentLabel(agent) })
      case "failed":
        return toErrorMessage(how.error)
    }
  }

  /** Goes on with another agent, as the user set it where they did. */
  const goOnWithAgent = async (of: string, option: ReadyAgent) => {
    const { agent, instance: to } = option
    const set = option === picked ? pending : null
    const { mode, unlisted_ok: agreed } = set?.start ?? {}
    if (option.asks_mode && !mode && !agreed) {
      setFailed(null)
      if (!set) {
        const how = await pick({ agent, instance: to })
        if (how.type === "replaced") return
        if (how.type !== "picked") {
          setFailed({ of, why: whyNot(how, agent) })
          return
        }
      }
      onAskMode?.(agent)
      return
    }
    // One picked before would take the next message on from there.
    if (pending && !set) await takeBack()
    await answer(
      of,
      {
        type: "switch",
        to,
        ...(set?.model ? { model: set.model } : {}),
        ...(set?.start ? { start: set.start } : {}),
      },
      NOTHING_TICKED
    )
  }

  const fix = (what: StopFix, choice: StopChoice) => {
    if (!stop) return
    const of = stop.attempt_id
    const again = {
      onFixed: () => void answer(of, { type: "retry" }, choice),
      onGivenUp: (why?: string) => {
        if (why) setFailed({ of, why })
      },
    }
    setFailed(null)
    switch (what) {
      case "sign_in":
        return fixes.signIn(stop.instance, again)
      case "change_key":
        return fixes.changeKey(stop.instance, again)
      case "turn_on":
        return fixes.turnOn(stop.instance, again)
      case "folder":
        return folderId === null ? undefined : fixes.folder(folderId)
      case "add":
        return fixes.add({
          onFixed: (to) => {
            // The others were ticked for another one.
            if (choice.others) setFront({ of, to })
            else void goOnWith(of, to, choice)
          },
        })
    }
  }

  return (
    <>
      {stop ? (
        <StopCard
          key={stop.attempt_id}
          kind={kind}
          stop={stop}
          // There is no waiting for one that is gone, or trying it again.
          reason={gone ?? stop.reason}
          source={findSource(kinds, stop.instance)}
          signedIn={signedIn}
          answering={answering}
          front={front?.of === stop.attempt_id ? front.to : null}
          fixing={fixes.busy}
          error={failed?.of === stop.attempt_id ? failed.why : null}
          agents={{
            ready: ready.filter((option) => option !== picked),
            picked,
            onOpen: readOptions,
            onPick: (option) => void goOnWithAgent(stop.attempt_id, option),
          }}
          onAnswer={(action, choice) =>
            void answer(stop.attempt_id, action, choice)
          }
          onFix={fix}
          onFront={(to) => setFront({ of: stop.attempt_id, to })}
        />
      ) : null}
      {fixes.dialogs}
      {asking ? (
        <SourceModelDialog
          source={asking.action.to}
          onPicked={(model) => {
            const { of, action, choice } = asking
            setAsking(null)
            void answer(of, { ...action, model }, choice)
          }}
          onClose={() => setAsking(null)}
        />
      ) : null}
    </>
  )
}
