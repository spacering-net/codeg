"use client"

import { useEffect, useId, useMemo, useState } from "react"
import { ArrowRight, Loader2, Pin, Settings2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  TintedSourceIcon,
  listedAs,
  useSourceChoices,
  useSourceName,
} from "@/components/agents/source-picker"
import { StatusDot } from "@/components/settings/agents/sources/source-status"
import type { SourceItem } from "@/components/settings/agents/sources/source-view"
import { Switch } from "@/components/ui/switch"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import type {
  AgentInstanceId,
  KindSources,
  OutReason,
  SwitchOption,
} from "@/lib/agent-contract"
import { openSettingsWindow } from "@/lib/api"
import { getSwitchOptions } from "@/lib/api/conversation-source"
import { toErrorMessage } from "@/lib/app-error"
import {
  findSource,
  shutOutBy,
  sourceStatus,
  type SourceStatus,
} from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import { useNow } from "@/lib/usage-limits/use-now"
import { cn } from "@/lib/utils"
import { changeConversationStays } from "@/stores/conversation-source-store"
import { useSources } from "@/stores/sources-store"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"

import { canKeepAll, KeepAll } from "./keep-all"
import {
  menuRow,
  SourceRows,
  switchChoice,
  type SourceRow,
} from "./source-options"
import { SourcePopover, SourcePopoverRule } from "./source-popover"
import { isAllowed } from "./source-state"
import { useSourceWords } from "./source-words"
import type { ComposerSourceMenu } from "./use-composer-source"
import { useSourceItems } from "./use-source-items"
import { useSwitchSource } from "./use-switch-source"

export interface SourceMenuChipProps {
  agentType: AgentType | null
  menu: ComposerSourceMenu
  /** It can't start as it is: signed out, or its agent isn't installed. */
  blocked?: boolean
}

/**
 * The chip in the row below the composer: which of the agent's sources this
 * conversation runs on, and the menu to change it. Nothing while the agent has
 * a single one. It takes the room its row has left, and is only its icon where
 * that is too little for a name. A control of its own, never inside the
 * settings popover: nested layers lose their selection on WebKit.
 */
export function SourceMenuChip({ agentType, ...props }: SourceMenuChipProps) {
  const { conversationId, value, next } = props.menu
  const { shown } = useSourceChoices(agentType, value)
  // One picked for the next message can be taken back, however few are left.
  const isNeeded = shown || next !== null
  // No chip rather than a guess, until the conversation says what it is on.
  const isUnread = conversationId !== null && value === null
  if (agentType === null || !isNeeded || isUnread) return null
  return (
    <div className="@container flex min-w-3.5 flex-1 justify-end">
      <Chip agentType={agentType} {...props} />
    </div>
  )
}

/** How the one in use stands, for the icon's dot: from what is known without
 *  reading anything. */
function useDotStatus(
  { value, gone }: ComposerSourceMenu,
  kinds: KindSources[] | null,
  blocked: boolean
): SourceStatus {
  const ensure = useUsageLimitsStore((state) => state.ensure)
  useEffect(() => ensure(), [ensure])
  const usage = useUsageLimitsStore((state) => state.snapshot)
  const now = useNow(60_000)
  const source = value === null ? null : findSource(kinds, value)
  const known = source ? sourceStatus(source, null, usage, now) : null
  if (known?.type === "no_address") return known
  if (value === null || gone !== null) return { type: "off" }
  if (blocked) return { type: source ? shutOutBy(source) : "signed_out" }
  switch (known?.type) {
    case "used_up":
    case "no_balance":
    case "service_down":
      return known
    default:
      return { type: "ready" }
  }
}

function Chip({
  agentType,
  menu,
  blocked = false,
}: Omit<SourceMenuChipProps, "agentType"> & { agentType: AgentType }) {
  const t = useTranslations("Sources.picker")
  const tMenu = useTranslations("SourceMenu")
  const tStatus = useTranslations("Sources.status")
  const nameOf = useSourceName()
  const words = useSourceWords(agentType)
  const { kinds } = useSources(agentType)
  const status = useDotStatus(menu, kinds, blocked)
  const switcher = useSwitchSource(menu.conversationId)
  const [open, setOpen] = useState(false)
  // Locked with its menu open: not to be picked from any more.
  if (menu.locked && open) setOpen(false)

  const { value, next, nextGone, gone } = menu
  const name = value === null ? t("label") : nameOf(value)
  const color = value === null ? null : findSource(kinds, value)?.color
  // The one it waits on may be picked again, to have all of it there.
  const isAgain = next !== null && next.instance === value
  const nextName = next && !isAgain ? nameOf(next.instance) : null
  const nextStands = nextGone ? words.out(nextGone, 0) : tMenu("fromNext")
  const going = switcher.switching
  let stands: string | null = null
  if (gone !== null && status.type === "off") stands = words.out(gone, 0)
  else if (value !== null && status.type !== "ready") {
    stands = tStatus(status.type)
  }
  const label = going
    ? tMenu("switching", { name: nameOf(going) })
    : [
        value === null ? name : `${t("label")}: ${name}`,
        stands,
        nextName && `${nextName} · ${nextStands}`,
        isAgain && `${tMenu("keepAll.label")} · ${nextStands}`,
      ]
        .filter(Boolean)
        .join(", ")

  const pick: PickInMenu = (id, option, keepAll) => {
    setOpen(false)
    if (menu.onPick) {
      menu.onPick(id)
      return
    }
    if (option) switcher.pick(option, keepAll)
    // The one in use: what was picked instead is taken back. By its own id,
    // which may be listed as another.
    else if (next && value !== null) switcher.stay(value)
  }

  // Of the one in use: with another picked for the next message it is old.
  const why = menu.reason && !next ? words.why(menu.reason) : null

  return (
    <>
      <SourcePopover
        open={open}
        onOpenChange={setOpen}
        title={t("label")}
        hint={why}
        trigger={
          <button
            type="button"
            data-slot="source-menu"
            aria-label={label}
            title={label}
            disabled={menu.locked || going !== null}
            // Easier to hit than it is big, as far as its neighbours allow.
            className="relative flex min-w-0 items-center gap-1 rounded-sm transition-colors outline-none after:absolute after:-inset-x-1.5 after:-inset-y-1 hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:opacity-60"
          >
            {going ? (
              <Loader2 aria-hidden className="size-3.5 shrink-0 animate-spin" />
            ) : (
              <span className="relative inline-flex shrink-0">
                <TintedSourceIcon color={color} className="size-3.5" />
                {status.type === "ready" ? null : (
                  <StatusDot
                    status={status}
                    className="absolute -end-0.5 -top-0.5 size-1.5"
                  />
                )}
              </span>
            )}
            {nextName ? (
              <span className="hidden min-w-0 items-center gap-1 @[9rem]:flex">
                <span className="max-w-32 truncate">{name}</span>
                <ArrowRight
                  aria-hidden
                  className="size-3 shrink-0 rtl:rotate-180"
                />
                <span
                  className={cn(
                    "max-w-32 truncate",
                    nextGone ? "text-destructive" : "text-foreground"
                  )}
                >
                  {nextName}
                </span>
              </span>
            ) : (
              <span className="hidden max-w-40 truncate @[5rem]:block">
                {name}
              </span>
            )}
          </button>
        }
      >
        <SourceMenuBody
          kind={agentType}
          menu={menu}
          onPick={pick}
          onClose={() => setOpen(false)}
        />
      </SourcePopover>
      {switcher.dialogs}
    </>
  )
}

/** `option`: how the conversation would go on there; absent for the one in use,
 *  which it stays on. `keepAll`: all of it is copied there. */
type PickInMenu = (
  id: AgentInstanceId,
  option: SwitchOption | undefined,
  keepAll: boolean
) => void

type Options =
  | { state: "reading" }
  | { state: "read"; options: SwitchOption[] }
  | { state: "failed"; message: string }

/** How the conversation would go on with each of the others, asked as the
 *  menu opens and whenever `current` is read again: one that was out may be
 *  back. Without a conversation on this agent there is nothing to carry
 *  over. */
function useSwitchOptions(
  conversationId: number | null,
  current: KindSources | null
): Options | null {
  const [read, setRead] = useState<Options>({ state: "reading" })
  useEffect(() => {
    if (conversationId === null) return
    let live = true
    getSwitchOptions(conversationId).then(
      (options) => {
        if (live) setRead({ state: "read", options })
      },
      (error: unknown) => {
        if (!live) return
        const message = toErrorMessage(error)
        setRead((held) =>
          held.state === "read" ? held : { state: "failed", message }
        )
      }
    )
    return () => {
      live = false
    }
  }, [conversationId, current])
  return conversationId === null ? null : read
}

function SourceMenuBody({
  kind,
  menu,
  onPick,
  onClose,
}: {
  kind: AgentType
  menu: ComposerSourceMenu
  onPick: PickInMenu
  onClose: () => void
}) {
  const t = useTranslations("SourceMenu")
  const phone = useMobileUi()
  const { current, items, now } = useSourceItems(kind)
  const asked = useSwitchOptions(
    menu.onPick ? null : menu.conversationId,
    current
  )
  const options = asked?.state === "read" ? asked.options : null
  const listed = (id: AgentInstanceId) => (current ? listedAs(current, id) : id)
  const inUse = menu.value === null ? null : listed(menu.value)
  const next = menu.next ? listed(menu.next.instance) : null
  // Off each time, unless that is what stands for the next message.
  const wasPicked = menu.next?.keep_all === true
  const [keepAll, setKeepAll] = useState(wasPicked)
  const canKeep = options !== null && canKeepAll(options)
  const all = canKeep && keepAll
  const rows = useMenuRows({
    kind,
    menu,
    items,
    asked,
    inUse,
    next,
    now,
    keepAll: all,
  })

  const pick = (id: AgentInstanceId) => {
    const option = options?.find(({ instance }) => instance === id)
    const goesWhole = all && option?.can_keep_all === true
    // The one in use is only an option while the conversation waits on it for
    // the next message, with the latest of it: all of it may go there yet.
    const stays = id === inUse && !goesWhole
    // The same one again is another pick when more of it goes along, or less.
    // Nobody can say that of one nothing was read of, but for the one in use,
    // where less is what it has.
    const isAsPicked =
      (id !== inUse && option === undefined) ||
      goesWhole === (id === next && wasPicked)
    // Already what the next message goes to. In a draft it only was picked by
    // the rules, and from here on it is by hand.
    if (menu.conversationId !== null && id === (next ?? inUse) && isAsPicked) {
      onClose()
    } else onPick(id, stays ? undefined : option, goesWhole)
  }

  return (
    <>
      <SourceRows
        rows={rows}
        selected={next ?? inUse}
        onPick={pick}
        phone={phone}
      />
      {asked?.state === "failed" ? (
        <p
          role="alert"
          className="px-3 py-1.5 text-xs leading-5 break-words text-destructive"
        >
          {t("unread", { error: asked.message })}
        </p>
      ) : null}
      <SourcePopoverRule />
      {menu.conversationId !== null && canKeep ? (
        <KeepAll
          conversationId={menu.conversationId}
          checked={keepAll}
          onChange={setKeepAll}
          phone={phone}
        />
      ) : null}
      {menu.conversationId !== null ? (
        <Stays
          conversationId={menu.conversationId}
          stays={menu.stays}
          phone={phone}
        />
      ) : null}
      <button
        type="button"
        className={cn(menuRow(phone), "cursor-pointer hover:bg-muted")}
        onClick={() => {
          onClose()
          openSettingsWindow("agents", {
            agentType: kind,
            ...(inUse ? { source: inUse } : {}),
          }).catch((error: unknown) => toast.error(toErrorMessage(error)))
        }}
      >
        <Settings2 aria-hidden className="size-4 text-muted-foreground" />
        <span>{t("manage")}</span>
      </button>
    </>
  )
}

/** The rows of the menu: every source turned on, and the one in use and the
 *  one picked for the next message whatever became of them. */
function useMenuRows({
  kind,
  menu,
  items,
  asked,
  inUse,
  next,
  now,
  keepAll,
}: {
  kind: AgentType
  menu: ComposerSourceMenu
  items: readonly SourceItem[]
  asked: Options | null
  inUse: AgentInstanceId | null
  next: AgentInstanceId | null
  now: number
  /** All of the conversation is to go along where it can. */
  keepAll: boolean
}): SourceRow[] {
  const t = useTranslations("SourceMenu")
  const tStatus = useTranslations("Sources.status")
  const words = useSourceWords(kind)
  const nameOf = useSourceName()
  const { current } = useSources(kind)

  return useMemo(() => {
    const options = asked?.state === "read" ? asked.options : []
    const draftRow = (item: SourceItem): SourceRow => {
      const { id, no_address: isLost } = item.source
      const allowed = current === null || isAllowed(current, id, menu.limits)
      return {
        id,
        name: item.name,
        color: item.source.color,
        standing:
          allowed || isLost
            ? words.standing(item, now)
            : words.out("not_in_this_folder", now),
        detail: item.sub,
        disabled: !allowed || isLost === true,
      }
    }
    const goneRow = (
      item: SourceItem | null,
      id: AgentInstanceId,
      why: OutReason
    ): SourceRow => ({
      id,
      name: item?.name ?? nameOf(id),
      color: item?.source.color,
      standing: item?.source.no_address
        ? words.standing(item, now)
        : words.out(why, now),
      detail: null,
      disabled: true,
    })
    const optionRow = (item: SourceItem): SourceRow => {
      const id = item.source.id
      if (id === next && menu.nextGone !== null) {
        return goneRow(item, id, menu.nextGone)
      }
      const option = options.find(({ instance }) => instance === id)
      const model = id === next ? menu.next?.model : undefined
      const choice = switchChoice(
        words,
        option && model ? { ...option, model } : option,
        item,
        now,
        keepAll
      )
      const { color } = item.source
      const asking = !option && asked?.state === "reading"
      const detail = asking ? tStatus("checking") : choice.detail
      if (id !== next) {
        return { id, name: item.name, color, ...choice, detail, asking }
      }
      return {
        id,
        name: item.name,
        color,
        standing: choice.standing,
        detail: [detail, t("fromNext")].filter(Boolean).join(" · "),
        disabled: false,
      }
    }
    const inUseRow = (
      item: SourceItem | null,
      id: AgentInstanceId
    ): SourceRow => {
      if (menu.gone !== null) return goneRow(item, id, menu.gone)
      const waits = options.find(({ instance }) => instance === id)
      const whole = keepAll && waits?.can_keep_all
      const stays = next !== null ? t("keep") : null
      const goes = whole ? words.goesOn(waits, true) : stays
      const later = whole && id === next ? t("fromNext") : null
      return {
        id,
        name: item?.name ?? nameOf(id),
        color: item?.source.color,
        standing: item ? words.standing(item, now) : "",
        detail: [goes, later].filter(Boolean).join(" · ") || null,
        disabled: false,
      }
    }
    // Nor has an agent that is only picked for the next message a session.
    const isDraft = asked === null
    const rows = items
      .filter(
        ({ source: { id, enabled } }) =>
          enabled === true || id === inUse || id === next
      )
      .map((item) => {
        const { id } = item.source
        if (id === inUse && (!isDraft || menu.gone !== null)) {
          return inUseRow(item, id)
        }
        return isDraft ? draftRow(item) : optionRow(item)
      })
    const isListed = (id: AgentInstanceId) =>
      items.some(({ source }) => source.id === id)
    // Removed since: still what the conversation is on, or goes to next.
    if (next !== null && menu.nextGone !== null && !isListed(next)) {
      rows.unshift(goneRow(null, next, menu.nextGone))
    }
    if (inUse !== null && !isListed(inUse)) {
      rows.unshift(inUseRow(null, inUse))
    }
    return rows
  }, [
    asked,
    current,
    inUse,
    items,
    keepAll,
    menu.gone,
    menu.limits,
    menu.next,
    menu.nextGone,
    nameOf,
    next,
    now,
    t,
    tStatus,
    words,
  ])
}

/** "Don't switch this conversation automatically". */
function Stays({
  conversationId,
  stays,
  phone,
}: {
  conversationId: number
  stays: boolean
  phone: boolean
}) {
  const t = useTranslations("SourceMenu")
  const id = useId()
  return (
    <label
      htmlFor={id}
      className={cn(menuRow(phone), "cursor-pointer hover:bg-muted")}
    >
      <Pin aria-hidden className="size-4 text-muted-foreground" />
      <span>{t("stays")}</span>
      <Switch
        id={id}
        checked={stays}
        onCheckedChange={(checked) => {
          changeConversationStays(conversationId, checked).catch(
            (error: unknown) =>
              toast.error(t("staysFailed"), {
                description: toErrorMessage(error),
              })
          )
        }}
      />
    </label>
  )
}
