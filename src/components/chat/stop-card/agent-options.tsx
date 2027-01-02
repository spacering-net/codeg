"use client"

import { useTranslations } from "next-intl"

import { AgentIcon } from "@/components/agent-icon"
import { menuRow } from "@/components/chat/source-menu"
import { useSourceWords } from "@/components/chat/source-menu/source-words"
import { useSourceItems } from "@/components/chat/source-menu/use-source-items"
import { useAgentSourceName } from "@/components/message/use-agent-source-name"
import { useModelLabels } from "@/hooks/use-model-labels"
import { useRovingFocus } from "@/hooks/use-roving-focus"
import type { AgentInstanceId, AgentOption } from "@/lib/agent-contract"
import { findSource } from "@/lib/source-label"
import { cn } from "@/lib/utils"
import { useSources } from "@/stores/sources-store"

/** Another agent the conversation could go on with now. */
export type ReadyAgent = AgentOption & { instance: AgentInstanceId }

/** Other agents a conversation could go on with, each with how its source
 *  stands and what goes along. */
export function AgentOptions({
  agents,
  phone,
  onPick,
}: {
  agents: readonly ReadyAgent[]
  phone: boolean
  onPick: (option: ReadyAgent) => void
}) {
  const t = useTranslations("StopCard")
  const { kinds } = useSources()
  // Not before what it costs is known.
  const known = agents.filter(({ instance }) => findSource(kinds, instance))
  const roving = useRovingFocus(
    known.map(({ agent }) => agent),
    null
  )
  return (
    <div role="group" aria-label={t("otherAgent")} {...roving.groupProps}>
      {agents.map((option) => {
        const isKnown = known.includes(option)
        return (
          <button
            key={option.agent}
            type="button"
            data-slot="agent-option"
            data-agent={option.agent}
            disabled={!isKnown}
            {...(isKnown ? roving.itemProps(option.agent) : {})}
            onClick={() => onPick(option)}
            className={cn(
              menuRow(phone),
              isKnown
                ? "cursor-pointer hover:bg-muted active:bg-muted"
                : "cursor-default"
            )}
          >
            <AgentRow option={option} />
          </button>
        )
      })}
    </div>
  )
}

function AgentRow({ option }: { option: ReadyAgent }) {
  const { agent, instance, carried, model } = option
  const { items, now } = useSourceItems(agent)
  const words = useSourceWords(agent)
  const modelLabel = useModelLabels(agent)
  const nameOf = useAgentSourceName()
  const item = items.find(({ source }) => source.id === instance)
  // Of most agents nothing says whether they are signed in: no news.
  const known = item !== undefined && item.status.type !== "unknown"
  const standing = known ? words.standing(item, now) : ""
  // Its models are its own: the one it goes on with is only named.
  const along = [
    words.goesOn({ instance, carried, same_model: true }),
    modelLabel(model),
  ].filter((part) => part !== null)
  return (
    <>
      <span aria-hidden className="inline-flex">
        <AgentIcon agentType={agent} className="size-4" />
      </span>
      <span className="truncate font-medium">{nameOf(instance)}</span>
      <span
        className="max-w-44 truncate text-xs text-muted-foreground tabular-nums"
        title={standing || undefined}
      >
        {standing}
      </span>
      {along.length > 0 ? (
        <span className="col-span-2 col-start-2 text-xs leading-5 text-muted-foreground">
          {along.join(" · ")}
        </span>
      ) : null}
    </>
  )
}
