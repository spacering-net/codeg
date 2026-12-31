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
  confirmAgentSignIn,
  getAgentSignIn,
  startAgentSignIn,
  submitAgentSignInCode,
  subscribeAgentSignIn,
} from "@/lib/api/agent-auth"
import {
  toErrorMessage,
  toLocalizedErrorMessage,
  type AppErrorTranslator,
} from "@/lib/app-error"
import { onTransportReconnect } from "@/lib/platform"

import { acceptFlow, isFinished, type FlowSource } from "./sign-in-flow"
import { watchSignIn } from "./sign-in-watch"

export interface AgentSignIn {
  /** The flow to show, the backend's. */
  flow: SignInFlow
  /** A pasted code, or "I'm signed in", is on its way. */
  submitting: boolean
  /** Why that couldn't be sent, or wasn't taken. */
  submitError: string | null
  submitCode(code: string): void
  /** The user says that it is done, where Codeg can't tell. */
  confirm(): void
  /** Starts over; `interaction` asks the backend for a particular method. */
  restart(interaction?: SignInInteraction): void
  /** Ends it: nothing is left of a login that was being added. */
  cancel(): void
  /** Ends the one it waits for. */
  cancelOther(): void
}

/**
 * One sign-in as the backend tells it, for as long as the component using it
 * is mounted. Mounting starts it, or joins the one that goes on; `started` is
 * one the caller has just started itself. Unmounting ends nothing: only
 * `cancel` does, and nothing is started again without the user asking.
 */
export function useAgentSignIn(
  instance: AgentInstanceId,
  started?: SignInFlow | null
): AgentSignIn {
  const tRoot = useTranslations()
  const [flow, setFlow] = useState<SignInFlow>(
    () => started ?? { instance, phase: "starting" }
  )
  const [submitting, setSubmitting] = useState(false)
  const [submitError, setSubmitError] = useState<string | null>(null)

  // The backend's last word on the current attempt; `null` until it has said
  // anything.
  const latest = useRef<SignInFlow | null>(started ?? null)
  // Bumped per start and on unmount: answers to an older one are dropped.
  const attempt = useRef(0)
  // Whether this attempt's start has been answered. How one ended that is
  // pushed before that is the tail of an earlier flow.
  const acknowledged = useRef(Boolean(started))
  const startedRef = useRef(Boolean(started))
  // How a flow ended before the start was answered: this one's, when that was
  // quick, or an earlier one's.
  const early = useRef<SignInFlow | null>(null)
  /** Which flow the start on its way is; `undefined`: it failed. */
  const starting = useRef<Promise<number | undefined> | null>(null)

  const receive = useCallback((next: SignInFlow, source: FlowSource) => {
    if (!acceptFlow(latest.current, next, source)) return
    latest.current = next
    setFlow(next)
  }, [])

  const begin = useCallback(
    (interaction?: SignInInteraction) => {
      const token = ++attempt.current
      acknowledged.current = false
      latest.current = null
      early.current = null
      const settle = (next: SignInFlow) => {
        if (token !== attempt.current) return
        acknowledged.current = true
        receive(next, "response")
        const ended = early.current
        early.current = null
        if (ended && ended.id === next.id) receive(ended, "event")
      }
      starting.current = startAgentSignIn(instance, interaction).then(
        (answer) => {
          const next = parseSignInFlow(answer) ?? failed(instance)
          settle(next)
          return next.id
        },
        (error: unknown) => {
          // Which flow that was isn't known: another window may have begun one
          // since. It has its line in the list, and goes by itself.
          settle(failed(instance, toErrorMessage(error)))
          return undefined
        }
      )
    },
    [instance, receive]
  )

  useEffect(() => {
    const unsubscribe = subscribeAgentSignIn((pushed) => {
      const next = parseSignInFlow(pushed)
      if (!next || next.instance !== instance) return
      if (!acknowledged.current && isFinished(next.phase)) {
        early.current = next
        return
      }
      receive(next, "event")
    })
    /** Asks how it stands: what was said meanwhile was missed. */
    const catchUp = () => {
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
            current ?? { instance, id: known?.id, phase: "cancelled" },
            latest.current === known ? "event" : "response"
          )
        },
        () => {}
      )
    }
    // On a phone that is the whole sign-in, done in its browser.
    const offReconnect = onTransportReconnect(catchUp)
    const release = watchSignIn(instance)
    // A tick later, so that React's development double mount (mount, unmount,
    // mount in one go) sends one start.
    const timer = setTimeout(() => {
      // One that was started before this listened may have gone on since.
      if (startedRef.current) catchUp()
      else begin()
    }, 0)
    return () => {
      clearTimeout(timer)
      release()
      offReconnect?.()
      unsubscribe()
      attempt.current += 1
    }
  }, [instance, begin, receive])

  const restart = useCallback(
    (interaction?: SignInInteraction) => {
      setFlow({ instance, phase: "starting" })
      setSubmitting(false)
      setSubmitError(null)
      begin(interaction)
    },
    [instance, begin]
  )

  /** Sends what the user did about the flow on screen. */
  const send = useCallback(
    (request: (flow: number | undefined) => Promise<SignInFlow>) => {
      const token = attempt.current
      setSubmitting(true)
      setSubmitError(null)
      request(latest.current?.id).then(
        (answer) => {
          if (token !== attempt.current) return
          setSubmitting(false)
          const next = parseSignInFlow(answer)
          if (!next) return
          // The user's word on one that had ended without a clear end.
          if (next.phase === "succeeded") {
            latest.current = next
            setFlow(next)
          } else receive(next, "response")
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
    [receive, tRoot]
  )
  const submitCode = useCallback(
    (code: string) =>
      send((flowId) => submitAgentSignInCode(instance, flowId, code)),
    [instance, send]
  )
  const confirm = useCallback(
    () => send((flowId) => confirmAgentSignIn(instance, flowId)),
    [instance, send]
  )

  const cancel = useCallback(() => {
    // Only by its name, or it could end a later one: before the start is
    // answered it has none yet.
    const end = (id: number | undefined) => {
      if (id !== undefined) cancelAgentSignIn(instance, id).catch(() => {})
    }
    if (latest.current) end(latest.current.id)
    else void starting.current?.then(end)
  }, [instance])
  const cancelOther = useCallback(() => {
    const other = latest.current?.waiting_for
    if (other) cancelAgentSignIn(other.instance, other.id).catch(() => {})
  }, [])

  return {
    flow,
    submitting,
    submitError,
    submitCode,
    confirm,
    restart,
    cancel,
    cancelOther,
  }
}

function failed(instance: AgentInstanceId, error?: string): SignInFlow {
  return { instance, phase: "failed", error }
}
