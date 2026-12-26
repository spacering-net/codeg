"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { AgentSignInDialog } from "@/components/agents/sign-in"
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
import { useLatestCall } from "@/hooks/use-latest-call"
import type {
  AgentInstanceId,
  FoundSource,
  KindSources,
  SourceSummary,
} from "@/lib/agent-contract"
import { refreshAgentReadiness } from "@/lib/api/agent-readiness"
import {
  addFoundSource,
  addLoginSource,
  cancelAddSource,
  finishAddSource,
  removeSource,
  updateSource,
  type AddLoginInput,
} from "@/lib/api/sources"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { findSource, sourceLabel } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"
import {
  refreshSources,
  useSources,
  useSourcesStore,
} from "@/stores/sources-store"

import { BuiltInStep, ProviderStep, VendorKeyStep } from "./add-key-steps"
import { LoginStep } from "./add-login-step"
import {
  AutoUseQuestion,
  readAgentsOf,
  toAskAbout,
  type AddedSource,
} from "./auto-use-question"
import { hasSignIn } from "./source-view"
import { SourceWays, waysOf, type AddWay } from "./source-ways"
import type { OtherWay } from "./sources-parts"

type Step =
  | { type: "ways" }
  | { type: "login" }
  | { type: "provider" }
  | { type: "vendor_key" }
  | { type: "built_in" }
  /** The sign-in's own dialog is shown instead of this one. */
  | { type: "signing_in"; id: AgentInstanceId; name: string }
  | { type: "checking" }
  /** The sign-in was closed, and nothing says whether it went through. */
  | { type: "unsure"; id: AgentInstanceId; name: string }
  /** Signed in to an account that is in the list already. */
  | { type: "same_account"; added: SourceSummary; other: SourceSummary }
  /** "Use it automatically when the others can't be?" */
  | { type: "question"; asked: AddedSource[] }

/** One of the ways, or `key`: a key, whichever kind the agent takes. */
export type AddStart = AddWay | "key"

export interface AddSourceDialogProps {
  kind: AgentType
  open: boolean
  onOpenChange: (open: boolean) => void
  /** Goes straight there; else, or where the agent has no such way, all of
   *  them are shown. */
  start?: AddStart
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
  start: AddSourceDialogProps["start"],
  current: KindSources
): Step {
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
 * the agent's own providers, or what this computer is set up with. A login
 * that isn't finished leaves nothing behind. Once a second one is there it
 * asks the one question that matters: whether it may be used without asking.
 */
export function AddSourceDialog({
  kind,
  open,
  onOpenChange,
  start,
  onAdded,
  onOpenOther = NO_WAYS,
}: AddSourceDialogProps) {
  const t = useTranslations("SourceSettings")
  const tLabel = useTranslations("Sources.label")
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

  // The login on its way, and the one still being asked for: both are gone
  // with the dialog, and with the step they were started on, unless finished.
  const pending = useRef<AgentInstanceId | null>(null)
  const beginLogin = useLatestCall()
  const dropLogin = useCallback(() => {
    beginLogin()
    if (pending.current) cancelAddSource(pending.current).catch(() => {})
    pending.current = null
  }, [beginLogin])
  useEffect(() => (open ? dropLogin : undefined), [open, dropLogin])

  const startLogin = async (input: AddLoginInput, name: string) => {
    const isWanted = beginLogin()
    const { id } = await addLoginSource(input)
    if (!isWanted()) {
      cancelAddSource(id).catch(() => {})
      return
    }
    pending.current = id
    setStep({ type: "signing_in", id, name })
  }

  const close = () => onOpenChange(false)
  const named = (source: SourceSummary) => sourceLabel(source, agent, tLabel)

  /** `id` was added and read, `others` with it for other agents: what that
   *  leads to is shown. */
  const settle = (
    id: AgentInstanceId,
    others: readonly AgentInstanceId[] = []
  ) => {
    onAdded?.(id)
    const asked = toAskAbout([id, ...others])
    if (asked.length > 0) {
      setStep({ type: "question", asked })
      return
    }
    const now = heldSources(kind)
    const added = now && findSource([now], id)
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

  const signedIn = async (id: AgentInstanceId, name: string) => {
    if (pending.current !== id) return
    pending.current = null
    const before = heldSources(kind)
    // The agent's own login has no row to keep the name until it exists.
    if (name && id === kind) await updateSource(id, { name }).catch(() => {})
    await refreshSources(kind)
    const now = heldSources(kind)
    const added = now && findSource([now], id)
    const isSame = (source: SourceSummary) =>
      source.id !== added?.id &&
      hasSignIn(source) &&
      !!added?.account &&
      source.account === added.account
    // The one listed before may be hidden behind the new one by now.
    const other = now?.sources.find(isSame) ?? before?.sources.find(isSame)
    if (added && other) setStep({ type: "same_account", added, other })
    else settle(id)
  }

  const drop = (id: AgentInstanceId) => {
    pending.current = null
    cancelAddSource(id).catch(() => {})
    close()
  }

  /** The sign-in went through, though its own dialog didn't say so. */
  const keep = async (id: AgentInstanceId, name: string) => {
    setStep({ type: "checking" })
    setError(null)
    try {
      await finishAddSource(id)
      await signedIn(id, name)
    } catch (failure) {
      setStep({ type: "unsure", id, name })
      setError(toErrorMessage(failure))
    }
  }

  /** Closed before it said it was done: maybe it was, all the same. */
  const signInClosed = async (id: AgentInstanceId, name: string) => {
    if (pending.current !== id) return
    setStep({ type: "checking" })
    const auth = await refreshAgentReadiness(id).then(
      (list) => list.find(({ instance }) => instance === id)?.auth,
      () => undefined
    )
    if (pending.current !== id) return
    if (auth === "signed_in") {
      await keep(id, name)
    } else if (auth === "unknown") {
      setStep({ type: "unsure", id, name })
    } else {
      drop(id)
    }
  }

  const shown = step ?? (current ? firstStep(start, current) : null)
  const signingIn = shown?.type === "signing_in" ? shown : null
  const cameFromWays = step !== null && firstStepIsWays(start, current)
  const back = cameFromWays ? () => setStep({ type: "ways" }) : close
  const backLabel = cameFromWays ? t("add.back") : t("add.cancel")

  const leave = () => {
    if (shown?.type === "unsure") drop(shown.id)
    else if (shown?.type !== "checking") close()
  }

  let title: string
  let description: string | null = null
  switch (shown?.type) {
    case "login":
      title = current?.sources.length
        ? t("ways.loginAnother")
        : t("ways.login", { agent })
      break
    case "provider":
    case "vendor_key":
    case "built_in":
      title = t(`ways.${shown.type}.title`, { agent })
      break
    case "unsure":
      title = t("add.unsureTitle")
      description = t("add.unsureHint")
      break
    case "same_account":
      title = t("add.sameTitle", { name: named(shown.other) })
      description = t("add.sameHint")
      break
    default:
      title = t("add.title", { agent })
  }

  return (
    <>
      <Dialog
        open={open && !signingIn}
        onOpenChange={(next) => {
          if (!next) leave()
        }}
      >
        <DialogContent
          className={cn(
            "max-h-[90vh] overflow-y-auto sm:max-w-lg",
            shown?.type === "provider" && "sm:max-w-xl"
          )}
        >
          {/* The question has one of its own. */}
          {shown?.type === "question" ? null : (
            <DialogHeader>
              <DialogTitle>{title}</DialogTitle>
              {description ? (
                <DialogDescription>{description}</DialogDescription>
              ) : null}
            </DialogHeader>
          )}
          {!current || !shown || shown.type === "checking" ? (
            <p
              role="status"
              className="flex items-center gap-2 text-sm text-muted-foreground"
            >
              <Loader2 aria-hidden className="size-4 animate-spin" />
              {shown?.type === "checking" ? t("add.checking") : t("loading")}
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
              onBack={() => {
                dropLogin()
                back()
              }}
              backLabel={backLabel}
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
          ) : shown.type === "unsure" ? (
            <DialogFooter>
              <Button variant="outline" onClick={() => drop(shown.id)}>
                {t("add.unsureDrop")}
              </Button>
              <Button onClick={() => void keep(shown.id, shown.name)}>
                {t("add.unsureKeep")}
              </Button>
            </DialogFooter>
          ) : shown.type === "same_account" ? (
            <SameAccount
              current={current}
              added={shown.added}
              other={shown.other}
              onKept={() => settle(shown.added.id)}
              onDropped={() => {
                onAdded?.(shown.other.id)
                close()
              }}
            />
          ) : shown.type === "question" ? (
            <AutoUseQuestion
              asked={shown.asked}
              kind={kind}
              onAnswered={close}
            />
          ) : null}
          {error ? <SettingsError>{error}</SettingsError> : null}
        </DialogContent>
      </Dialog>
      {signingIn ? (
        <AgentSignInDialog
          instance={signingIn.id}
          name={signingIn.name || agent}
          open={open}
          onOpenChange={(next) => {
            if (!next) void signInClosed(signingIn.id, signingIn.name)
          }}
          onSucceeded={() => void signedIn(signingIn.id, signingIn.name)}
        />
      ) : null}
    </>
  )
}

function firstStepIsWays(
  start: AddSourceDialogProps["start"],
  current: KindSources | null
): boolean {
  return current !== null && firstStep(start, current).type === "ways"
}

/**
 * The account just signed in to is in the list. Usually once is enough; one
 * address can have several plans, though, which only the user knows.
 */
function SameAccount({
  current,
  added,
  other,
  onKept,
  onDropped,
}: {
  current: KindSources
  added: SourceSummary
  other: SourceSummary
  onKept: () => void
  onDropped: () => void
}) {
  const t = useTranslations("SourceSettings.add")
  const [dropping, setDropping] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const { kind } = current
  // The list shows one row for the two, and removing it would remove both.
  const isOne = current.own_as === added.id && other.id === kind
  const drop = () => {
    if (isOne) {
      onDropped()
      return
    }
    setDropping(true)
    setError(null)
    removeSource(added.id)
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
        {isOne ? null : (
          <Button variant="outline" disabled={dropping} onClick={onKept}>
            {t("sameKeep")}
          </Button>
        )}
        <Button disabled={dropping} onClick={drop}>
          {dropping ? (
            <Loader2 aria-hidden className="size-3.5 animate-spin" />
          ) : null}
          {isOne ? t("done") : t("sameDrop")}
        </Button>
      </DialogFooter>
    </>
  )
}
