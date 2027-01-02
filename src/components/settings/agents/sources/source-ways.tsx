"use client"

import type { LucideIcon } from "lucide-react"
import {
  Boxes,
  ChevronRight,
  KeyRound,
  Loader2,
  LogIn,
  Settings2,
  SquareTerminal,
} from "lucide-react"
import { useTranslations } from "next-intl"

import { SettingCard } from "@/components/shared/setting-card"
import type { FoundSource, KindSources } from "@/lib/agent-contract"
import { hasSignIn } from "@/lib/source-label"

import { keepsProviders } from "./source-view"
import type { OtherWay } from "./sources-parts"

/** How a source is added: the steps of the dialog that ask for more. */
export type AddWay = "login" | "provider" | "vendor_key" | "built_in"

/** The ways `current` allows now. An agent that keeps one login only can be
 *  given one, beside a key too, while there is none: in the list, or found. */
export function waysOf({ kind, add, sources, found }: KindSources): AddWay[] {
  const ways: AddWay[] = []
  const hasLogin =
    sources.some(hasSignIn) || found?.some(({ found_in }) => !found_in)
  if (add.login && (add.account_modes?.length || !hasLogin)) ways.push("login")
  if (add.protocols?.length) ways.push("provider")
  if (add.key) ways.push("vendor_key")
  if (keepsProviders(kind)) ways.push("built_in")
  return ways
}

/** What a way is called and what it is for: on its button, then over what it
 *  asks for. */
export function useWayText(): (
  way: AddWay,
  current: KindSources,
  agent: string
) => { title: string; hint: string } {
  const t = useTranslations("SourceSettings.ways")
  return (way, current, agent) => {
    const beside = current.sources.length > 0
    if (way === "login") {
      return {
        title: beside ? t("loginAnother") : t("login", { agent }),
        hint: t("loginHint", { agent }),
      }
    }
    return {
      title: t(`${way}.title`, { agent }),
      hint:
        way === "provider" && beside
          ? t("provider.hintBeside")
          : t(`${way}.hint`, { agent }),
    }
  }
}

/**
 * The ways to connect an agent, one button each: what is found on this
 * computer first, since one press is all it takes.
 */
export function SourceWays({
  current,
  agent,
  adding,
  disabled = false,
  onFound,
  onWay,
  others,
}: {
  current: KindSources
  agent: string
  /** The found one being added. */
  adding: FoundSource["which"] | null
  disabled?: boolean
  onFound: (which: FoundSource["which"]) => void
  onWay: (way: AddWay) => void
  others: readonly OtherWay[]
}) {
  const t = useTranslations("SourceSettings.ways")
  const tLabel = useTranslations("Sources.label")
  const textOf = useWayText()
  const wait = disabled || adding !== null
  return (
    <SettingCard>
      {current.found?.map((found) => {
        // Where it was found is only told of a key.
        const isKey = !!found.found_in
        const name =
          found.account ||
          found.host ||
          (found.key_hint && tLabel("key", { hint: found.key_hint })) ||
          (isKey && tLabel("anyKey"))
        return (
          <WayButton
            key={found.which}
            icon={SquareTerminal}
            title={name ? t("found", { name }) : tLabel("own")}
            hint={
              found.found_in?.type === "variable"
                ? t("foundInVariable", { variable: found.found_in.name })
                : isKey
                  ? t("foundKey")
                  : t("foundLogin")
            }
            busy={adding === found.which}
            disabled={wait}
            primary
            onClick={() => onFound(found.which)}
          />
        )
      })}
      {waysOf(current).map((way) => (
        <WayButton
          key={way}
          icon={WAY_ICONS[way]}
          {...textOf(way, current, agent)}
          goesOn
          disabled={wait}
          onClick={() => onWay(way)}
        />
      ))}
      {others.map((other) => (
        <WayButton
          key={other.id}
          icon={Settings2}
          title={other.label}
          hint={other.hint}
          goesOn
          disabled={wait}
          onClick={other.open}
        />
      ))}
    </SettingCard>
  )
}

const WAY_ICONS: Record<AddWay, LucideIcon> = {
  login: LogIn,
  provider: KeyRound,
  vendor_key: KeyRound,
  built_in: Boxes,
}

/** One thing to press, saying what it does and what follows: a row of a
 *  `SettingCard`. */
export function WayButton({
  icon: Icon,
  title,
  hint,
  busy = false,
  disabled = false,
  primary = false,
  goesOn = false,
  onClick,
}: {
  icon: LucideIcon
  title: string
  hint?: string
  busy?: boolean
  disabled?: boolean
  primary?: boolean
  /** It asks for more first; else it is done with the press. */
  goesOn?: boolean
  onClick: () => void
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      data-primary={primary || undefined}
      onClick={onClick}
      className="flex w-full cursor-pointer items-center gap-3 p-3 text-start transition-colors outline-none hover:bg-muted/60 focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:ring-inset disabled:cursor-not-allowed disabled:opacity-60 data-primary:bg-primary/5 data-primary:hover:bg-primary/10"
    >
      {busy ? (
        <Loader2 aria-hidden className="size-4 shrink-0 animate-spin" />
      ) : (
        <Icon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
      )}
      <span className="min-w-0 flex-1">
        <span className="block text-sm font-medium break-words">{title}</span>
        {hint ? (
          <span className="block text-xs leading-5 text-muted-foreground">
            {hint}
          </span>
        ) : null}
      </span>
      {goesOn ? (
        <ChevronRight
          aria-hidden
          className="size-4 shrink-0 text-muted-foreground rtl:rotate-180"
        />
      ) : null}
    </button>
  )
}
