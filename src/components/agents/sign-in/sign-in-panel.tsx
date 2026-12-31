"use client"

import { useEffect, useRef, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { CheckCircle2, CircleSlash, XCircle } from "lucide-react"

import { useSourceName } from "@/components/agents/source-picker"
import { Button } from "@/components/ui/button"
import { DialogFooter } from "@/components/ui/dialog"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type SignInFlow,
} from "@/lib/agent-contract"
import {
  applyReadinessFix,
  listAgentReadiness,
} from "@/lib/api/agent-readiness"
import { openSettingsWindow } from "@/lib/api"
import { isOnCodegsComputer } from "@/lib/codegs-computer"
import { getAgentLabel } from "@/lib/custom-agents"
import { isDesktop, openUrl } from "@/lib/platform"
import { findSource } from "@/lib/source-label"
import { refreshSources, useSourcesStore } from "@/stores/sources-store"

import {
  CODEX_KIND,
  isFinished,
  OTHER_METHODS,
  otherMethods,
} from "./sign-in-flow"
import {
  BrowserPane,
  DeviceCodePane,
  PaneError,
  PasteCodePane,
  TerminalPane,
  UnknownPane,
  Waiting,
} from "./sign-in-panes"
import { useAgentSignIn, type AgentSignIn } from "./use-agent-sign-in"

export function kindOf(instance: AgentInstanceId): string {
  return parseAgentInstanceId(instance)?.kind ?? instance
}

export interface SignInPanelProps {
  instance: AgentInstanceId
  /** What is being signed in to, as it is called. */
  agent: string
  /** One the caller has just started; absent: this starts it, or joins the
   *  one that goes on. */
  started?: SignInFlow | null
  /** The button that ends the window; the sign-in may go on. */
  onClose(): void
  /** Called once when the sign-in is done. */
  onSucceeded?(): void
  /** Closes by itself a moment after that. */
  closeWhenDone?: boolean
  /** Adds the login anew: nothing is left of the one that wasn't finished.
   *  Absent: this is a source, which is signed in to again. */
  onStartOver?(): void
}

/** The account `instance` is signed in to, as last read. */
function accountOf(instance: AgentInstanceId): string | undefined {
  return findSource(useSourcesStore.getState().kinds, instance)?.account
}

/** How long "Signed in" is shown before a window closes by itself. */
const CLOSE_AFTER_MS = 1_000

/**
 * A sign-in, whatever the method, as the content of a dialog, buttons
 * included. The one every surface shows: settings, the welcome page, a
 * conversation's card and an agent's page, on the desktop and the phone. It
 * goes on when this goes away; only its own button cancels it.
 */
export function SignInPanel({
  instance,
  agent,
  started,
  onClose,
  onSucceeded,
  closeWhenDone = false,
  onStartOver,
}: SignInPanelProps) {
  const t = useTranslations("AgentAuth")
  const signIn = useAgentSignIn(instance, started)
  const [accountBefore] = useState(() => accountOf(instance))
  const { flow } = signIn
  const { interaction } = flow
  const done = flow.phase === "succeeded"
  const told = useRef(false)
  useEffect(() => {
    if (!done || told.current) return
    told.current = true
    onSucceeded?.()
  }, [done, onSucceeded])
  const close = useRef(onClose)
  useEffect(() => {
    close.current = onClose
  })
  useEffect(() => {
    if (!done || !closeWhenDone) return
    const timer = setTimeout(() => close.current(), CLOSE_AFTER_MS)
    return () => clearTimeout(timer)
  }, [done, closeWhenDone])
  useOpensPage(flow)

  const waiting = flow.phase === "waiting"
  // The terminal stays while the backend checks the sign-in and after a
  // failure: its output is usually why.
  const showPane =
    !!interaction &&
    (waiting ||
      (interaction.type === "terminal" &&
        (flow.phase === "verifying" || flow.phase === "failed")))
  return (
    <>
      <div aria-live="polite" className="grid min-w-0 gap-4">
        <FlowStatus
          flow={flow}
          agent={agent}
          signIn={signIn}
          accountBefore={accountBefore}
        />
        {showPane && <InteractionPane flow={flow} signIn={signIn} />}
        {isFinished(flow.phase) || interaction?.type === "paste_code" ? null : (
          <PaneError message={signIn.submitError} />
        )}
        {waiting ? (
          <p className="text-xs leading-5 text-muted-foreground">
            {t("goesOn")}
          </p>
        ) : null}
      </div>
      <PanelFooter
        flow={flow}
        signIn={signIn}
        onClose={onClose}
        onStartOver={onStartOver}
      />
    </>
  )
}

/** Opens the page of a sign-in that comes back to this computer, once. */
function useOpensPage(flow: SignInFlow) {
  const { interaction, phase } = flow
  const page =
    phase === "waiting" && interaction?.type === "browser"
      ? interaction.url
      : ""
  const opened = useRef("")
  useEffect(() => {
    if (phase === "starting") opened.current = ""
    // A browser lets no page open another one by itself: there it is a button.
    if (!page || page === opened.current) return
    if (!isDesktop() || !isOnCodegsComputer()) return
    opened.current = page
    openUrl(page).catch((err: unknown) => {
      // It can be opened again from the window.
      console.error("[AgentSignIn] the browser wasn't opened:", err)
    })
  }, [phase, page])
}

function PanelFooter({
  flow,
  signIn,
  onClose,
  onStartOver,
}: {
  flow: SignInFlow
  signIn: AgentSignIn
  onClose(): void
  onStartOver?(): void
}) {
  const t = useTranslations("AgentAuth")
  const { failure, interaction, phase } = flow
  const kind = kindOf(flow.instance)
  const off = useTurnedOff(flow)
  if (phase === "succeeded") {
    return (
      <DialogFooter>
        <Button onClick={onClose}>{t("done")}</Button>
      </DialogFooter>
    )
  }
  // The user's word, where Codeg can't tell.
  const confirm = flow.can_confirm ? (
    <Button disabled={signIn.submitting} onClick={signIn.confirm}>
      {t("terminal.done")}
    </Button>
  ) : null
  if (phase === "failed" || phase === "cancelled") {
    const gone = phase === "cancelled" || failure === "timed_out"
    const again = gone && onStartOver ? onStartOver : () => signIn.restart()
    const turnOn = () =>
      void applyReadinessFix(off ?? flow.instance, "enable")
        .catch(() => {})
        .then(() => signIn.restart())
    let next: ReactNode = (
      <Button variant={confirm ? "outline" : "default"} onClick={again}>
        {t(failure === "timed_out" ? "signInAgain" : "tryAgain")}
      </Button>
    )
    if (off) next = <Button onClick={turnOn}>{t("turnOn")}</Button>
    if (failure === "own_folder_only") next = null
    return (
      <DialogFooter>
        <Button
          variant="outline"
          onClick={() => {
            signIn.cancel()
            onClose()
          }}
        >
          {t("close")}
        </Button>
        {failure === "not_installed" ? (
          <Button
            variant="outline"
            onClick={() =>
              void openSettingsWindow("agents", { agentType: kind })
            }
          >
            {t("install")}
          </Button>
        ) : null}
        {next}
        {confirm}
      </DialogFooter>
    )
  }
  const others = phase === "waiting" ? otherMethods(kind, interaction) : []
  return (
    <DialogFooter>
      {others.length > 0 ? (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button variant="ghost" className="sm:-ms-3 sm:me-auto">
              {t("otherWays")}
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="start">
            {others.map((other) => (
              <DropdownMenuItem
                key={other}
                onSelect={() => signIn.restart(OTHER_METHODS[other])}
              >
                {t(other === "code" ? "useCode" : "useTerminal")}
              </DropdownMenuItem>
            ))}
          </DropdownMenuContent>
        </DropdownMenu>
      ) : null}
      <Button
        variant="outline"
        onClick={() => {
          signIn.cancel()
          onClose()
        }}
      >
        {t("cancel")}
      </Button>
      {phase === "waiting" ? confirm : null}
    </DialogFooter>
  )
}

/** What is turned off, when that is why the sign-in didn't start: the source,
 *  or its agent. */
function useTurnedOff(flow: SignInFlow): AgentInstanceId | null {
  const [off, setOff] = useState<AgentInstanceId | null>(null)
  const { instance, phase } = flow
  const unexplained = phase === "failed" && !flow.failure
  useEffect(() => {
    if (!unexplained) return
    let live = true
    listAgentReadiness().then(
      (list) => {
        const isOff = (id: string) =>
          list.some(
            ({ instance: one, launch }) =>
              one === id &&
              launch.type === "blocked" &&
              launch.reason === "disabled"
          )
        const kind = kindOf(instance)
        if (live) setOff([kind, instance].find(isOff) ?? null)
      },
      () => {}
    )
    return () => {
      live = false
    }
  }, [instance, unexplained])
  return unexplained ? off : null
}

/** The phase line: progress, or how the sign-in ended. */
function FlowStatus({
  flow,
  agent,
  signIn,
  accountBefore,
}: {
  flow: SignInFlow
  agent: string
  signIn: AgentSignIn
  accountBefore: string | undefined
}) {
  const t = useTranslations("AgentAuth")
  switch (flow.phase) {
    case "starting":
      return flow.waiting_for ? (
        <WaitsFor
          other={flow.waiting_for.instance}
          onCancel={signIn.cancelOther}
        />
      ) : (
        <Waiting label={t("starting")} />
      )
    case "waiting":
      return flow.interaction ? null : <Waiting label={t("waiting")} />
    case "verifying":
      return <Waiting label={t("verifying")} />
    case "succeeded":
      return (
        <SignedIn
          instance={flow.instance}
          agent={agent}
          before={accountBefore}
        />
      )
    case "failed": {
      const { failure } = flow
      return (
        <Outcome
          icon={<XCircle className="size-5 text-destructive" />}
          title={t(
            failure === "cannot_tell"
              ? "failed.cannotTellTitle"
              : "failed.title"
          )}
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

/** Another sign-in to the same login has its turn first. */
function WaitsFor({
  other,
  onCancel,
}: {
  other: AgentInstanceId
  onCancel(): void
}) {
  const t = useTranslations("AgentAuth")
  const nameOf = useSourceName()
  return (
    <div className="flex flex-wrap items-center justify-between gap-2">
      <Waiting label={t("waitingFor", { name: nameOf(other) })} />
      <Button size="sm" variant="outline" onClick={onCancel}>
        {t("cancelOther")}
      </Button>
    </div>
  )
}

/** Whose account it is now, and whose it was when that is another one. */
function SignedIn({
  instance,
  agent,
  before,
}: {
  instance: AgentInstanceId
  agent: string
  before: string | undefined
}) {
  const t = useTranslations("AgentAuth")
  const [now, setNow] = useState<string | undefined>()
  useEffect(() => {
    let live = true
    void refreshSources(kindOf(instance)).then(() => {
      if (live) setNow(accountOf(instance))
    })
    return () => {
      live = false
    }
  }, [instance])
  return (
    <Outcome
      icon={<CheckCircle2 className="size-5 text-emerald-500" />}
      title={now ? t("succeeded.as", { account: now }) : t("succeeded.title")}
      body={
        now && before && now !== before
          ? t("succeeded.changed", { before, now })
          : t("succeeded.body", { agent })
      }
    />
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
        <p className="font-medium break-words">{title}</p>
        <p className="text-sm break-words text-muted-foreground">{body}</p>
      </div>
    </div>
  )
}

/** What the user does to sign in, as the backend asked for it. */
function InteractionPane({
  flow,
  signIn,
}: {
  flow: SignInFlow
  signIn: AgentSignIn
}) {
  const interaction = flow.interaction
  if (!interaction) return null
  // A failed flow's error is already the outcome line.
  const ended = flow.phase === "failed"
  const error = ended ? undefined : flow.error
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
          ended={ended}
          error={error}
        />
      )
    case "unknown":
      return <UnknownPane />
  }
}
