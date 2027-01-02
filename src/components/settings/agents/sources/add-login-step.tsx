"use client"

import { useEffect, useId, useRef, useState, type FormEvent } from "react"
import { Folder, Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import { useSourceName } from "@/components/agents/source-picker"
import { DirectoryPathInput } from "@/components/shared/directory-path-input"
import { SettingCard } from "@/components/shared/setting-card"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { DialogFooter } from "@/components/ui/dialog"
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
  /** What there is to know of a place: why it can't be had, or what follows. */
  const hintOf = (one: Place): string | null => {
    switch (one) {
      case "default":
        return own?.taken ? why(own.taken) : t("placeDefaultHint")
      case "made":
        // Folded, it says why it isn't the agent's own.
        return own?.taken && !open ? why(own.taken) : t("placeMadeHint")
      case "chosen":
        return null
      default:
        return t("placeSharedHint")
    }
  }
  const textOf = (one: Place) => (
    <PlaceText
      label={labelOf(one)}
      path={one === "default" ? own?.short : undefined}
      hint={hintOf(one)}
    />
  )
  return (
    <form onSubmit={submit} className="contents" noValidate>
      {asks || ends || error ? (
        <div className="grid min-w-0 grid-cols-1 gap-4">
          {asks ? (
            <div className="grid min-w-0 grid-cols-1 gap-2">
              <span
                id={`${id}-folder`}
                className="text-sm leading-none font-medium"
              >
                {t("folder")}
              </span>
              <SettingCard>
                {open ? (
                  <RadioGroup
                    value={place}
                    onValueChange={(next) => setChosen(next as Place)}
                    aria-labelledby={`${id}-folder`}
                    className="grid-cols-1 gap-0 divide-y divide-border/60"
                  >
                    {places.map((one) => {
                      const taken = one === "default" && Boolean(own?.taken)
                      const picked = one === place
                      return (
                        <div
                          key={one}
                          className={cn(
                            "transition-colors",
                            picked && "bg-primary/5",
                            !picked && !taken && "hover:bg-muted/60"
                          )}
                        >
                          <label
                            htmlFor={`${id}-${one}`}
                            className={cn(
                              "flex min-w-0 items-start gap-3 p-3",
                              taken
                                ? "cursor-default text-muted-foreground"
                                : "cursor-pointer"
                            )}
                          >
                            <RadioGroupItem
                              id={`${id}-${one}`}
                              value={one}
                              disabled={taken}
                              // It takes the place of the button pressed.
                              autoFocus={picked}
                              className="mt-0.5"
                            />
                            {textOf(one)}
                          </label>
                          {one === "chosen" && picked ? (
                            <div className="ps-10 pe-3 pb-3">
                              <DirectoryPathInput
                                value={folder}
                                onValueChange={setFolder}
                                placeholder={t("folderPlaceholder")}
                                className="bg-background"
                              />
                            </div>
                          ) : null}
                        </div>
                      )
                    })}
                  </RadioGroup>
                ) : (
                  <div className="flex min-w-0 items-center gap-3 p-3">
                    <Folder
                      aria-hidden
                      className="size-4 shrink-0 text-muted-foreground"
                    />
                    {textOf(place)}
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      onClick={() => setOpen(true)}
                    >
                      {t("change")}
                    </Button>
                  </div>
                )}
              </SettingCard>
            </div>
          ) : null}
          {ends ? (
            <p className="text-xs leading-5 text-muted-foreground">
              {t("endsOther", { name: ends.name || nameOf(ends.id) })}
            </p>
          ) : null}
          {error ? <SettingsError>{error}</SettingsError> : null}
        </div>
      ) : null}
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

/** One of the places: what it is, where that is, what to know of it. */
function PlaceText({
  label,
  path,
  hint,
}: {
  label: string
  path?: string
  hint: string | null
}) {
  return (
    <span className="min-w-0 flex-1">
      <span className="flex min-w-0 flex-wrap items-baseline gap-x-2 text-sm leading-5 font-medium">
        <span className="min-w-0 break-words">{label}</span>
        {path ? (
          <span
            dir="ltr"
            className="font-mono text-xs font-normal break-all text-muted-foreground"
          >
            {path}
          </span>
        ) : null}
      </span>
      {hint ? (
        <span className="block text-xs leading-5 break-words text-muted-foreground">
          {hint}
        </span>
      ) : null}
    </span>
  )
}
