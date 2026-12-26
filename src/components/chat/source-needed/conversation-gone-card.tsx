"use client"

import { useEffect, useState } from "react"

import { AskingCard, type StopFix } from "@/components/chat/stop-card/stop-card"
import type {
  AgentInstanceId,
  KindSources,
  OutReason,
  SwitchOption,
} from "@/lib/agent-contract"
import { getSwitchOptions } from "@/lib/api/conversation-source"
import { findSource } from "@/lib/source-label"

import { useGoneTitle } from "./use-gone-title"

/** The next message can't be sent on what the conversation runs on: the card
 *  of a stopped one, before anything has stopped. */
export function ConversationGoneCard({
  conversationId,
  current,
  instance,
  because,
  picked,
  stayOn,
  note,
  busy,
  error,
  onSwitch,
  onFix,
  onDismiss,
}: {
  conversationId: number
  current: KindSources
  instance: AgentInstanceId
  because: OutReason
  /** `instance` was picked for the next message: it runs on another one. */
  picked: boolean
  /** That one, while the conversation can stay on it after all. */
  stayOn: AgentInstanceId | null
  note: string | null
  busy: boolean
  error: string | null
  onSwitch: (option: SwitchOption) => void
  onFix: (fix: StopFix) => void
  onDismiss?: () => void
}) {
  const goneTitle = useGoneTitle()
  const [read, setRead] = useState<SwitchOption[] | null>(null)
  useEffect(() => {
    let live = true
    getSwitchOptions(conversationId).then(
      (answer) => {
        if (live) setRead(answer)
      },
      // It can still be turned on again, or another one added.
      () => {
        if (live) setRead((held) => held ?? [])
      }
    )
    return () => {
      live = false
    }
    // `current`: one added or turned on since is an option too.
  }, [conversationId, current])
  if (read === null) return null
  // They leave out the one it runs on.
  const options: SwitchOption[] =
    stayOn === null ? read : [{ instance: stayOn, carried: "native" }, ...read]
  const offers = options.flatMap(({ instance: to, carried, model, blocked }) =>
    carried && !blocked
      ? [{ instance: to, carried, ...(model ? { model } : {}) }]
      : []
  )
  return (
    <AskingCard
      kind={current.kind}
      stop={{ instance, offers }}
      reason={because}
      title={picked ? goneTitle(instance, because) : undefined}
      source={findSource([current], instance)}
      note={note}
      fixing={busy}
      error={error}
      onAnswer={(action) => {
        if (action.type !== "switch") return
        const option = options.find((one) => one.instance === action.to)
        if (option) onSwitch(option)
      }}
      onFix={onFix}
      onDismiss={onDismiss}
    />
  )
}
