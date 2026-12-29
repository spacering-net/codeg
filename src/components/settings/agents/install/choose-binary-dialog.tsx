"use client"

import { useId, useState, type FormEvent } from "react"
import { useTranslations } from "next-intl"
import { CheckCircle2, Loader2, XCircle } from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
import { instanceKind } from "@/components/agents/readiness-row"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Label } from "@/components/ui/label"
import {
  parseReadinessSnapshot,
  type AgentInstanceId,
  type ReadinessSnapshot,
} from "@/lib/agent-contract"
import { chooseAgentBinary } from "@/lib/api/agent-readiness"
import {
  toLocalizedErrorMessage,
  type AppErrorTranslator,
} from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"

import { BinaryPathInput } from "./binary-path-input"
import type { InstallT } from "./install-labels"
import { chooseResult, type ChooseResult } from "./install-model"

export interface ChooseBinaryDialogProps {
  instance: AgentInstanceId
  open: boolean
  onOpenChange(open: boolean): void
  /** The snapshot choosing returned, for a list kept elsewhere. */
  onSnapshot?: (snapshot: ReadinessSnapshot) => void
}

type Outcome =
  | { type: "chosen"; snapshot: ReadinessSnapshot }
  // The backend refused the path; `message` is its reason.
  | { type: "refused"; message: string | null }

/**
 * "Choose an installed binary…": points an agent instance at a program the
 * user already has. The backend saves it as the instance's explicit path and
 * detects again; the dialog shows what that found — used, too old, known
 * broken, or not the agent — or why the path was refused.
 *
 * The same component serves `/mobile`.
 */
export function ChooseBinaryDialog({
  instance,
  open,
  onOpenChange,
  onSnapshot,
}: ChooseBinaryDialogProps) {
  const t = useTranslations("AgentInstall")
  const kind = instanceKind(instance)
  const agent = getAgentLabel(kind)
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-lg">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <span aria-hidden className="flex shrink-0">
              <AgentIcon agentType={kind} className="size-5" />
            </span>
            <span className="min-w-0 truncate">{t("choose.title")}</span>
          </DialogTitle>
          <DialogDescription>
            {t("choose.description", { agent })}
          </DialogDescription>
        </DialogHeader>
        {/* Mounted only while the dialog is open: each opening starts with
            an empty field. */}
        <ChooseBody
          key={instance}
          instance={instance}
          agent={agent}
          onClose={() => onOpenChange(false)}
          onSnapshot={onSnapshot}
        />
      </DialogContent>
    </Dialog>
  )
}

interface ChooseBodyProps {
  instance: AgentInstanceId
  agent: string
  onClose(): void
  onSnapshot?: (snapshot: ReadinessSnapshot) => void
}

function ChooseBody({ instance, agent, onClose, onSnapshot }: ChooseBodyProps) {
  const t = useTranslations("AgentInstall")
  const tRoot = useTranslations()
  const fieldId = useId()
  const [path, setPath] = useState("")
  const [submitting, setSubmitting] = useState(false)
  const [outcome, setOutcome] = useState<Outcome | null>(null)
  const trimmed = path.trim()

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (!trimmed || submitting) return
    setSubmitting(true)
    setOutcome(null)
    chooseAgentBinary(instance, trimmed).then(
      (value) => {
        setSubmitting(false)
        const snapshot = parseReadinessSnapshot(value)
        if (!snapshot) {
          setOutcome({ type: "refused", message: null })
          return
        }
        onSnapshot?.(snapshot)
        setOutcome({ type: "chosen", snapshot })
      },
      (err: unknown) => {
        setSubmitting(false)
        setOutcome({
          type: "refused",
          message: toLocalizedErrorMessage(
            err,
            tRoot as unknown as AppErrorTranslator
          ),
        })
      }
    )
  }

  const used =
    outcome?.type === "chosen" && chooseResult(outcome.snapshot) === "used"

  return (
    <>
      <div className="grid min-w-0 gap-3">
        <form onSubmit={submit} className="grid min-w-0 gap-2">
          <Label htmlFor={fieldId}>{t("choose.label", { agent })}</Label>
          <div className="flex flex-col gap-2 sm:flex-row">
            <div className="min-w-0 flex-1">
              <BinaryPathInput
                id={fieldId}
                value={path}
                onValueChange={setPath}
                placeholder={t("choose.placeholder")}
                disabled={submitting}
                browseLabel={t("choose.browse")}
              />
            </div>
            <Button type="submit" disabled={!trimmed || submitting}>
              {submitting && <Loader2 className="animate-spin" aria-hidden />}
              {t("choose.use")}
            </Button>
          </div>
        </form>
        {outcome && <ChooseOutcome t={t} agent={agent} outcome={outcome} />}
      </div>
      <DialogFooter>
        {used ? (
          <Button onClick={onClose}>{t("choose.done")}</Button>
        ) : (
          <Button variant="outline" onClick={onClose}>
            {t("choose.cancel")}
          </Button>
        )}
      </DialogFooter>
    </>
  )
}

interface ChooseOutcomeProps {
  t: InstallT
  agent: string
  outcome: Outcome
}

function ChooseOutcome({ t, agent, outcome }: ChooseOutcomeProps) {
  if (outcome.type === "refused") {
    return (
      <div role="alert" className="grid gap-1 text-sm">
        <p className="font-medium text-destructive">{t("choose.refused")}</p>
        {outcome.message && (
          <p className="break-words text-muted-foreground">{outcome.message}</p>
        )}
      </div>
    )
  }
  const { snapshot } = outcome
  const result = chooseResult(snapshot)
  if (result === "used") {
    return (
      <p role="status" className="flex items-start gap-2 text-sm">
        <CheckCircle2
          className="mt-0.5 size-4 shrink-0 text-emerald-500"
          aria-hidden
        />
        <span className="min-w-0 break-words">
          {snapshot.version
            ? t("choose.usedVersion", { agent, version: snapshot.version })
            : t("choose.used")}
        </span>
      </p>
    )
  }
  return (
    <p role="alert" className="flex items-start gap-2 text-sm">
      <XCircle
        className="mt-0.5 size-4 shrink-0 text-destructive"
        aria-hidden
      />
      <span className="min-w-0 break-words">
        {problemText(t, result, snapshot, agent)}
      </span>
    </p>
  )
}

function problemText(
  t: InstallT,
  result: Exclude<ChooseResult, "used">,
  snapshot: ReadinessSnapshot,
  agent: string
): string {
  switch (result) {
    case "too_old":
      return snapshot.version && snapshot.min_version
        ? t("choose.tooOldNeeds", {
            version: snapshot.version,
            min: snapshot.min_version,
          })
        : t("choose.tooOld")
    case "broken":
      return t("choose.broken")
    case "not_found":
      return t("choose.notFound", { agent })
  }
}
