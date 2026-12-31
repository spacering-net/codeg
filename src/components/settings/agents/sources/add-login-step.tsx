"use client"

import {
  useEffect,
  useId,
  useRef,
  useState,
  type FormEvent,
  type ReactNode,
} from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import { useSourceName } from "@/components/agents/source-picker"
import { DirectoryPathInput } from "@/components/shared/directory-path-input"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { DialogFooter } from "@/components/ui/dialog"
import { Label } from "@/components/ui/label"
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group"
import type { FolderTaken, KindSources } from "@/lib/agent-contract"
import type { AddLoginInput } from "@/lib/api/sources"
import {
  toLocalizedErrorMessage,
  type AppErrorTranslator,
} from "@/lib/app-error"
import { isOnCodegsComputer } from "@/lib/codegs-computer"
import { sourceLabel } from "@/lib/source-label"
import { cn } from "@/lib/utils"

/** Where the login goes: the agent's own folder, one Codeg makes, one the
 *  user names, or beside another login whose history it shares (its id). */
type Place = "default" | "made" | "chosen" | `share:${string}`

/** The places there are for a further login, in the order they are shown. */
function placesOf(current: KindSources): Place[] {
  const { account_modes: modes = [], default_folder: own } = current.add
  const places: Place[] = []
  if (own) places.push("default")
  if (modes.includes("separate_folder")) places.push("made", "chosen")
  if (modes.includes("share_history")) {
    // A login that shares another's history has none others could share.
    for (const source of current.sources) {
      if (
        source.source_type === "own" ||
        source.account_mode === "separate_folder"
      ) {
        places.push(`share:${source.id}`)
      }
    }
  }
  return places
}

/** What a login that goes to `place` is asked for by. */
function inputFor(
  current: KindSources,
  place: Place,
  folder: string
): AddLoginInput {
  const { kind } = current
  switch (place) {
    case "default":
      return { kind, accountMode: "same_folder" }
    case "made":
      return { kind, accountMode: "separate_folder" }
    case "chosen":
      return { kind, accountMode: "separate_folder", homeDir: folder.trim() }
    default:
      return {
        kind,
        accountMode: "share_history",
        shareWith: place.slice("share:".length),
      }
  }
}

/**
 * Where a further login goes, in one line; the choices only for who wants
 * another one. The agent's own folder while it is free, else one of its own.
 * With nothing set up, or for an agent that keeps one login, there is nothing
 * to choose: the sign-in starts at once.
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
  /** Asks for the login; this is left once it is being signed in to. */
  onStart: (input: AddLoginInput) => Promise<void>
  onBack: () => void
  backLabel: string
}) {
  const t = useTranslations("SourceSettings.login")
  const tLabel = useTranslations("Sources.label")
  const tRoot = useTranslations()
  const nameOf = useSourceName()
  const id = useId()
  const places = placesOf(current)
  const own = current.add.default_folder
  const [asks] = useState(
    () =>
      (current.add.account_modes ?? []).length > 0 &&
      (current.sources.length > 0 || Boolean(current.found?.length))
  )
  const usual: Place =
    own && !own.taken ? "default" : places.includes("made") ? "made" : places[0]
  // `null`: where it usually goes, also when that changes meanwhile.
  const [chosen, setChosen] = useState<Place | null>(null)
  const [folder, setFolder] = useState("")
  const [open, setOpen] = useState(false)
  const [starting, setStarting] = useState(!asks)
  const [error, setError] = useState<string | null>(null)
  const place = chosen === "default" && own?.taken ? usual : (chosen ?? usual)

  const begin = () => {
    setStarting(true)
    setError(null)
    onStart(
      asks ? inputFor(current, place, folder) : { kind: current.kind }
    ).catch((failure: unknown) => {
      setStarting(false)
      setError(
        toLocalizedErrorMessage(failure, tRoot as unknown as AppErrorTranslator)
      )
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

  const why = (taken: FolderTaken): string => {
    switch (taken.type) {
      case "login":
        return taken.account
          ? t("takenBy", { account: taken.account })
          : t("takenByLogin")
      case "other_provider":
        return t("otherProvider")
      case "signing_in":
        return t("takenBySignIn")
      default:
        return t("takenBySomething")
    }
  }
  const labelOf = (one: Place): string => {
    switch (one) {
      case "default":
        return t("placeDefault")
      case "made":
        return t("placeMade")
      case "chosen":
        return t("placeChosen")
      default: {
        const shared = one.slice("share:".length)
        const other = current.sources.find(({ id }) => id === shared)
        return t("placeShared", {
          name: other ? sourceLabel(other, agent, tLabel) : "",
        })
      }
    }
  }
  const ends = isOnCodegsComputer()
    ? current.signing_in?.find((one) => one.in_browser_here)
    : undefined

  if (!asks && !error) {
    return (
      <p
        role="status"
        className="flex items-center gap-2 text-sm text-muted-foreground"
      >
        <Loader2 aria-hidden className="size-4 animate-spin" />
        {t("starting")}
      </p>
    )
  }
  return (
    <form onSubmit={submit} className="grid min-w-0 gap-4" noValidate>
      {asks && !open ? (
        <div className="flex min-w-0 items-start justify-between gap-3 text-sm">
          <p className="min-w-0 break-words">
            {t("signInTo", { place: labelOf(place) })}
            {place === "default" && own?.short ? (
              <Path>{own.short}</Path>
            ) : null}
            {place === "chosen" && folder ? <Path>{folder}</Path> : null}
            {place === "made" && own?.taken ? (
              <span className="block text-xs text-muted-foreground">
                {why(own.taken)}
              </span>
            ) : null}
          </p>
          <Button
            type="button"
            size="xs"
            variant="ghost"
            onClick={() => setOpen(true)}
          >
            {t("change")}
          </Button>
        </div>
      ) : null}
      {asks && open ? (
        <fieldset className="grid min-w-0 gap-2">
          <legend className="pb-2 text-sm font-medium">{t("folder")}</legend>
          <RadioGroup
            value={place}
            onValueChange={(next) => setChosen(next as Place)}
            className="gap-1"
          >
            {places.map((one) => {
              const taken = one === "default" ? own?.taken : undefined
              const hint =
                one === "default"
                  ? taken
                    ? why(taken)
                    : t("placeDefaultHint")
                  : one === "made"
                    ? t("placeMadeHint")
                    : one === "chosen"
                      ? null
                      : t("placeSharedHint")
              return (
                <Label
                  key={one}
                  htmlFor={`${id}-${one}`}
                  className={cn(
                    "flex min-w-0 cursor-pointer items-start gap-2.5 rounded-lg px-2 py-1.5 font-normal hover:bg-muted/60",
                    taken && "cursor-default opacity-60 hover:bg-transparent"
                  )}
                >
                  <RadioGroupItem
                    id={`${id}-${one}`}
                    value={one}
                    disabled={Boolean(taken)}
                    className="mt-0.5"
                  />
                  <span className="min-w-0 flex-1 text-sm leading-5">
                    {labelOf(one)}
                    {one === "default" && own?.short ? (
                      <Path>{own.short}</Path>
                    ) : null}
                    {hint ? (
                      <span className="block text-xs text-muted-foreground">
                        {hint}
                      </span>
                    ) : null}
                  </span>
                </Label>
              )
            })}
          </RadioGroup>
          {place === "chosen" ? (
            <DirectoryPathInput
              value={folder}
              onValueChange={setFolder}
              placeholder={t("folderPlaceholder")}
              className="ms-8 w-auto"
            />
          ) : null}
        </fieldset>
      ) : null}
      {ends ? (
        <p className="text-xs text-muted-foreground">
          {t("endsOther", { name: ends.name || nameOf(ends.id) })}
        </p>
      ) : null}
      {error ? <SettingsError>{error}</SettingsError> : null}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={onBack}>
          {backLabel}
        </Button>
        <Button
          type="submit"
          autoFocus={asks}
          disabled={starting || (place === "chosen" && !folder.trim())}
        >
          {starting ? (
            <Loader2 aria-hidden className="size-3.5 animate-spin" />
          ) : null}
          {t("signIn")}
        </Button>
      </DialogFooter>
    </form>
  )
}

function Path({ children }: { children: ReactNode }) {
  return (
    <span className="ms-1.5 font-mono text-xs break-all text-muted-foreground">
      {children}
    </span>
  )
}
