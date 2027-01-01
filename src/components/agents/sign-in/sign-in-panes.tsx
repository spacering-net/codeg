"use client"

import {
  useEffect,
  useState,
  type FormEvent,
  type ReactNode,
  type SyntheticEvent,
} from "react"
import { useTranslations } from "next-intl"
import {
  ChevronRight,
  ClipboardPaste,
  Copy,
  ExternalLink,
  Loader2,
} from "lucide-react"
import { toast } from "sonner"

import { SettingsError } from "@/components/shared/settings-section"
import { TerminalView } from "@/components/terminal/terminal-view"
import { BrowserLink } from "@/components/ui/browser-link"
import { Button } from "@/components/ui/button"
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import { Input } from "@/components/ui/input"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useIsMobile } from "@/hooks/use-mobile"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { isOnCodegsComputer } from "@/lib/codegs-computer"
import { isDesktop } from "@/lib/platform"
import { copyTextToClipboard } from "@/lib/utils"

import { signInTerminalId, type TerminalInteraction } from "./sign-in-flow"

/** Opens a sign-in page wherever the user is: the system browser on the
 *  desktop, the phone's own in the Codeg app. */
function OpenPage({
  url,
  label,
  variant,
}: {
  url: string
  label: string
  variant?: "outline"
}) {
  return (
    <Button asChild variant={variant}>
      <BrowserLink href={url}>
        <ExternalLink aria-hidden />
        {label}
      </BrowserLink>
    </Button>
  )
}

/** The address runs to hundreds of characters: it is copied, not shown. */
function CopyLink({ url }: { url: string }) {
  const t = useTranslations("AgentAuth")
  const copy = async () => {
    if (await copyTextToClipboard(url)) toast.success(t("linkCopied"))
  }
  return (
    <Button type="button" variant="ghost" onClick={() => void copy()}>
      <Copy aria-hidden />
      {t("copyLink")}
    </Button>
  )
}

export function PaneError({ message }: { message: string | null | undefined }) {
  if (!message) return null
  return <SettingsError>{message}</SettingsError>
}

interface BrowserPaneProps {
  url: string
  error?: string
}

/** The browser on the computer Codeg runs on: the desktop app opened it, a
 *  page there offers to, and one elsewhere can only say so. */
export function BrowserPane({ url, error }: BrowserPaneProps) {
  const t = useTranslations("AgentAuth")
  const here = isOnCodegsComputer()
  return (
    <div data-slot="sign-in-browser" className="grid min-w-0 gap-3">
      <p className="text-sm">
        {t(here ? "browser.body" : "browser.elsewhere")}
      </p>
      {here ? (
        <div className="flex flex-wrap items-center gap-2">
          <OpenPage
            url={url}
            label={t(isDesktop() ? "browser.reopen" : "openPage")}
            variant={isDesktop() ? "outline" : undefined}
          />
          <CopyLink url={url} />
        </div>
      ) : null}
      <PaneError message={error} />
    </div>
  )
}

interface DeviceCodePaneProps {
  url: string
  /** Absent: the page shows nothing to enter, or asks for no code. */
  userCode?: string
  /** A ChatGPT account takes codes only once that is turned on. */
  codex?: boolean
  error?: string
}

/** Open `url` on any device and enter the code there. */
export function DeviceCodePane({
  url,
  userCode,
  codex = false,
  error,
}: DeviceCodePaneProps) {
  const t = useTranslations("AgentAuth")
  // The page is opened by the link itself: a phone's browser lets nothing open
  // one after a wait.
  const copy = (event: SyntheticEvent) => {
    event.stopPropagation()
    if (!userCode) return
    void copyTextToClipboard(userCode).then((done) => {
      if (done) toast.success(t("deviceCode.copied"))
    })
  }
  return (
    <div data-slot="sign-in-device-code" className="grid min-w-0 gap-3">
      <p className="text-sm">
        {t(userCode ? "deviceCode.body" : "openPageBody")}
      </p>
      {userCode ? (
        <code className="rounded-xl border border-border/70 bg-muted/40 px-4 py-3 text-center font-mono text-2xl font-semibold tracking-widest break-all select-all">
          {userCode}
        </code>
      ) : null}
      <div className="flex flex-wrap items-center gap-2">
        <Button asChild>
          <BrowserLink href={url} onClick={copy}>
            <ExternalLink aria-hidden />
            {t(userCode ? "deviceCode.copyAndOpen" : "openPage")}
          </BrowserLink>
        </Button>
        <CopyLink url={url} />
      </div>
      {codex && (
        <p className="text-xs leading-5 text-muted-foreground">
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
  const mobileUi = useMobileUi()
  const [code, setCode] = useState("")
  // A code goes with its link: after another one there is nothing to correct.
  const [codeFor, setCodeFor] = useState(url)
  if (codeFor !== url) {
    setCodeFor(url)
    setCode("")
  }
  const trimmed = code.trim()
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    // The dialog may be drawn from inside a form of the page's.
    event.stopPropagation()
    if (!trimmed || submitting) return
    onSubmit(trimmed)
  }
  const paste = () => {
    navigator.clipboard?.readText?.().then(
      (text) => setCode(text.trim()),
      () => {}
    )
  }
  // Only a page served over HTTPS, or the app, may read what was copied.
  const canPaste =
    mobileUi && typeof navigator.clipboard?.readText === "function"
  return (
    <div data-slot="sign-in-paste-code" className="grid min-w-0 gap-3">
      <p className="text-sm">{t("pasteCode.body")}</p>
      <div className="flex flex-wrap items-center gap-2">
        <OpenPage url={url} label={t("openPage")} />
        <CopyLink url={url} />
      </div>
      <form onSubmit={submit} className="flex flex-col gap-2 sm:flex-row">
        <div className="flex min-w-0 flex-1 gap-2">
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
          {canPaste ? (
            <Button type="button" variant="outline" onClick={paste}>
              <ClipboardPaste aria-hidden />
              {t("pasteCode.paste")}
            </Button>
          ) : null}
        </div>
        <Button type="submit" disabled={!trimmed || submitting}>
          {submitting && <Loader2 className="animate-spin" />}
          {t("pasteCode.submit")}
        </Button>
      </form>
      <PaneError message={error} />
    </div>
  )
}

/** How long the command gets to show its page before its terminal is shown. */
const SHOW_TERMINAL_AFTER_MS = 5_000

interface TerminalPaneProps {
  instance: AgentInstanceId
  interaction: TerminalInteraction
  /** It ended without a login: its output is usually why. */
  ended: boolean
  error?: string
}

/**
 * The agent's own command. What it asks to open and to enter is shown as for
 * any other sign-in, the terminal folded below; it is there at once when the
 * command asks something, and after a moment when nothing was found in what
 * it shows.
 */
export function TerminalPane({
  instance,
  interaction,
  ended,
  error,
}: TerminalPaneProps) {
  const t = useTranslations("AgentAuth")
  const { url, user_code: userCode, asks = false } = interaction
  // `null` until the user, or the wait, opened or closed it.
  const [open, setOpen] = useState<boolean | null>(null)
  const found = Boolean(url)
  useEffect(() => {
    if (found) return
    const timer = setTimeout(
      () => setOpen((held) => held ?? true),
      SHOW_TERMINAL_AFTER_MS
    )
    return () => clearTimeout(timer)
  }, [found])
  const shown = ended || (open ?? asks)
  return (
    <div data-slot="sign-in-terminal" className="grid min-w-0 gap-3">
      {url && !ended ? (
        <DeviceCodePane url={url} userCode={userCode} />
      ) : shown ? (
        ended ? null : (
          <p className="text-sm">{t("terminal.body")}</p>
        )
      ) : (
        <Waiting label={t("terminal.starting")} />
      )}
      <Collapsible open={shown} onOpenChange={setOpen}>
        <CollapsibleTrigger className="group flex cursor-pointer items-center gap-1 rounded-sm text-xs text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50">
          <ChevronRight
            aria-hidden
            className="size-3.5 transition-transform group-data-[state=open]:rotate-90 rtl:-scale-x-100"
          />
          {t("terminal.show")}
        </CollapsibleTrigger>
        <CollapsibleContent className="grid min-w-0 gap-2 pt-2">
          <SignInTerminal instance={instance} interaction={interaction} />
        </CollapsibleContent>
      </Collapsible>
      <PaneError message={error} />
    </div>
  )
}

/**
 * The PTY the backend started for the sign-in command, attached by id. The
 * view never spawns one itself: the command has to run with the instance's
 * environment, which only the backend has, and which ends it.
 */
function SignInTerminal({
  instance,
  interaction,
}: Pick<TerminalPaneProps, "instance" | "interaction">) {
  // A touch screen types with an on-screen keyboard that has no Esc, Tab or
  // arrows: the terminal's key bar supplies them, as in the terminal panel.
  const mobileUi = useMobileUi()
  const touch = useIsMobile() || mobileUi
  return (
    // Terminal output isn't announced; the status lines around it are.
    <div aria-live="off" className="grid min-w-0 gap-2">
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
    </div>
  )
}

/** Something is under way. */
export function Waiting({ label }: { label: ReactNode }) {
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
