"use client"

import { useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { Loader2 } from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { refreshAgentReadiness } from "@/lib/api/agent-readiness"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel, isCustomAgentType } from "@/lib/custom-agents"

import { kindOf, SignInPanel } from "./sign-in-panel"

export interface AgentSignInDialogProps {
  instance: AgentInstanceId
  /** What is being signed in to, as the title says it; absent: the agent. */
  name?: string
  open: boolean
  onOpenChange(open: boolean): void
  /** Called once when the sign-in is done, before the dialog closes. */
  onSucceeded?(): void
  /** Closes by itself a moment after the sign-in is done: what was waiting for
   *  it goes on. */
  closeWhenDone?: boolean
}

/**
 * Signs an agent instance in, whatever the method: opening the dialog starts
 * a sign-in, or joins the one that goes on. Closing it ends nothing; it is
 * told of when it is done. It never sends anything again by itself: after a
 * failure the user chooses to try again. For a custom agent there is no
 * sign-in to start; it says how to do it.
 *
 * The same component serves `/mobile`; the one difference there is the
 * terminal's key bar.
 */
export function AgentSignInDialog({
  instance,
  name,
  open,
  onOpenChange,
  onSucceeded,
  closeWhenDone,
}: AgentSignInDialogProps) {
  const t = useTranslations("AgentAuth")
  const kind = kindOf(instance)
  const agent = name || getAgentLabel(kind)
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        className="max-w-lg has-[[data-slot=sign-in-terminal]]:max-w-2xl"
        // A stray click beside the dialog must not close it on a user who is
        // about to paste a code; Esc and the buttons do.
        onInteractOutside={(event) => event.preventDefault()}
      >
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <AgentIcon agentType={kind} className="size-5 shrink-0" />
            <span className="min-w-0 truncate">{t("title", { agent })}</span>
          </DialogTitle>
          <DialogDescription>{t("description", { agent })}</DialogDescription>
        </DialogHeader>
        {/* Mounted only while the dialog is open: opening starts a sign-in. */}
        {isCustomAgentType(kind) ? (
          <OwnCommandBody
            key={instance}
            instance={instance}
            onClose={() => onOpenChange(false)}
            onSucceeded={onSucceeded}
          />
        ) : (
          <SignInPanel
            key={instance}
            instance={instance}
            agent={agent}
            onClose={() => onOpenChange(false)}
            onSucceeded={onSucceeded}
            closeWhenDone={closeWhenDone}
          />
        )}
      </DialogContent>
    </Dialog>
  )
}

/** What "I'm done" found when it looked again. */
type Recheck =
  | { state: "idle" }
  | { state: "checking" }
  /** Readiness says signed out: the steps aren't finished. */
  | { state: "signed_out" }
  | { state: "error"; message: string }

/**
 * A custom agent: Codeg knows no command to sign it in with, so the user does
 * that outside. Whether it went through can't be told either, so their word
 * counts, and what is asked again is only what Codeg had noted against it.
 */
function OwnCommandBody({
  instance,
  onClose,
  onSucceeded,
}: {
  instance: AgentInstanceId
  onClose(): void
  onSucceeded?(): void
}) {
  const t = useTranslations("AgentAuth")
  const agent = getAgentLabel(kindOf(instance))
  const [recheck, setRecheck] = useState<Recheck>({ state: "idle" })
  const open = useRef(false)
  useEffect(() => {
    open.current = true
    return () => {
      open.current = false
    }
  }, [])
  const done = async () => {
    setRecheck({ state: "checking" })
    let next: Recheck | null = null
    try {
      const snapshots = await refreshAgentReadiness(instance)
      const auth = snapshots.find((s) => s.instance === instance)?.auth
      if (auth === "signed_out") next = { state: "signed_out" }
    } catch (error) {
      next = { state: "error", message: toErrorMessage(error) }
    }
    if (!open.current) return
    if (next) {
      setRecheck(next)
      return
    }
    onSucceeded?.()
    onClose()
  }
  return (
    <>
      <div className="grid min-w-0 gap-2">
        <p className="font-medium">{t("ownCommand.title", { agent })}</p>
        <p className="text-sm text-muted-foreground">
          {t("ownCommand.body", { agent })}
        </p>
        <RecheckNote recheck={recheck} />
      </div>
      <DialogFooter>
        <Button variant="outline" onClick={onClose}>
          {t("close")}
        </Button>
        <Button
          disabled={recheck.state === "checking"}
          onClick={() => void done()}
        >
          {t("terminal.done")}
        </Button>
      </DialogFooter>
    </>
  )
}

function RecheckNote({ recheck }: { recheck: Recheck }) {
  const t = useTranslations("AgentAuth")
  switch (recheck.state) {
    case "idle":
      return null
    case "checking":
      return (
        <p
          role="status"
          className="flex items-center gap-2 text-sm text-muted-foreground"
        >
          <Loader2 className="size-4 animate-spin" />
          {t("verifying")}
        </p>
      )
    case "signed_out":
      return (
        <p role="status" className="text-sm text-muted-foreground">
          {t("ownCommand.notYet")}
        </p>
      )
    case "error":
      return (
        <p role="alert" className="text-sm break-words text-destructive">
          {t("ownCommand.checkFailed", { error: recheck.message })}
        </p>
      )
  }
}
