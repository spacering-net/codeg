"use client"

import { useEffect, useRef } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import type { AgentInstanceId, SignInFlow } from "@/lib/agent-contract"
import { subscribeAgentSignIn } from "@/lib/api/agent-auth"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { findSource, sourceLabel } from "@/lib/source-label"
import { answerUse, asksAboutUse } from "@/lib/source-use"
import { refreshSources, useSourcesStore } from "@/stores/sources-store"

import { isFinished } from "./sign-in-flow"
import { kindOf } from "./sign-in-panel"
import { isSignInWatched, takesNotice } from "./sign-in-watch"

/** A window that is looked at tells of it before one that isn't. */
const HIDDEN_WAITS_MS = 400

/** The question has a button to press. */
const QUESTION_MS = 15_000

/**
 * Tells that a sign-in is done whose window was closed, with the one question
 * a further login brings; and has the lists read again once one is over. Once
 * in every window, beside its toaster.
 */
export function SignInNotices() {
  const t = useTranslations("AgentAuth.notice")
  const tLabel = useTranslations("Sources.label")

  // The ones that weren't in the list while they were signed in to: once one
  // is done it is.
  const added = useRef(new Set<AgentInstanceId>())

  const goesOn = ({ instance }: SignInFlow) => {
    const { kinds } = useSourcesStore.getState()
    if (kinds && !findSource(kinds, instance)) added.current.add(instance)
  }
  const ended = async (flow: SignInFlow) => {
    const kind = kindOf(flow.instance)
    const wasAdded = added.current.delete(flow.instance)
    await refreshSources(kind)
    if (flow.phase !== "succeeded" || isSignInWatched(flow.instance)) return
    if (!document.hasFocus()) {
      await new Promise((done) => setTimeout(done, HIDDEN_WAITS_MS))
    }
    if (!takesNotice(flow.id ?? 0)) return
    const now = useSourcesStore.getState().kinds
    const current = now?.find((entry) => entry.kind === kind)
    const source = findSource(now, flow.instance)
    const agent = getAgentLabel(kind)
    const name = source ? sourceLabel(source, agent, tLabel) : agent
    if (!wasAdded || !current || !source || !asksAboutUse(current, source)) {
      toast.success(t("done", { name }))
      return
    }
    toast.success(t("done", { name }), {
      description: t("question"),
      duration: QUESTION_MS,
      action: {
        label: t("yes"),
        onClick: () => {
          answerUse({ current, source }, true).catch((failure: unknown) =>
            toast.error(toErrorMessage(failure))
          )
        },
      },
    })
  }
  const heard = (flow: SignInFlow) => {
    if (isFinished(flow.phase)) void ended(flow)
    else goesOn(flow)
  }
  const latest = useRef(heard)
  useEffect(() => {
    latest.current = heard
  })
  useEffect(() => subscribeAgentSignIn((flow) => latest.current(flow)), [])
  return null
}
