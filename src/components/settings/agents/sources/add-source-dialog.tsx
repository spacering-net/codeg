"use client"

import { useState } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { SignInPanel } from "@/components/agents/sign-in"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import type {
  AgentInstanceId,
  FoundSource,
  KindSources,
  SignInFlow,
  SourceSummary,
} from "@/lib/agent-contract"
import {
  addFoundSource,
  addLoginSource,
  removeSource,
  type AddLoginInput,
} from "@/lib/api/sources"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { findSource, hasSignIn, sourceLabel } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import {
  refreshSources,
  useSources,
  useSourcesStore,
} from "@/stores/sources-store"

import { BuiltInStep, ProviderStep, VendorKeyStep } from "./add-key-steps"
import { LoginStep } from "./add-login-step"
import {
  AutoUseQuestion,
  SignedInMark,
  readAgentsOf,
  toAskAbout,
  type AddedSource,
} from "./auto-use-question"
import { SourceWays, useWayText, waysOf, type AddWay } from "./source-ways"
import type { OtherWay } from "./sources-parts"

type Step =
  | { type: "ways" }
  | { type: "login" }
  | { type: "provider" }
  | { type: "vendor_key" }
  | { type: "built_in" }
  /** `flow`: as it was started here; `null`: one that goes on already. */
  | { type: "signing_in"; id: AgentInstanceId; flow: SignInFlow | null }
  /** Signed in to an account that is in the list already. */
  | { type: "same_account"; added: SourceSummary; other: SourceSummary }
  /** Signed in, with nothing to ask. */
  | { type: "signed_in"; name: string }
  /** "Use it automatically when the others can't be?" */
  | { type: "question"; asked: AddedSource[]; signedIn: boolean }

/** One of the ways, or `key`: a key, whichever kind the agent takes. */
export type AddStart = AddWay | "key"

export interface AddSourceDialogProps {
  kind: AgentType
  open: boolean
  onOpenChange: (open: boolean) => void
  /** Goes straight there; else, or where the agent has no such way, all of
   *  them are shown. */
  start?: AddStart
  /** Shows the sign-in of this one, a login on its way
   *  (`KindSources.signing_in`), or starts it again when it failed. */
  resume?: AgentInstanceId
  /** It is in the list; the dialog may still have a question about it. */
  onAdded?: (id: AgentInstanceId) => void
  /** The agent's own ways to connect it. */
  onOpenOther?: readonly OtherWay[]
}

const NO_WAYS: readonly OtherWay[] = []

/** The sources of `kind` as last read. */
function heldSources(kind: AgentType): KindSources | null {
  const { kinds } = useSourcesStore.getState()
  return kinds?.find((entry) => entry.kind === kind) ?? null
}

/** The step to open on. */
function firstStep(
  { start, resume }: Pick<AddSourceDialogProps, "start" | "resume">,
  current: KindSources
): Step {
  if (resume) return { type: "signing_in", id: resume, flow: null }
  const ways = waysOf(current)
  const way = ways.find(
    (one) =>
      one === start ||
      (start === "key" && (one === "provider" || one === "vendor_key"))
  )
  return { type: way ?? "ways" }
}

/**
 * Adds a source to an agent, whatever kind it is: signing in, a key, one of
 * the agent's own providers, or what this computer is set up with. All of it
 * in this one window, the sign-in too, which goes on when the window is
 * closed. Once a second one is there it asks the one question that matters:
 * whether it may be used without asking.
 */
export function AddSourceDialog({
  kind,
  open,
  onOpenChange,
  start,
  resume,
  onAdded,
  onOpenOther = NO_WAYS,
}: AddSourceDialogProps) {
  const t = useTranslations("SourceSettings")
  const tLabel = useTranslations("Sources.label")
  const wayText = useWayText()
  const { current } = useSources(kind)
  const agent = getAgentLabel(kind)
  // `null` until the user went on from where it opened.
  const [step, setStep] = useState<Step | null>(null)
  const [found, setFound] = useState<FoundSource["which"] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [wasOpen, setWasOpen] = useState(open)
  if (open !== wasOpen) {
    setWasOpen(open)
    if (open) {
      setStep(null)
      setFound(null)
      setError(null)
    }
  }

  const startLogin = async (input: AddLoginInput) => {
    const { id, flow } = await addLoginSource(input)
    setStep({ type: "signing_in", id, flow })
  }

  const close = () => onOpenChange(false)
  const named = (source: SourceSummary) => sourceLabel(source, agent, tLabel)

  /** `id` was added and read, `others` with it for other agents: what that
   *  leads to is shown. */
  const settle = (
    id: AgentInstanceId,
    others: readonly AgentInstanceId[] = [],
    signedIn = false
  ) => {
    onAdded?.(id)
    const asked = toAskAbout([id, ...others])
    if (asked.length > 0) {
      setStep({ type: "question", asked, signedIn })
      return
    }
    const now = heldSources(kind)
    const added = now && findSource([now], id)
    if (signedIn) {
      setStep({ type: "signed_in", name: added ? named(added) : agent })
      return
    }
    // One that couldn't be read: the list says so.
    if (added) {
      toast.success(
        now.sources.length === 1
          ? t("add.ready")
          : t("add.added", { name: named(added) })
      )
    }
    close()
  }

  const finish = async (
    id: AgentInstanceId,
    others: readonly AgentInstanceId[] = []
  ) => {
    await readAgentsOf([id, ...others])
    settle(id, others)
  }

  const addFound = (which: FoundSource["which"]) => {
    setFound(which)
    setError(null)
    addFoundSource(kind, which).then(
      ({ id }) => finish(id),
      (failure: unknown) => {
        setFound(null)
        setError(toErrorMessage(failure))
      }
    )
  }

  const signedIn = async (id: AgentInstanceId) => {
    const before = heldSources(kind)
    await refreshSources(kind)
    const now = heldSources(kind)
    const added = now && findSource([now], id)
    const isSame = (source: SourceSummary) =>
      source.id !== added?.id &&
      hasSignIn(source) &&
      !!added?.account &&
      source.account === added.account
    // The terminal's own may be hidden behind the new one by now, and may have
    // been before this looked.
    const own =
      added && now?.own_as === added.id ? { ...added, id: kind } : undefined
    const other =
      now?.sources.find(isSame) ?? before?.sources.find(isSame) ?? own
    // Only a row of its own can be taken back: the terminal's own settings may
    // be shown as one that was there before.
    if (added?.id === id && other)
      setStep({ type: "same_account", added, other })
    else settle(id, [], true)
  }

  const shown = step ?? (current ? firstStep({ start, resume }, current) : null)
  const cameFromWays =
    step !== null &&
    current !== null &&
    firstStep({ start, resume }, current).type === "ways"
  const back = cameFromWays ? () => setStep({ type: "ways" }) : close
  const backLabel = cameFromWays ? t("add.back") : t("add.cancel")

  let title = t("add.title", { agent })
  let description: string | null = null
  switch (shown?.type) {
    case "login":
    case "signing_in":
    case "provider":
    case "vendor_key":
    case "built_in": {
      if (!current) break
      const way = shown.type === "signing_in" ? "login" : shown.type
      ;({ title, hint: description } = wayText(way, current, agent))
      break
    }
    case "signed_in":
      title = t("add.signedIn", { name: shown.name })
      break
    case "same_account":
      title = t("add.sameTitle", { name: named(shown.other) })
      description = t("add.sameHint")
      break
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        // As wide for every step, but for the one with a terminal in it.
        className="max-h-[90vh] overflow-y-auto sm:max-w-lg has-[[data-slot=sign-in-terminal]]:sm:max-w-2xl"
        // A stray click must not close it on a user who is about to paste a
        // code.
        onInteractOutside={(event) => {
          if (shown?.type === "signing_in") event.preventDefault()
        }}
      >
        {/* The question has one of its own. */}
        {shown?.type === "question" ? null : (
          <DialogHeader>
            <DialogTitle className="flex items-center gap-2">
              {shown?.type === "signed_in" ? <SignedInMark /> : null}
              <span className="min-w-0 break-words">{title}</span>
            </DialogTitle>
            {description ? (
              <DialogDescription>{description}</DialogDescription>
            ) : null}
          </DialogHeader>
        )}
        {!current || !shown ? (
          <p
            role="status"
            className="flex items-center gap-2 text-sm text-muted-foreground"
          >
            <Loader2 aria-hidden className="size-4 animate-spin" />
            {t("loading")}
          </p>
        ) : shown.type === "ways" ? (
          <SourceWays
            current={current}
            agent={agent}
            adding={found}
            onFound={addFound}
            onWay={(way) => setStep({ type: way })}
            others={onOpenOther.map((other) => ({
              ...other,
              open: () => {
                close()
                other.open()
              },
            }))}
          />
        ) : shown.type === "login" ? (
          <LoginStep
            current={current}
            agent={agent}
            onStart={startLogin}
            onBack={back}
            backLabel={backLabel}
          />
        ) : shown.type === "signing_in" ? (
          <SignInPanel
            key={shown.id}
            instance={shown.id}
            agent={agent}
            started={shown.flow}
            onClose={close}
            onSucceeded={() => void signedIn(shown.id)}
            onStartOver={() => setStep({ type: "login" })}
          />
        ) : shown.type === "provider" ? (
          <ProviderStep
            current={current}
            agent={agent}
            onAdded={finish}
            onBack={back}
            backLabel={backLabel}
          />
        ) : shown.type === "vendor_key" ? (
          <VendorKeyStep
            current={current}
            agent={agent}
            onAdded={finish}
            onBack={back}
            backLabel={backLabel}
          />
        ) : shown.type === "built_in" ? (
          <BuiltInStep
            current={current}
            agent={agent}
            onAdded={finish}
            onBack={back}
            backLabel={backLabel}
          />
        ) : shown.type === "same_account" ? (
          <SameAccount
            kind={kind}
            added={shown.added}
            onKept={() => settle(shown.added.id, [], true)}
            onDropped={() => {
              onAdded?.(shown.other.id)
              close()
            }}
          />
        ) : shown.type === "signed_in" ? (
          <DialogFooter>
            <Button onClick={close}>{t("add.done")}</Button>
          </DialogFooter>
        ) : shown.type === "question" ? (
          <AutoUseQuestion
            asked={shown.asked}
            kind={kind}
            signedIn={shown.signedIn}
            onAnswered={close}
          />
        ) : null}
        {error ? <SettingsError>{error}</SettingsError> : null}
      </DialogContent>
    </Dialog>
  )
}

/**
 * The account just signed in to is in the list. Usually once is enough; one
 * address can have several plans, though, which only the user knows.
 */
function SameAccount({
  kind,
  added,
  onKept,
  onDropped,
}: {
  kind: AgentType
  added: SourceSummary
  onKept: () => void
  onDropped: () => void
}) {
  const t = useTranslations("SourceSettings.add")
  const [dropping, setDropping] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const drop = () => {
    setDropping(true)
    setError(null)
    // Alone: one row may stand for this one and the terminal's own.
    removeSource(added.id, false, true)
      .then(() => refreshSources(kind))
      .then(onDropped, (failure: unknown) => {
        setDropping(false)
        setError(toErrorMessage(failure))
      })
  }
  return (
    <>
      {error ? <SettingsError>{error}</SettingsError> : null}
      <DialogFooter>
        <Button variant="outline" disabled={dropping} onClick={onKept}>
          {t("sameKeep")}
        </Button>
        <Button disabled={dropping} onClick={drop}>
          {dropping ? (
            <Loader2 aria-hidden className="size-3.5 animate-spin" />
          ) : null}
          {t("sameDrop")}
        </Button>
      </DialogFooter>
    </>
  )
}
