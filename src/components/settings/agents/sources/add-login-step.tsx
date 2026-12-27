"use client"

import { useEffect, useId, useRef, useState, type FormEvent } from "react"
import { ChevronRight, Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import { DialogFooter } from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import type { KindSources } from "@/lib/agent-contract"
import type { AddLoginInput } from "@/lib/api/sources"
import { toErrorMessage } from "@/lib/app-error"
import { sourceLabel } from "@/lib/source-label"

/** The agents that sign in in a browser; the others do in a terminal. */
const IN_BROWSER: ReadonlySet<string> = new Set([
  "claude_code",
  "codex",
  "antigravity",
])

/** The select's value for a history of its own; no source's id has an `@`
 *  in front. */
const OWN_HISTORY = "@own"

/**
 * What a further login may be asked: whose history it shares, and its folder.
 * With nothing set up it is the agent's own, and there is nothing to choose:
 * the sign-in starts at once.
 */
export function LoginStep({
  current,
  agent,
  onStart,
  onBack,
  backLabel,
}: {
  current: KindSources
  agent: string
  /** Asks for the login; this is left once it can be signed in to. */
  onStart: (input: AddLoginInput) => Promise<void>
  onBack: () => void
  backLabel: string
}) {
  const t = useTranslations("SourceSettings.login")
  const tLabel = useTranslations("Sources.label")
  const id = useId()
  const [history, setHistory] = useState<string>(OWN_HISTORY)
  const [folder, setFolder] = useState("")
  const modes = current.add.account_modes ?? []
  const [asks] = useState(
    () =>
      modes.length > 0 &&
      (current.sources.length > 0 || Boolean(current.found?.length))
  )
  const [starting, setStarting] = useState(!asks)
  const [error, setError] = useState<string | null>(null)

  // A login that shares another's history has none others could share.
  const withHistory = modes.includes("share_history")
    ? current.sources.filter(
        (source) =>
          source.source_type === "own" ||
          source.account_mode === "separate_folder"
      )
    : []
  const inOwnFolder = history === OWN_HISTORY

  const begin = () => {
    const input: AddLoginInput = { kind: current.kind }
    if (asks && !inOwnFolder) {
      input.accountMode = "share_history"
      input.shareWith = history
    } else if (asks && folder.trim()) {
      input.accountMode = "separate_folder"
      input.homeDir = folder
    }
    setStarting(true)
    setError(null)
    onStart(input).catch((failure: unknown) => {
      setStarting(false)
      setError(toErrorMessage(failure))
    })
  }
  const beginRef = useRef(begin)
  useEffect(() => {
    beginRef.current = begin
  })
  useEffect(() => {
    if (asks) return
    // After a tick: an effect that is run twice still starts one login.
    const timer = setTimeout(() => beginRef.current(), 0)
    return () => clearTimeout(timer)
  }, [asks])

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    // The form is drawn in a portal of the page's own, maybe inside a form.
    event.stopPropagation()
    if (!starting) begin()
  }

  return (
    <form onSubmit={submit} className="grid min-w-0 gap-4" noValidate>
      <p className="text-xs leading-5 text-muted-foreground">
        {IN_BROWSER.has(current.kind) ? t("inBrowser") : t("inTerminal")}{" "}
        {t("nothingLeft")}
      </p>
      {asks ? (
        <Collapsible>
          <CollapsibleTrigger className="group flex cursor-pointer items-center gap-1 rounded-sm text-xs text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50">
            <ChevronRight
              aria-hidden
              className="size-3.5 transition-transform group-data-[state=open]:rotate-90 rtl:-scale-x-100"
            />
            {t("advanced")}
          </CollapsibleTrigger>
          <CollapsibleContent className="grid gap-4 pt-3">
            {withHistory.length > 0 ? (
              <div className="grid gap-1.5">
                <Label htmlFor={`${id}-history`}>{t("history")}</Label>
                <Select value={history} onValueChange={setHistory}>
                  <SelectTrigger id={`${id}-history`} className="w-full">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value={OWN_HISTORY}>
                      {t("historyOwn")}
                    </SelectItem>
                    {withHistory.map((source) => (
                      <SelectItem key={source.id} value={source.id}>
                        {t("historyShared", {
                          name: sourceLabel(source, agent, tLabel),
                        })}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </div>
            ) : null}
            {inOwnFolder ? (
              <div className="grid gap-1.5">
                <Label htmlFor={`${id}-folder`}>{t("folder")}</Label>
                <Input
                  id={`${id}-folder`}
                  value={folder}
                  spellCheck={false}
                  autoCapitalize="off"
                  className="font-mono text-xs"
                  placeholder={t("folderPlaceholder")}
                  onChange={(event) => setFolder(event.target.value)}
                />
              </div>
            ) : null}
          </CollapsibleContent>
        </Collapsible>
      ) : null}
      {error ? <SettingsError>{error}</SettingsError> : null}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={onBack}>
          {backLabel}
        </Button>
        <Button type="submit" autoFocus={asks} disabled={starting}>
          {starting ? (
            <Loader2 aria-hidden className="size-3.5 animate-spin" />
          ) : null}
          {t("signIn")}
        </Button>
      </DialogFooter>
    </form>
  )
}
