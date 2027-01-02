"use client"

import { memo, type ReactNode } from "react"
import { useTranslations } from "next-intl"

import { MessageResponse } from "@/components/ai-elements/message"
import {
  MessageGlyph,
  notesOf,
  useMessageSender,
} from "@/components/message/agent-messages-part"
import {
  CollabStatusWord,
  collabStepStatus,
} from "@/components/message/collab-status-word"
import { previewLine } from "@/lib/activity/format"
import type { AgentMessageStep } from "@/lib/activity/types"
import { ActivityRow } from "../activity-row"
import { DetailBox } from "../detail-box"
import { useDisclosure } from "../disclosure-store"
import { RailIcon } from "../rail-icon"
import { useStatusText } from "../step-visuals"

/** Longest line of a message shown beside who it is from. */
const PREVIEW_CHARS = 240

/**
 * What came from another agent while this one replied, where it came: `Report
 * from Login API  Both tests pass…`, all of it in the panel. So are Codeg's
 * word on an agent, and the user's late answer to a question.
 */
export const AgentMessageRow = memo(function AgentMessageRow({
  step,
}: {
  step: AgentMessageStep
}) {
  const t = useTranslations("Folder.chat.collab")
  const tActivity = useTranslations("Folder.chat.activity")
  const statusText = useStatusText()
  const { message } = step
  const { lead, identity, title } = useMessageSender(message)
  const [open, setOpen] = useDisclosure(step.key, { defaultOpen: false })
  const outcome = message.kind === "report" ? message.status : "completed"
  const status = collabStepStatus(outcome)
  const notes = notesOf(message, t)
  const agent = (words: ReactNode) => (
    <span className="font-semibold text-foreground">{words}</span>
  )
  return (
    <ActivityRow
      stepKey={step.key}
      status={status}
      marker={
        <RailIcon
          glyph={
            <span className="inline-flex [&_svg]:size-3">
              <MessageGlyph message={message} identity={identity} />
            </span>
          }
          status={status}
          label={`${tActivity("kind.agent")}, ${statusText(status)}`}
        />
      }
      expandable={!!message.body || notes.length > 0}
      expanded={open}
      onExpandedChange={setOpen}
      trailing={
        outcome === "completed" ? null : <CollabStatusWord status={outcome} />
      }
      detail={() => (
        <DetailBox tone="neutral">
          <div className="px-4 py-3 text-sm">
            {notes.map((note, i) => (
              <p
                key={i}
                dir="auto"
                className="mb-1.5 break-words text-xs text-activity-secondary"
              >
                {note}
              </p>
            ))}
            <div className="prose prose-sm max-w-none break-words dark:prose-invert">
              <MessageResponse>{message.body}</MessageResponse>
            </div>
          </div>
        </DetailBox>
      )}
    >
      <span className="flex min-w-0 items-baseline gap-2 overflow-hidden">
        <span
          dir="auto"
          className="max-w-[60%] shrink-0 truncate text-activity-secondary"
        >
          {t.rich(`from.${lead}`, { name: title, agent })}
        </span>
        <span
          dir="auto"
          className="min-w-0 flex-1 truncate text-activity-secondary"
        >
          {previewLine(message.body, PREVIEW_CHARS) ?? notes[0]}
        </span>
      </span>
    </ActivityRow>
  )
})
