"use client"

import type { ReactNode } from "react"
import { useLocale, useTranslations } from "next-intl"

import { useSourceName } from "@/components/agents/source-picker"
import { PanelNotice } from "@/components/chat/source-menu/panel-notice"
import {
  ACTION_CLASS,
  AttentionCard,
} from "@/components/chat/stop-card/attention-card"
import { waysOf } from "@/components/settings/agents/sources/source-ways"
import { Button } from "@/components/ui/button"
import type {
  AgentInstanceId,
  FoundSource,
  KindSources,
} from "@/lib/agent-contract"
import { getAgentLabel } from "@/lib/custom-agents"
import {
  findSource,
  hasSignIn,
  shutOutBy,
  sourceLabel,
} from "@/lib/source-label"
import { resetClock } from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"

import type { SourceNeed } from "./source-need"
import { useGoneTitle } from "./use-gone-title"

/** What the card's buttons do. */
export interface SourceNeededActions {
  /** Runs this conversation on it. */
  use: (id: AgentInstanceId) => void
  useAlways: (id: AgentInstanceId) => void
  turnOn: (id: AgentInstanceId) => void
  signIn: (id: AgentInstanceId) => void
  changeKey: (id: AgentInstanceId) => void
  useFound: (which: FoundSource["which"]) => void
  add: (start?: "login" | "key") => void
  /** Which sources the folder uses; absent where there is none. */
  folder?: () => void
  /** The agent's connections, in the settings. */
  manage: () => void
}

/**
 * Over the composer of an agent that has nothing to run on: what is missing,
 * and the ways to have it right here. Typing goes on meanwhile.
 */
export function SourceNeededCard({
  need,
  current,
  instead,
  note,
  busy,
  error,
  embedded = false,
  onDismiss,
  actions,
}: {
  need: SourceNeed
  current: KindSources
  /** What the draft would start on without its own pick. */
  instead: AgentInstanceId | null
  /** What follows once it is settled. */
  note: string | null
  busy: boolean
  error: string | null
  /** In the agent settings rather than over the composer: no card. */
  embedded?: boolean
  onDismiss?: () => void
  actions: SourceNeededActions
}) {
  const t = useTranslations("SourceNeeded")
  const tStop = useTranslations("StopCard")
  const tWays = useTranslations("SourceSettings.ways")
  const tLabel = useTranslations("Sources.label")
  const locale = useLocale()
  const now = useNow(60_000)
  const nameOf = useSourceName()
  const goneTitle = useGoneTitle()
  const agent = getAgentLabel(current.kind)

  /** The first is the one to press. */
  const buttons = (
    all: readonly (false | { key: string; text: string; press: () => void })[]
  ): ReactNode =>
    all
      .filter((one) => one !== false)
      .map(({ key, text, press }, index) => (
        <Button
          key={key}
          type="button"
          size="sm"
          variant={index === 0 ? "default" : "outline"}
          className={ACTION_CLASS}
          disabled={busy}
          onClick={press}
        >
          {text}
        </Button>
      ))
  const add = {
    key: "add",
    text: tStop("add"),
    press: () => actions.add(),
  }
  const toFolder = actions.folder !== undefined && {
    key: "folder",
    text: tStop("folder"),
    press: actions.folder,
  }
  const choiceOf = (id: AgentInstanceId) => ({
    key: `use:${id}`,
    text: tWays("found", { name: nameOf(id) }),
    press: () => actions.use(id),
  })
  const turnOn = (id: AgentInstanceId, text: string) => ({
    key: `on:${id}`,
    text,
    press: () => actions.turnOn(id),
  })

  const shown = (): { title: string; detail?: string; ways: ReactNode } => {
    switch (need.type) {
      case "none": {
        const ways = waysOf(current)
        const byKey = ways.includes("provider") || ways.includes("vendor_key")
        const byLogin = ways.includes("login")
        return {
          title: t("none", { agent }),
          ways: buttons([
            ...(current.found ?? []).map((found) => ({
              key: `found:${found.which}`,
              text: tWays("found", {
                name: sourceLabel(
                  {
                    ...found,
                    id: current.kind,
                    source_type: found.which === "own" ? "own" : "login",
                    by_key: found.which === "key",
                  },
                  agent,
                  tLabel
                ),
              }),
              press: () => actions.useFound(found.which),
            })),
            byLogin && {
              key: "login",
              text: tWays("login", { agent }),
              press: () => actions.add("login"),
            },
            byKey && {
              key: "key",
              text: tWays("provider.title"),
              press: () => actions.add("key"),
            },
            !byLogin && !byKey && add,
          ]),
        }
      }
      case "gone": {
        const { because } = need
        return {
          title: goneTitle(need.instance, because),
          ways: buttons([
            instead !== null && choiceOf(instead),
            because === "turned_off" && turnOn(need.instance, tStop("turnOn")),
            because === "not_in_this_folder" && toFolder,
            instead === null && because !== "turned_off" && add,
          ]),
        }
      }
      case "ask": {
        const [first, ...rest] = need.sources
        if (first === undefined || rest.length > 0) {
          return {
            title: t("askWhich"),
            ways: buttons(need.sources.map(choiceOf)),
          }
        }
        return {
          title: t("ask", { name: nameOf(first) }),
          ways: buttons([
            {
              key: "once",
              text: t("useOnce"),
              press: () => actions.use(first),
            },
            {
              key: "always",
              text: t("useAlways"),
              press: () => actions.useAlways(first),
            },
          ]),
        }
      }
      case "all_off":
        return {
          title: t("allOff", { agent }),
          ways: buttons(
            need.sources.map((id) =>
              turnOn(id, t("turnOnAgain", { name: nameOf(id) }))
            )
          ),
        }
      case "signed_out": {
        const out = need.sources.flatMap(
          (id) => findSource([current], id) ?? []
        )
        const one = out.length === 1
        return {
          title: one
            ? tStop(`title.${shutOutBy(out[0])}`, { name: nameOf(out[0].id) })
            : t(out.some(hasSignIn) ? "signedOut" : "noKeyWorks", { agent }),
          ways: buttons([
            ...out.map((source) => {
              const { id } = source
              const name = nameOf(id)
              return hasSignIn(source)
                ? {
                    key: `sign_in:${id}`,
                    text: one ? tStop("signIn") : t("signInTo", { name }),
                    press: () => actions.signIn(id),
                  }
                : {
                    key: `key:${id}`,
                    text: one ? tStop("changeKey") : t("changeKeyOf", { name }),
                    press: () => actions.changeKey(id),
                  }
            }),
            out.length === 0 && need.limited && toFolder,
            out.length === 0 && add,
          ]),
        }
      }
      case "all_out": {
        const { first, at } = need
        return {
          title: t("allOut", { agent }),
          detail:
            first && at
              ? t("allOutUntil", {
                  name: nameOf(first),
                  time: resetClock(Date.parse(at), now, locale),
                })
              : undefined,
          ways: buttons([
            add,
            first !== undefined && {
              ...choiceOf(first),
              text: t("useAnyway", { name: nameOf(first) }),
            },
          ]),
        }
      }
      case "not_in_this_folder":
        return {
          title: t("notInThisFolder", { agent }),
          ways: buttons([toFolder, add]),
        }
      case "unusable":
        return {
          title: t("unusable", { agent }),
          ways: buttons([
            { key: "manage", text: t("manage"), press: actions.manage },
            add,
          ]),
        }
    }
  }

  const { title, detail, ways } = shown()
  if (embedded) {
    return (
      <PanelNotice
        slot="source-needed"
        title={title}
        detail={detail}
        error={error}
      >
        {ways}
      </PanelNotice>
    )
  }
  return (
    <AttentionCard
      slot="source-needed"
      inline
      title={title}
      detail={
        detail || note ? (
          <>
            {detail ? <p>{detail}</p> : null}
            {note ? <p>{note}</p> : null}
          </>
        ) : null
      }
      error={error}
      dismiss={
        onDismiss ? { label: t("dontSend"), onClick: onDismiss } : undefined
      }
      actions={ways}
    />
  )
}
