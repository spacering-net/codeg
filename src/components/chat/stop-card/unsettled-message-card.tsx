"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"

import {
  useConversationAgents,
  type ConversationAgents,
} from "@/components/chat/source-menu"
import { Button } from "@/components/ui/button"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type SettledMessage,
} from "@/lib/agent-contract"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AgentType, PromptInputBlock } from "@/lib/types"
import {
  getRuntimeSession,
  useConversationRuntimeActions,
} from "@/stores/conversation-runtime-store"
import {
  removeUnsentPrompt,
  selectSent,
  selectUnsent,
  settleSentPrompt,
  useUnsentPromptsStore,
} from "@/stores/unsent-prompts-store"

import { ACTION_CLASS, AttentionCard } from "./attention-card"

interface UnsettledMessageCardProps {
  conversationId: number
  /** The runtime session that shows it. */
  runtimeConversationId: number
  /** The agent its row names: the one before, until this is settled. */
  agentType: AgentType
  onPutBack: (blocks: PromptInputBlock[]) => void
}

/**
 * Over the composer while nobody knows whether the message that took the
 * conversation to another agent arrived there, and nothing else: the user says
 * where it goes on.
 */
export function UnsettledMessageCard(props: UnsettledMessageCardProps) {
  const { unsettled, settle } = useConversationAgents(
    props.conversationId,
    props.agentType
  )
  if (unsettled === null) return null
  return (
    <UnsettledMessage
      key={unsettled}
      unsettled={unsettled}
      settle={settle}
      {...props}
    />
  )
}

function UnsettledMessage({
  conversationId,
  runtimeConversationId,
  agentType,
  onPutBack,
  unsettled,
  settle,
}: UnsettledMessageCardProps & {
  unsettled: AgentInstanceId
  settle: ConversationAgents["settle"]
}) {
  const t = useTranslations("StopCard")
  const { retractPrompt } = useConversationRuntimeActions()
  const [going, setGoing] = useState<"on" | "back" | null>(null)
  const [error, setError] = useState<string | null>(null)
  const agent = getAgentLabel(
    parseAgentInstanceId(unsettled)?.kind ?? unsettled
  )
  const before = getAgentLabel(agentType)

  const goOn = async () => {
    setGoing("on")
    setError(null)
    try {
      await settle(true)
    } catch (cause) {
      setError(toErrorMessage(cause))
    } finally {
      setGoing(null)
    }
  }

  const goBack = async () => {
    // What this page has, before the message leaves the conversation.
    const prompts = useUnsentPromptsStore.getState()
    const items = getRuntimeSession(runtimeConversationId)?.transcript?.items
    let message: SettledMessage | null = null
    setGoing("back")
    setError(null)
    try {
      message = await settle(false)
    } catch (cause) {
      setError(toErrorMessage(cause))
      return
    } finally {
      setGoing(null)
    }
    // Another device was first.
    if (!message) return
    const { id, text } = message
    const written = [
      ...selectSent(prompts, conversationId),
      ...selectUnsent(prompts, conversationId),
    ].find(({ opId }) => opId === id)
    const shown = items?.find(
      (item) => item.type === "user_message" && item.op_id === id
    )
    retractPrompt(runtimeConversationId, id)
    settleSentPrompt(conversationId, id)
    removeUnsentPrompt(conversationId, id)
    // The answer has the words, this page what was attached to them.
    if (written) onPutBack(written.draft.blocks)
    else if (shown?.type === "user_message") onPutBack(shown.content)
    else onPutBack([{ type: "text", text }])
  }

  if (going) {
    return (
      <AttentionCard
        slot="unsettled-message"
        busy
        title={
          going === "back"
            ? t("taken.switching", { name: before })
            : t("taken.working")
        }
      />
    )
  }
  return (
    <AttentionCard
      slot="unsettled-message"
      title={t("unsettled.title", { agent })}
      detail={t("unsettled.detail", { agent, before })}
      error={error}
      actions={
        <>
          <Button
            type="button"
            size="sm"
            className={ACTION_CLASS}
            onClick={() => void goOn()}
          >
            {t("unsettled.stay", { agent })}
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className={ACTION_CLASS}
            onClick={() => void goBack()}
          >
            {t("unsettled.back", { agent: before })}
          </Button>
        </>
      }
    />
  )
}
