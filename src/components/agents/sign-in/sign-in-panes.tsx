"use client"

import { useState, type FormEvent } from "react"
import { useTranslations } from "next-intl"
import { Copy, ExternalLink, Loader2 } from "lucide-react"
import { toast } from "sonner"

import { TerminalView } from "@/components/terminal/terminal-view"
import { BrowserLink } from "@/components/ui/browser-link"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useIsMobile } from "@/hooks/use-mobile"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { isDesktop } from "@/lib/platform"
import { copyTextToClipboard } from "@/lib/utils"

import { signInTerminalId, type TerminalInteraction } from "./sign-in-flow"
import type { RecheckState } from "./use-agent-sign-in"

/**
 * A sign-in page to open. It opens wherever the user is — the system browser
 * on the desktop, the phone's own browser in the Codeg app — never on the
 * computer for a remote client.
 */
function SignInLink({ url }: { url: string }) {
  return (
    <BrowserLink
      href={url}
      className="inline-flex max-w-full items-start gap-1.5 text-sm text-primary underline-offset-4 hover:underline"
    >
      <ExternalLink className="mt-0.5 size-3.5 shrink-0" />
      {/* A sign-in address runs to hundreds of characters: on a phone it
          would push the code's field off the screen. */}
      <span className="min-w-0 break-all max-sm:line-clamp-2">{url}</span>
    </BrowserLink>
  )
}

function PaneError({ message }: { message: string | null | undefined }) {
  if (!message) return null
  return (
    <p role="alert" className="text-sm break-words text-destructive">
      {message}
    </p>
  )
}

interface BrowserPaneProps {
  url: string
  error?: string
}

/** The browser on this computer (local clients only): the desktop app opened
 *  it, a page can only offer to. */
export function BrowserPane({ url, error }: BrowserPaneProps) {
  const t = useTranslations("AgentAuth")
  return (
    <div data-slot="sign-in-browser" className="grid min-w-0 gap-2">
      <p className="font-medium">{t("browser.title")}</p>
      {isDesktop() ? (
        <>
          <p className="text-sm text-muted-foreground">{t("browser.body")}</p>
          <p className="text-xs text-muted-foreground">
            {t("browser.fallback")}
          </p>
          <SignInLink url={url} />
        </>
      ) : (
        <>
          <p className="text-sm text-muted-foreground">
            {t("browser.bodyWeb")}
          </p>
          <Button asChild className="justify-self-start">
            <BrowserLink href={url}>
              <ExternalLink aria-hidden />
              {t("browser.open")}
            </BrowserLink>
          </Button>
        </>
      )}
      <PaneError message={error} />
    </div>
  )
}

interface DeviceCodePaneProps {
  url: string
  userCode: string
  /** A ChatGPT account takes codes only once that is turned on. */
  codex: boolean
  error?: string
}

/** Open `url` on any device and enter the code there. */
export function DeviceCodePane({
  url,
  userCode,
  codex,
  error,
}: DeviceCodePaneProps) {
  const t = useTranslations("AgentAuth")
  const copy = async () => {
    if (await copyTextToClipboard(userCode)) {
      toast.success(t("deviceCode.copied"))
    }
  }
  return (
    <div data-slot="sign-in-device-code" className="grid min-w-0 gap-3">
      <p className="font-medium">{t("deviceCode.title")}</p>
      <p className="text-sm text-muted-foreground">{t("deviceCode.body")}</p>
      <SignInLink url={url} />
      <div className="flex flex-wrap items-center justify-between gap-3 rounded-2xl border bg-muted/40 px-4 py-3">
        <code className="font-mono text-2xl font-semibold tracking-widest break-all select-all">
          {userCode}
        </code>
        <Button variant="outline" size="sm" onClick={() => void copy()}>
          <Copy />
          {t("deviceCode.copy")}
        </Button>
      </div>
      {codex && (
        <p className="text-xs text-muted-foreground">
          {t("deviceCode.codexHint")}
        </p>
      )}
      <PaneError message={error} />
    </div>
  )
}

interface PasteCodePaneProps {
  url: string
  submitting: boolean
  error: string | null | undefined
  onSubmit(code: string): void
}

/** Open `url` on any device, sign in, then paste the code it shows. */
export function PasteCodePane({
  url,
  submitting,
  error,
  onSubmit,
}: PasteCodePaneProps) {
  const t = useTranslations("AgentAuth")
  const [code, setCode] = useState("")
  const trimmed = code.trim()
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (!trimmed || submitting) return
    onSubmit(trimmed)
  }
  return (
    <div data-slot="sign-in-paste-code" className="grid min-w-0 gap-3">
      <p className="font-medium">{t("pasteCode.title")}</p>
      <p className="text-sm text-muted-foreground">{t("pasteCode.body")}</p>
      <SignInLink url={url} />
      <form onSubmit={submit} className="flex flex-col gap-2 sm:flex-row">
        <Input
          value={code}
          onChange={(event) => setCode(event.target.value)}
          aria-label={t("pasteCode.label")}
          placeholder={t("pasteCode.placeholder")}
          autoComplete="off"
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          className="min-w-0 flex-1 font-mono"
        />
        <Button type="submit" disabled={!trimmed || submitting}>
          {submitting && <Loader2 className="animate-spin" />}
          {t("pasteCode.submit")}
        </Button>
      </form>
      <PaneError message={error} />
    </div>
  )
}

interface TerminalPaneProps {
  instance: AgentInstanceId
  interaction: TerminalInteraction
  recheck: RecheckState
  error?: string
}

/**
 * The PTY the backend started for the sign-in command, attached by id. The
 * view never spawns one itself: the command has to run with the instance's
 * environment, which only the backend has. The backend owns the PTY, so
 * closing the view leaves it to `cancelAgentSignIn`.
 */
export function TerminalPane({
  instance,
  interaction,
  recheck,
  error,
}: TerminalPaneProps) {
  const t = useTranslations("AgentAuth")
  // A touch screen types with an on-screen keyboard that has no Esc, Tab or
  // arrows: the terminal's key bar supplies them, as in the terminal panel.
  const mobileUi = useMobileUi()
  const touch = useIsMobile() || mobileUi
  return (
    // Terminal output isn't announced; the status lines around it are.
    <div
      data-slot="sign-in-terminal"
      aria-live="off"
      className="grid min-w-0 gap-2"
    >
      <p className="font-medium">{t("terminal.title")}</p>
      <p className="text-sm text-muted-foreground">{t("terminal.body")}</p>
      {interaction.command && (
        <code className="rounded-lg bg-muted/40 px-2 py-1 font-mono text-xs break-all">
          {interaction.command}
        </code>
      )}
      <div className="relative h-72 min-w-0 overflow-hidden rounded-xl border bg-background">
        <TerminalView
          terminalId={signInTerminalId(instance, interaction)}
          workingDir=""
          attach
          spawnOnMissing={false}
          reuseCompleted
          isActive
          isVisible
          keybarVisible={touch}
        />
      </div>
      <RecheckNote recheck={recheck} />
      <PaneError message={error} />
    </div>
  )
}

export function RecheckNote({ recheck }: { recheck: RecheckState }) {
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
          {t("terminal.checking")}
        </p>
      )
    case "signed_out":
      return (
        <p role="status" className="text-sm text-muted-foreground">
          {t("terminal.notYet")}
        </p>
      )
    case "unknown":
      return (
        <p role="status" className="text-sm text-muted-foreground">
          {t("terminal.cantTell")}
        </p>
      )
    case "error":
      return (
        <p role="alert" className="text-sm break-words text-destructive">
          {t("terminal.checkFailed", { error: recheck.message })}
        </p>
      )
  }
}

/** A method this version of Codeg doesn't know how to show. */
export function UnknownPane() {
  const t = useTranslations("AgentAuth")
  return (
    <div data-slot="sign-in-unknown" className="grid min-w-0 gap-2">
      <p className="font-medium">{t("unknown.title")}</p>
      <p className="text-sm text-muted-foreground">{t("unknown.body")}</p>
    </div>
  )
}
