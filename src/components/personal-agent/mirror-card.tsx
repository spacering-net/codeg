"use client"

/**
 * Another assistant's question or permission request, shown in the
 * conversation where what it is working on began: the owner asked here, it
 * was handed on, and the one doing it now needs an answer. It names who asks
 * and quotes what it is for. Answering here answers there — it is one
 * request: once it is answered in either place, both say so.
 */

import { useState } from "react"
import { useTranslations } from "next-intl"
import { CircleCheck, CircleSlash, Undo2 } from "lucide-react"

import { AskQuestionCard } from "@/components/chat/ask-question-card"
import { PermissionDialog } from "@/components/chat/permission-dialog"
import { useBotId } from "@/contexts/personal-agent-context"
import {
  personalAgentAnswerQuestion,
  personalAgentGet,
  personalAgentRespondPermission,
} from "@/lib/api"
import { respondToRequest } from "@/lib/api/transcript"
import { permissionRefusalOf } from "@/lib/extensions/acp-compat"
import { approvalRequestOf, toolCallItemOf } from "@/lib/permission-request"
import type {
  AgentType,
  BotAvatar as AvatarValue,
  PermissionOptionInfo,
  QuestionSpec,
} from "@/lib/types"
import { cn } from "@/lib/utils"

import { BotAvatar } from "./bot-avatar"
import type { MessageItem } from "./message-items"
import { MessageRow } from "./message-row"
import { FLAT_REQUEST } from "./ask-card"
import { QuoteBar } from "./quote-bar"
import {
  CardIgnoreButton,
  IgnoredFold,
  useIgnoredPrompts,
} from "./ignored-actions"
import {
  CardMessage,
  num,
  SheetPart,
  str,
  useBotName,
  usePageScope,
} from "./shared"

import { ElsewhereImages } from "./event-card"

type MirrorItem = Extract<MessageItem, { kind: "mirror" }>

/** How it was settled, on its tone: answered green, the rest quiet. */
const SETTLED_TONE: Record<string, string> = {
  answered: "text-emerald-700 dark:text-emerald-400",
  resolved: "text-emerald-700 dark:text-emerald-400",
}

function SettledIcon({ state }: { state: string }) {
  const Icon =
    state === "answered" || state === "resolved"
      ? CircleCheck
      : state === "withdrawn"
        ? Undo2
        : CircleSlash
  return <Icon className="size-3.5 shrink-0" aria-hidden />
}

/** Decline `requestId` plainly on the live connection of the assistant
 *  `bot` that asked it: for an approval whose agent offers no rejection of
 *  its own. */
async function declineOnAskersConnection(
  bot: number | null,
  requestId: string
): Promise<void> {
  if (bot === null) throw new Error("no assistant to answer the request on")
  const connectionId = (await personalAgentGet(bot)).status.connection_id
  if (!connectionId) {
    throw new Error("the asking assistant has no live session")
  }
  await respondToRequest(connectionId, requestId, { type: "decline" })
}

/** Asked in another assistant's session, in a folder of its own. */
export function MirrorCard({ item }: { item: MirrorItem }) {
  return (
    <ElsewhereImages>
      <MirrorCardBody item={item} />
    </ElsewhereImages>
  )
}

function MirrorCardBody({ item }: { item: MirrorItem }) {
  const t = useTranslations("PersonalAgent.mirror")
  const tExt = useTranslations("extensions.X3")
  const botId = useBotId()
  const { readOnly } = usePageScope()
  const row = item.row
  const data = row.data ?? {}
  const from =
    data.from_bot && typeof data.from_bot === "object"
      ? (data.from_bot as Record<string, unknown>)
      : null
  const name = useBotName()({
    id: num(from, "id"),
    name: str(from, "name"),
    kind: str(from, "kind"),
  })
  const avatar = (from?.avatar as AvatarValue | null | undefined) ?? null
  const state = str(data, "state") ?? "pending"
  const pending = state === "pending"
  const forRow = num(data, "for_row")
  const refId = row.ref_id ?? ""
  // An answer the request did not take (plan deltas D52: an extension's
  // answer may not settle it): the card stays, with the reason under it.
  const [refusal, setRefusal] = useState<{
    requestId: string
    reason: string
  } | null>(null)
  const permissionOptions = (data.options as PermissionOptionInfo[]) ?? []
  // The assistant whose request this is a copy of.
  const mirrorOf =
    data.mirror_of && typeof data.mirror_of === "object"
      ? (data.mirror_of as Record<string, unknown>)
      : null
  const askerBot = num(mirrorOf, "bot_id") ?? num(from, "id")
  // What it asks, answered here — the request's own card.
  const request =
    row.kind === "permission" ? (
      <>
        <PermissionDialog
          request={approvalRequestOf({
            requestId: refId,
            toolCall: data.tool_call ?? null,
            options: permissionOptions,
          })}
          item={toolCallItemOf(data.tool_call)}
          agentType={(str(data, "agent_type") as AgentType) ?? "claude_code"}
          onRespond={(answer) => {
            setRefusal(null)
            // An option of the agent's own goes through the assistant, as
            // ever — a decline as the agent's own rejection when it offers
            // one. One it doesn't offer is declined plainly on the asking
            // assistant's connection.
            const optionId =
              answer.type === "option"
                ? answer.option_id
                : permissionOptions.find((o) => o.kind.startsWith("reject"))
                    ?.option_id
            const sent = optionId
              ? personalAgentRespondPermission(refId, optionId, botId)
              : declineOnAskersConnection(askerBot, refId)
            return sent.catch((e: unknown) => {
              // Refused (plan deltas D52): the reason goes under the card,
              // whose options come back. Any other failure shows on it.
              const reason = permissionRefusalOf(e)
              if (reason !== null) setRefusal({ requestId: refId, reason })
              throw e
            })
          }}
        />
        {refusal && refusal.requestId === refId ? (
          <p role="alert" className="text-xs break-words text-destructive">
            {tExt("answerRefused", { reason: refusal.reason })}
          </p>
        ) : null}
      </>
    ) : (
      <AskQuestionCard
        question={{
          question_id: refId,
          questions: (data.questions as QuestionSpec[]) ?? [],
          created_at: row.created_at,
        }}
        onAnswer={(questionId, answer) =>
          personalAgentAnswerQuestion(questionId, answer, botId)
        }
      />
    )
  // Ignored as it stands — the request it is a copy of, from its row or
  // its own [Ignore]: folded away.
  const ignored = useIgnoredPrompts().has(refId)
  const heading =
    row.kind === "permission"
      ? t("permission", { name })
      : t("question", { name })
  const settled =
    state === "answered"
      ? t("answered")
      : state === "skipped"
        ? t("skipped")
        : state === "withdrawn"
          ? t("withdrawn")
          : state === "resolved"
            ? t("resolved")
            : null
  return (
    <MessageRow
      rowId={row.id}
      side="start"
      gap={item.gap}
      tail={item.tail}
      roomy
      actions={{ rowId: row.id, text: row.body, at: row.created_at }}
    >
      <CardMessage
        tone="amber"
        data-pa-mirror={state}
        head={
          <>
            <BotAvatar avatar={avatar} name={name} size={16} />
            <span className="font-medium">{heading}</span>
            {pending && !readOnly && refId && !ignored ? (
              <CardIgnoreButton
                rowId={null}
                askedUnder={refId}
                className="-my-1.5"
              />
            ) : null}
          </>
        }
      >
        {/* The message it is about. */}
        {forRow != null ? (
          <SheetPart>
            <QuoteBar targetId={forRow} tone="light" />
          </SheetPart>
        ) : null}
        {/* What it asks: to answer here — the request's own card as a band
            of this one — or as it was asked. */}
        {pending && !readOnly && refId && ignored ? (
          <IgnoredFold
            contentClassName={cn("-mx-3 -mb-3 min-w-0", FLAT_REQUEST)}
          >
            {request}
          </IgnoredFold>
        ) : pending && !readOnly && refId ? (
          <SheetPart className={FLAT_REQUEST}>{request}</SheetPart>
        ) : (
          <SheetPart>
            <p className="text-sm leading-5 break-words">{row.body}</p>
          </SheetPart>
        )}
        {/* Settled: how, where its answer was. */}
        {settled ? (
          <SheetPart
            className={cn(
              "flex items-center gap-1.5 py-2.5 text-xs",
              SETTLED_TONE[state] ?? "text-muted-foreground"
            )}
            data-pa-mirror-settled={state}
          >
            <SettledIcon state={state} />
            <span>{settled}</span>
          </SheetPart>
        ) : null}
      </CardMessage>
    </MessageRow>
  )
}
