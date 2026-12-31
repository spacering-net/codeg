"use client"

import { useState } from "react"
import { CheckCircle2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { AgentIcon } from "@/components/agent-icon"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type KindSources,
  type SourceSummary,
} from "@/lib/agent-contract"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { findSource, hasSignIn, sourceLabel } from "@/lib/source-label"
import { answerUse, asksAboutUse } from "@/lib/source-use"
import type { AgentType } from "@/lib/types"
import { refreshSources, useSourcesStore } from "@/stores/sources-store"

import { mainModelOf } from "./source-models"
import { billingOf } from "./source-view"

/** A source just added, with the list it is in. */
export interface AddedSource {
  current: KindSources
  source: SourceSummary
}

/** Reads the agents of `ids` again. */
export async function readAgentsOf(
  ids: readonly AgentInstanceId[]
): Promise<void> {
  const kinds = new Set(ids.map((id) => parseAgentInstanceId(id)?.kind))
  await Promise.all([...kinds].map((kind) => refreshSources(kind)))
}

/** Which of the added `ids` there is something to ask about, as last read. */
export function toAskAbout(ids: readonly AgentInstanceId[]): AddedSource[] {
  const { kinds } = useSourcesStore.getState()
  return ids.flatMap((id) => {
    const kind = parseAgentInstanceId(id)?.kind
    const current = kinds?.find((entry) => entry.kind === kind)
    const source = current && findSource([current], id)
    return current && source && asksAboutUse(current, source)
      ? [{ current, source }]
      : []
  })
}

/** In front of a title that says it is signed in. */
export function SignedInMark() {
  return (
    <CheckCircle2 aria-hidden className="size-5 shrink-0 text-emerald-500" />
  )
}

/** The model it is gone on with where the usual one is missing. */
function modelOf({ current, source }: AddedSource): string | null {
  return (
    source.default_model ?? mainModelOf(current.kind, source.provider?.model)
  )
}

/**
 * The one question after an agent got its second source: the content of a
 * dialog, title and buttons included. Yes is all there is to it: it is used by
 * itself, on the model named here where the usual one is missing. One provider
 * added to several agents is asked about once, for them all. Closed without an
 * answer, everything stays as it was.
 */
export function AutoUseQuestion({
  asked,
  kind,
  signedIn = false,
  onAnswered,
}: {
  /** What {@link toAskAbout} answered; not empty. */
  asked: readonly AddedSource[]
  /** The agent whose settings this is asked in: it needn't be named. */
  kind?: AgentType
  /** It was just signed in to, which is said first. */
  signedIn?: boolean
  onAnswered: () => void
}) {
  const t = useTranslations("SourceSettings.add")
  const tLabel = useTranslations("Sources.label")
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const answer = async (yes: boolean) => {
    setSaving(true)
    setError(null)
    try {
      let switches = false
      for (const one of asked) {
        if (await answerUse(one, yes, modelOf(one))) switches = true
      }
      if (switches) toast.success(t("setToSwitch"))
      onAnswered()
    } catch (failure) {
      setSaving(false)
      setError(toErrorMessage(failure))
    }
  }

  const [first] = asked
  const name = sourceLabel(
    first.source,
    getAgentLabel(first.current.kind),
    tLabel
  )
  const isHere = asked.length === 1 && first.current.kind === kind
  const model = modelOf(first)
  // What costs money is only used unasked by those who say so.
  const yesFirst = asked.every(({ source }) => hasSignIn(source))
  const isPaid = asked.some(({ source }) => billingOf(source) === "metered")
  const hint = (text: string) => (
    <p className="text-xs leading-5 text-muted-foreground">
      {isPaid ? <span className="block">{t("questionPaid")}</span> : null}
      {text}
    </p>
  )
  return (
    <>
      <DialogHeader>
        <DialogTitle className="flex items-center gap-2">
          {signedIn ? <SignedInMark /> : null}
          <span className="min-w-0 break-words">
            {t(signedIn ? "signedIn" : "questionTitle", { name })}
          </span>
        </DialogTitle>
      </DialogHeader>
      {isHere ? (
        <div className="space-y-1">
          <p className="text-sm">
            {model ? t("questionModel", { model }) : t("question")}
          </p>
          {hint(t("questionHint"))}
        </div>
      ) : (
        <div className="space-y-2">
          <p className="text-sm">{t("questionFor")}</p>
          <ul className="space-y-1.5">
            {asked.map((one) => (
              <li
                key={one.source.id}
                className="flex min-w-0 items-center gap-2 text-sm"
              >
                <AgentIcon
                  agentType={one.current.kind}
                  className="size-4 shrink-0"
                />
                <span className="shrink-0">
                  {getAgentLabel(one.current.kind)}
                </span>
                <span className="min-w-0 truncate text-xs text-muted-foreground">
                  {modelOf(one)}
                </span>
              </li>
            ))}
          </ul>
          {hint(t("questionForHint"))}
        </div>
      )}
      {error ? <SettingsError>{error}</SettingsError> : null}
      <DialogFooter>
        <Button
          variant={yesFirst ? "outline" : "default"}
          disabled={saving}
          onClick={() => void answer(false)}
        >
          {t("askMe")}
        </Button>
        <Button
          variant={yesFirst ? "default" : "outline"}
          disabled={saving}
          onClick={() => void answer(true)}
        >
          {t("yes")}
        </Button>
      </DialogFooter>
    </>
  )
}
