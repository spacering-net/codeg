"use client"

import type { ReactNode } from "react"
import { useTranslations } from "next-intl"
import { Check } from "lucide-react"

import type {
  AsksMode,
  ModeUnread,
} from "@/components/chat/settings-agent-rail"
import { Button } from "@/components/ui/button"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import type { Carried } from "@/lib/agent-contract"
import { getAgentLabel } from "@/lib/custom-agents"
import type { SessionSetting } from "@/lib/session-settings"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

/** The setting that says what the agent does without asking, if it has one. */
function modeOf(settings: readonly SessionSetting[]) {
  return settings.find(
    ({ target }) => target.type === "mode" || target.configId === "mode"
  )
}

/** Under the name of an agent picked for the next message: when it takes over,
 *  how much of the conversation goes along, and the mode it needs a word on
 *  before that. */
export function NextAgentNotice({
  agentType,
  settings,
  carried,
  mode,
  unread,
  turnRuns,
}: {
  agentType: AgentType
  /** Its settings, below. */
  settings: readonly SessionSetting[]
  carried: Carried | null
  mode: AsksMode | null
  unread?: ModeUnread
  turnRuns: boolean
}) {
  const t = useTranslations("SourceMenu")
  const agent = getAgentLabel(agentType)
  const when = t(turnRuns ? "nextAgentAfterTurn" : "nextAgent", { agent })
  return (
    <>
      <p
        role="status"
        data-slot="settings-next-agent"
        // Room for both its lines from the start: what goes along is known a
        // moment after the pick, and nothing below moves for it. Chinese breaks
        // where a phrase ends, not within a word.
        className="min-h-8 px-2 text-xs/4 break-keep wrap-break-word text-pretty text-muted-foreground"
      >
        {carried && !turnRuns ? `${when} · ${t(`carried.${carried}`)}` : when}
      </p>
      {mode ? (
        <ModeQuestion agent={agent} mode={mode} setting={modeOf(settings)} />
      ) : unread ? (
        <UnreadMode agent={agent} unread={unread} />
      ) : null}
    </>
  )
}

/** What a message waits for, and the button that settles it. */
function ToSettle({ text, children }: { text: string; children: ReactNode }) {
  return (
    <div
      data-slot="settings-asks-mode"
      className="flex flex-wrap items-center gap-2 px-2 py-1.5 text-xs"
    >
      <p className="min-w-0 flex-1 basis-32 break-keep wrap-break-word">
        {text}
      </p>
      {children}
    </div>
  )
}

function UnreadMode({
  agent,
  unread: { retrying, onRetry },
}: {
  agent: string
  unread: ModeUnread
}) {
  const t = useTranslations("SourceMenu")
  const tStop = useTranslations("StopCard")
  const phone = useMobileUi()
  return (
    <ToSettle text={t("asksMode.unread", { agent })}>
      <Button
        type="button"
        size={phone ? "sm" : "xs"}
        disabled={retrying}
        onClick={onRetry}
      >
        {tStop("retry")}
      </Button>
    </ToSettle>
  )
}

function ModeQuestion({
  agent,
  mode: { startedIn, agreed, onAgree },
  setting,
}: {
  agent: string
  mode: AsksMode
  setting: SessionSetting | undefined
}) {
  const t = useTranslations("SourceMenu")
  const tNeeded = useTranslations("SourceNeeded")
  const phone = useMobileUi()
  const nameOf = (value: string) =>
    (setting && setting.kind !== "switch" ? setting.groups : [])
      .flatMap((group) => group.options)
      .find((option) => option.value === value)?.name ?? value
  // Of the modes it may have, nothing says that they are about permissions.
  const why = startedIn
    ? t("asksMode.startedIn", { agent, mode: nameOf(startedIn) })
    : t("asksMode.unknown", { agent })
  return (
    <ToSettle text={why}>
      {agreed ? (
        // As tall as the button was.
        <Check
          className={cn("w-4 text-primary", phone ? "h-8" : "h-6")}
          aria-hidden
        />
      ) : (
        <Button type="button" size={phone ? "sm" : "xs"} onClick={onAgree}>
          {tNeeded("useAnyway", { name: agent })}
        </Button>
      )}
    </ToSettle>
  )
}
