"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"

import {
  parseSignInFlow,
  type AgentInstanceId,
  type SignInFlow,
  type SignInInteraction,
} from "@/lib/agent-contract"
import {
  cancelAgentSignIn,
  getAgentSignIn,
  startAgentSignIn,
  submitAgentSignInCode,
  subscribeAgentSignIn,
} from "@/lib/api/agent-auth"
import { refreshAgentReadiness } from "@/lib/api/agent-readiness"
import {
  toErrorMessage,
  toLocalizedErrorMessage,
  type AppErrorTranslator,
} from "@/lib/app-error"
import { onTransportReconnect } from "@/lib/platform"

import { acceptFlow, isFinished, type FlowSource } from "./sign-in-flow"

/** What "I'm done" (a terminal sign-in) found when it re-detected. */
export type RecheckState =
  | { state: "idle" }
  | { state: "checking" }
  // Readiness says signed out: the steps in the terminal aren't finished.
  | { state: "signed_out" }
  // Readiness can't tell; `unknown` is never shown as signed out.
  | { state: "unknown" }
  | { state: "error"; message: string }

export interface AgentSignIn {
  /**
   * The flow to show: the backend's, except that once "I'm done" finds the
   * instance signed in it shows `succeeded` whatever the backend says next.
   */
  flow: SignInFlow
  submitting: boolean
  /** Why the last pasted code couldn't be sent (the request itself failed). */
  submitError: string | null
  recheck: RecheckState
  submitCode(code: string): void
  /** Starts over; `interaction` asks the backend for a particular method. */
  restart(interaction?: SignInInteraction): void
  /** "I'm done": re-detects the instance's sign-in. */
  recheckSignIn(): void
}

/**
 * One sign-in, for as long as the component using it is mounted: it starts on
 * mount and is cancelled on unmount unless the backend already finished it.
 * Nothing is started again without the user asking.
 */
export function useAgentSignIn(instance: AgentInstanceId): AgentSignIn {
  const tRoot = useTranslations()
  const [flow, setFlow] = useState<SignInFlow>(() => ({
    instance,
    phase: "starting",
  }))
  const [confirmed, setConfirmed] = useState(false)
  const [submitting, setSubmitting] = useState(false)
  const [submitError, setSubmitError] = useState<string | null>(null)
  const [recheck, setRecheck] = useState<RecheckState>({ state: "idle" })

  // The backend's last word on the current attempt (`null` until it has said
  // anything), read by the merge rule and by the cancel on unmount.
  const latest = useRef<SignInFlow | null>(null)
  // Bumped per start and on unmount: answers to an older one are dropped.
  const attempt = useRef(0)
  // Whether this mount sent a start, so unmount knows there is one to cancel.
  const requested = useRef(false)
  // Whether this attempt's start has been answered. A `cancelled` pushed
  // before that is the tail of the flow it replaced (or that the last close
  // cancelled), not news about this one.
  const acknowledged = useRef(false)

  const receive = useCallback((next: SignInFlow, source: FlowSource) => {
    if (!acceptFlow(latest.current, next, source)) return
    latest.current = next
    setFlow(next)
  }, [])

  const begin = useCallback(
    (interaction?: SignInInteraction) => {
      const token = ++attempt.current
      requested.current = true
      acknowledged.current = false
      latest.current = null
      const settle = (next: SignInFlow) => {
        if (token !== attempt.current) return
        acknowledged.current = true
        receive(next, "response")
      }
      startAgentSignIn(instance, interaction).then(
        (answer) => settle(parseSignInFlow(answer) ?? failed(instance)),
        (error: unknown) => settle(failed(instance, toErrorMessage(error)))
      )
    },
    [instance, receive]
  )

  useEffect(() => {
    const unsubscribe = subscribeAgentSignIn((pushed) => {
      const next = parseSignInFlow(pushed)
      if (!next || next.instance !== instance) return
      if (next.phase === "cancelled" && !acknowledged.current) return
      receive(next, "event")
    })
    // Whatever was said while the connection was gone was missed: on a phone
    // that is the whole sign-in, done in its browser.
    const offReconnect = onTransportReconnect(() => {
      // Until the start is answered, the backend's last flow may be another.
      if (!acknowledged.current) return
      const token = attempt.current
      const known = latest.current
      getAgentSignIn(instance).then(
        (current) => {
          if (token !== attempt.current) return
          // Without one the backend was restarted: nothing waits any more. An
          // event since then is newer than the answer.
          receive(
            current ?? { instance, phase: "cancelled" },
            latest.current === known ? "event" : "response"
          )
        },
        () => {}
      )
    })
    // A tick later, so that React's development double mount (mount, unmount,
    // mount in one go) sends one start rather than start, cancel, start —
    // requests that could reach the backend out of order.
    const timer = setTimeout(() => begin(), 0)
    return () => {
      clearTimeout(timer)
      offReconnect?.()
      unsubscribe()
      attempt.current += 1
      const last = latest.current
      if (requested.current && !(last && isFinished(last.phase))) {
        cancelAgentSignIn(instance).catch(() => {})
      }
      requested.current = false
    }
  }, [instance, begin, receive])

  const restart = useCallback(
    (interaction?: SignInInteraction) => {
      setFlow({ instance, phase: "starting" })
      setConfirmed(false)
      setSubmitting(false)
      setSubmitError(null)
      setRecheck({ state: "idle" })
      begin(interaction)
    },
    [instance, begin]
  )

  const submitCode = useCallback(
    (code: string) => {
      const token = attempt.current
      setSubmitting(true)
      setSubmitError(null)
      submitAgentSignInCode(instance, code).then(
        (answer) => {
          if (token !== attempt.current) return
          setSubmitting(false)
          const next = parseSignInFlow(answer)
          if (next) receive(next, "response")
        },
        (error: unknown) => {
          if (token !== attempt.current) return
          setSubmitting(false)
          setSubmitError(
            toLocalizedErrorMessage(
              error,
              tRoot as unknown as AppErrorTranslator
            )
          )
        }
      )
    },
    [instance, receive, tRoot]
  )

  const recheckSignIn = useCallback(() => {
    const token = attempt.current
    setRecheck({ state: "checking" })
    refreshAgentReadiness(instance).then(
      (snapshots) => {
        if (token !== attempt.current) return
        const auth = snapshots.find((s) => s.instance === instance)?.auth
        if (auth === "signed_in") {
          setConfirmed(true)
          setRecheck({ state: "idle" })
        } else {
          setRecheck({
            state: auth === "signed_out" ? "signed_out" : "unknown",
          })
        }
      },
      (error: unknown) => {
        if (token !== attempt.current) return
        setRecheck({ state: "error", message: toErrorMessage(error) })
      }
    )
  }, [instance])

  return {
    flow: confirmed ? { instance, phase: "succeeded" } : flow,
    submitting,
    submitError,
    recheck,
    submitCode,
    restart,
    recheckSignIn,
  }
}

function failed(instance: AgentInstanceId, error?: string): SignInFlow {
  return { instance, phase: "failed", error }
}
