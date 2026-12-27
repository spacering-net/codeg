"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { useSourceName } from "@/components/agents/source-picker"
import { needsModel, SourceModelDialog } from "@/components/chat/source-menu"
import { billingOf } from "@/components/settings/agents/sources/source-view"
import type {
  AgentInstanceId,
  SourceSummary,
  StopAction,
  StopAnswered,
} from "@/lib/agent-contract"
import { toErrorMessage } from "@/lib/app-error"
import { findSource } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import { useConversationSource } from "@/stores/conversation-source-store"
import {
  answerConversationStop,
  useConversationStop,
  useConversationStopsStore,
} from "@/stores/conversation-stops-store"
import { useSources, useSourcesStore } from "@/stores/sources-store"

import { useSourceFixes } from "./source-fixes"
import { StopCard, type StopChoice, type StopFix } from "./stop-card"
import { switchOptionOf } from "./switch-option"

/**
 * Over the composer of a conversation that is stopped (`StopCard`), and
 * nothing over any other. Each stop is answered once, by whichever device is
 * first.
 */
export function ConversationStopCard({
  conversationId,
  agentType,
  folderId,
}: {
  conversationId: number
  agentType: AgentType
  folderId: number | null
}) {
  const t = useTranslations("StopCard")
  const nameOf = useSourceName()
  const { kinds } = useSources(agentType)
  const stop = useConversationStop(conversationId)
  const gone = useConversationSource(conversationId)?.gone
  const fixes = useSourceFixes(agentType)
  const [answering, setAnswering] = useState<StopAction | null>(null)
  /** Of the attempt it was said about: the next stop is another matter. */
  const [failed, setFailed] = useState<{ of: string; why: string } | null>(null)
  /** One just added has neither the conversation's model nor one to use in
   *  its place. */
  const [asking, setAsking] = useState<{
    of: string
    to: AgentInstanceId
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
    if (needsModel(option)) {
      setAsking({ of, to, choice })
      return
    }
    const { model } = option
    await answer(
      of,
      { type: "switch", to, ...(model ? { model } : {}) },
      choice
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
          kind={agentType}
          stop={stop}
          // There is no waiting for one that is gone, or trying it again.
          reason={gone ?? stop.reason}
          source={findSource(kinds, stop.instance)}
          answering={answering}
          front={front?.of === stop.attempt_id ? front.to : null}
          fixing={fixes.busy}
          error={failed?.of === stop.attempt_id ? failed.why : null}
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
          source={asking.to}
          onPicked={(model) => {
            const { of, to, choice } = asking
            setAsking(null)
            void answer(of, { type: "switch", to, model }, choice)
          }}
          onClose={() => setAsking(null)}
        />
      ) : null}
    </>
  )
}
