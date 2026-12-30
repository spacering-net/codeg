"use client"

import { useEffect, useRef, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { CheckCircle2, CircleSlash, Loader2, XCircle } from "lucide-react"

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
import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type SignInFlow,
} from "@/lib/agent-contract"
import { refreshAgentReadiness } from "@/lib/api/agent-readiness"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel, isCustomAgentType } from "@/lib/custom-agents"
import { isDesktop, openUrl } from "@/lib/platform"

import { CODEX_KIND, OTHER_METHODS, otherMethod } from "./sign-in-flow"
import {
  BrowserPane,
  DeviceCodePane,
  PasteCodePane,
  RecheckNote,
  TerminalPane,
  UnknownPane,
} from "./sign-in-panes"
import {
  useAgentSignIn,
  type AgentSignIn,
  type RecheckState,
} from "./use-agent-sign-in"

export interface AgentSignInDialogProps {
  instance: AgentInstanceId
  /** What is being signed in to, as the title says it; absent: the agent. */
  name?: string
  open: boolean
  onOpenChange(open: boolean): void
  /** Called once when the sign-in is done, before the dialog closes. */
  onSucceeded?(): void
}

/**
 * Signs an agent instance in, whatever the method: opening the dialog starts
 * a sign-in, and the backend's `SignInFlow` says what to show — continue in
 * the browser, a device code, a code to paste back, or a terminal. Closing it
 * before the backend has finished cancels the sign-in. It never sends
 * anything again by itself: after a failure the user chooses to try again.
 * For a custom agent there is no sign-in to start; it says how to do it.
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
}: AgentSignInDialogProps) {
  const t = useTranslations("AgentAuth")
  const kind = kindOf(instance)
  const agent = name || getAgentLabel(kind)
  const Body = isCustomAgentType(kind) ? OwnCommandBody : SignInBody
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        className="max-w-lg has-[[data-slot=sign-in-terminal]]:max-w-2xl"
        // A stray click beside the dialog must not cancel a sign-in the user
        // is finishing somewhere else; Esc and the buttons still close it.
        onInteractOutside={(event) => event.preventDefault()}
      >
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <AgentIcon agentType={kind} className="size-5 shrink-0" />
            <span className="min-w-0 truncate">{t("title", { agent })}</span>
          </DialogTitle>
          <DialogDescription>{t("description", { agent })}</DialogDescription>
        </DialogHeader>
        {/* Mounted only while the dialog is open, so opening starts a fresh
            sign-in and closing cancels it. */}
        <Body
          key={instance}
          instance={instance}
          agent={agent}
          onClose={() => onOpenChange(false)}
          onSucceeded={onSucceeded}
        />
      </DialogContent>
    </Dialog>
  )
}

function kindOf(instance: AgentInstanceId): string {
  return parseAgentInstanceId(instance)?.kind ?? instance
}

interface SignInBodyProps {
  instance: AgentInstanceId
  agent: string
  onClose(): void
  onSucceeded?(): void
}

/**
 * A custom agent: Codeg knows no command to sign it in with, so the user does
 * that outside. Whether it went through can't be told either, so their word
 * counts, and what is asked again is only what Codeg had noted against it.
 */
function OwnCommandBody({ instance, onClose, onSucceeded }: SignInBodyProps) {
  const t = useTranslations("AgentAuth")
  const agent = getAgentLabel(kindOf(instance))
  const [recheck, setRecheck] = useState<RecheckState>({ state: "idle" })
  const open = useRef(false)
  useEffect(() => {
    open.current = true
    return () => {
      open.current = false
    }
  }, [])
  const done = async () => {
    setRecheck({ state: "checking" })
    let next: RecheckState | null = null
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

function SignInBody({
  instance,
  agent,
  onClose,
  onSucceeded,
}: SignInBodyProps) {
  const t = useTranslations("AgentAuth")
  const signIn = useAgentSignIn(instance)
  const { flow } = signIn
  const told = useRef(false)
  useEffect(() => {
    if (flow.phase !== "succeeded" || told.current) return
    told.current = true
    onSucceeded?.()
  }, [flow.phase, onSucceeded])
  const interaction = flow.interaction
  const terminal = interaction?.type === "terminal"
  const waiting = flow.phase === "waiting"
  const page = waiting && interaction?.type === "browser" ? interaction.url : ""
  const opened = useRef("")
  useEffect(() => {
    if (flow.phase === "starting") opened.current = ""
    // A browser lets no page open another one by itself: there it is a button.
    if (!page || page === opened.current || !isDesktop()) return
    opened.current = page
    openUrl(page).catch((err: unknown) => {
      // Its link is shown, too.
      console.error("[AgentSignIn] the browser wasn't opened:", err)
    })
  }, [flow.phase, page])
  const working = waiting || flow.phase === "verifying"
  // The terminal stays while the backend checks the sign-in and after a
  // failure: its output is usually why.
  const showPane =
    !!interaction &&
    (waiting || (terminal && (working || flow.phase === "failed")))

  const footer: ReactNode[] = []
  if (flow.phase === "succeeded") {
    footer.push(
      <Button key="done" onClick={onClose}>
        {t("done")}
      </Button>
    )
  } else if (flow.phase === "failed" || flow.phase === "cancelled") {
    footer.push(
      <Button key="close" variant="outline" onClick={onClose}>
        {t("close")}
      </Button>,
      <Button key="retry" onClick={() => signIn.restart()}>
        {t("tryAgain")}
      </Button>
    )
  } else {
    const other = waiting ? otherMethod(kindOf(instance), interaction) : null
    if (other) {
      footer.push(
        <Button
          key="other"
          variant="ghost"
          className="sm:mr-auto"
          onClick={() => signIn.restart(OTHER_METHODS[other])}
        >
          {other === "code" ? t("useCode") : t("useTerminal")}
        </Button>
      )
    }
    const unknown = waiting && interaction?.type === "unknown"
    footer.push(
      <Button key="cancel" variant="outline" onClick={onClose}>
        {unknown ? t("close") : t("cancel")}
      </Button>
    )
    if (terminal && working) {
      footer.push(
        <Button
          key="recheck"
          disabled={signIn.recheck.state === "checking"}
          onClick={signIn.recheckSignIn}
        >
          {t("terminal.done")}
        </Button>
      )
    }
  }

  return (
    <>
      <div aria-live="polite" className="grid min-w-0 gap-4">
        <FlowStatus flow={flow} agent={agent} />
        {showPane && <InteractionPane flow={flow} signIn={signIn} />}
      </div>
      <DialogFooter>{footer}</DialogFooter>
    </>
  )
}

/** The phase line: progress, or how the sign-in ended. */
function FlowStatus({ flow, agent }: { flow: SignInFlow; agent: string }) {
  const t = useTranslations("AgentAuth")
  switch (flow.phase) {
    case "starting":
      return <ProgressLine label={t("starting")} />
    case "waiting":
      return flow.interaction ? null : <ProgressLine label={t("waiting")} />
    case "verifying":
      return <ProgressLine label={t("verifying")} />
    case "succeeded":
      return (
        <Outcome
          icon={<CheckCircle2 className="size-5 text-emerald-500" />}
          title={t("succeeded.title")}
          body={t("succeeded.body", { agent })}
        />
      )
    case "failed": {
      const { failure } = flow
      return (
        <Outcome
          icon={<XCircle className="size-5 text-destructive" />}
          title={t("failed.title")}
          body={
            failure && failure !== "unknown"
              ? t(`failed.${failure}`, {
                  // What is missing is the agent, not the source.
                  agent:
                    failure === "not_installed"
                      ? getAgentLabel(kindOf(flow.instance))
                      : agent,
                })
              : flow.error || t("failed.noDetail")
          }
        />
      )
    }
    case "cancelled":
      return (
        <Outcome
          icon={<CircleSlash className="size-5 text-muted-foreground" />}
          title={t("cancelled.title")}
          body={t("cancelled.body")}
        />
      )
  }
}

function ProgressLine({ label }: { label: string }) {
  return (
    <p
      role="status"
      className="flex items-center gap-2 text-sm text-muted-foreground"
    >
      <Loader2 className="size-4 shrink-0 animate-spin" />
      {label}
    </p>
  )
}

interface OutcomeProps {
  icon: ReactNode
  title: string
  body: string
}

function Outcome({ icon, title, body }: OutcomeProps) {
  return (
    <div role="status" className="flex items-start gap-3">
      <span className="mt-0.5 shrink-0">{icon}</span>
      <div className="grid min-w-0 gap-1">
        <p className="font-medium">{title}</p>
        <p className="text-sm break-words text-muted-foreground">{body}</p>
      </div>
    </div>
  )
}

interface InteractionPaneProps {
  flow: SignInFlow
  signIn: AgentSignIn
}

/** What the user does to sign in, as the backend asked for it. */
function InteractionPane({ flow, signIn }: InteractionPaneProps) {
  const interaction = flow.interaction
  if (!interaction) return null
  // A failed flow's error is already the outcome line.
  const error = flow.phase === "failed" ? undefined : flow.error
  switch (interaction.type) {
    case "browser":
      return <BrowserPane url={interaction.url} error={error} />
    case "device_code":
      return (
        <DeviceCodePane
          url={interaction.url}
          userCode={interaction.user_code}
          codex={kindOf(flow.instance) === CODEX_KIND}
          error={error}
        />
      )
    case "paste_code":
      return (
        <PasteCodePane
          url={interaction.url}
          submitting={signIn.submitting}
          error={signIn.submitError ?? error}
          onSubmit={signIn.submitCode}
        />
      )
    case "terminal":
      return (
        <TerminalPane
          instance={flow.instance}
          interaction={interaction}
          recheck={signIn.recheck}
          error={error}
        />
      )
    case "unknown":
      return <UnknownPane />
  }
}
