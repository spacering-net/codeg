"use client"

import {
  Fragment,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type ReactElement,
  type ReactNode,
  type RefObject,
} from "react"
import {
  Bot,
  Check,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  Cog,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { AgentIcon } from "@/components/agent-icon"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { useOverlaySafeArea } from "@/components/ui/overlay-safe-area"
import { ScrollArea } from "@/components/ui/scroll-area"
import { Switch } from "@/components/ui/switch"
import { COMPOSER_HOVER_PILL } from "@/components/chat/composer/composer-frame"
import {
  LIST_GROWS,
  ModelOptionList,
} from "@/components/chat/model-option-list"
import {
  SettingsAgentRail,
  useLockedHint,
  type ComposerAgentPicker,
} from "@/components/chat/settings-agent-rail"
import { NextAgentNotice } from "@/components/chat/source-menu/next-agent-notice"
import { TrustCard } from "@/components/chat/trust-card"
import { PhoneSheet, PhoneSheetScroll } from "@/components/shared/phone-sheet"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useRovingFocus } from "@/hooks/use-roving-focus"
import { useScrollbarSafeDismiss } from "@/hooks/use-scrollbar-safe-dismiss"
import { getAgentLabel } from "@/lib/custom-agents"
import { fitSummaryParts } from "@/lib/fit-summary-parts"
import { flattenModelGroups } from "@/lib/model-config-groups"
import {
  isBriefSetting,
  type OptionLock,
  type SessionChoiceSetting,
  type SessionSetting,
  type SessionSettingTarget,
  type SessionSwitchSetting,
} from "@/lib/session-settings"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

type OnChange = (target: SessionSettingTarget, value: string) => void

/** For settings that are not the session's: the panel opens from a button of
 *  the host's, whatever there is to set yet. */
export interface SettingsOwnButton {
  trigger: ReactElement
  /** What the panel is headed with. */
  title: string
  /** Under the settings: what is awaited, or what went wrong. */
  notice: ReactNode
  onOpenChange: (open: boolean) => void
}

interface SessionSettingsPickerProps {
  agentType: AgentType | null
  /** Ordered by `buildSessionSettings`. Empty → the placeholder, or nothing. */
  settings: SessionSetting[]
  /** While they, or what they are set to, are on their way: what says so in
   *  the panel. The chip reads the agent's name until then. `null` when
   *  nothing is loading. */
  loadingLabel: string | null
  onChange: OnChange
  /** The popover was opened, by the user: the host's moment to bring back a
   *  session that dropped, which the settings are read from. */
  onOpen?: () => void
  /** The agents to switch between, down the side of the popover. With it the
   *  chip is always there — an agent still loading, or that cannot run, is
   *  one to switch away from — and the popover stays open over a switch. */
  agentPicker?: ComposerAgentPicker | null
  /** The panel only, without the chip. */
  own?: SettingsOwnButton
  /**
   * Fit the chip to the room its slot has, dropping values by priority
   * (`fitSummaryParts`) instead of squeezing them all. The picker then
   * renders its own slot — a block taking `slotClassName` / `slotStyle`
   * (a grid area, say) — and reads the slot's width. The slot asks for the
   * chip's full natural width, so a host can size it with `fit-content()` or
   * a flexible track and the chip never shrinks its own room.
   */
  fit?: boolean
  /** The agent's icon and the chevron only — no values (a phone's box on
   *  one line). The popover is the same. */
  iconOnly?: boolean
  /** Of the values, the model's, the effort's and the mode's only (a box
   *  resting on one line) — all of them for an agent with none of the three.
   *  The accessible name and the popover still carry every one. */
  brief?: boolean
  /** With `fit`, while the text is on the same line as the chip: its cell. The
   *  chip then shows the values that leave the text `MIN_TEXT_REM`, dropping
   *  the last first, and takes no more room than those need. Must come before
   *  the picker in the DOM. */
  textRef?: RefObject<HTMLElement | null>
  slotClassName?: string
  slotStyle?: CSSProperties
}

type Dismiss = ReturnType<typeof useScrollbarSafeDismiss<HTMLDivElement>>

/** Width kept for a model name cut short: a few letters and the ellipsis. */
const MIN_TRUNCATED_PX = 48

/** What the chip leaves the text on the same line (`textRef`), in rem so it
 *  follows the app's zoom: 76px at 100%. Room to tap on, and to read the
 *  start of the placeholder. */
const MIN_TEXT_REM = 4.75

interface FitRefs {
  slotRef: RefObject<HTMLDivElement | null>
  triggerRef: RefObject<HTMLButtonElement | null>
  summaryRef: RefObject<HTMLSpanElement | null>
  measureRef: RefObject<HTMLSpanElement | null>
  textRef?: RefObject<HTMLElement | null>
}

interface SummaryFit {
  /** The texts it was worked out for. */
  textKey: string
  /** The keys of the values shown, in display order. */
  shown: string[]
  truncated: string | null
  /** What the chip asks its slot for (its width with every value); `null`
   *  beside the text, where it takes what the values shown need. */
  fullWidth: number | null
  /** Beside the text, for a model name cut short: all the chip may take. */
  maxWidth: number | null
}

/** Widths are read rounded, so the same width can measure a pixel apart as
 *  what is around it moves: such a change is not one, or a value at the very
 *  edge of fitting would come and go for ever. */
function settled(ref: { current: number | null }, next: number): number {
  if (ref.current === null || Math.abs(next - ref.current) > 1) {
    ref.current = next
  }
  return ref.current
}

/**
 * Measures what `fitSummaryParts` needs — each value's natural width (from a
 * hidden copy), the separator's, the chip's own icon / chevron / padding (its
 * width minus the values') and the room — and keeps the answer only, so a box
 * being resized renders when a value comes or goes, not on every frame.
 *
 * The room is the slot's; with `textRef`, the slot's and the text's together
 * (the same however the two share it) less what the text keeps, and the values
 * then go from the last in display order rather than by `fitPriority`.
 */
function useSummaryFit(
  enabled: boolean,
  parts: readonly SessionSetting[],
  { slotRef, triggerRef, summaryRef, measureRef, textRef }: FitRefs
): SummaryFit | null {
  const [fit, setFit] = useState<SummaryFit | null>(null)
  const overheadRef = useRef<number | null>(null)
  const lineRef = useRef<number | null>(null)
  const textKey = parts
    .map((part) => `${part.key}\u0001${part.summary ?? ""}`)
    .join("\u0000")
  const partsRef = useRef(parts)
  useLayoutEffect(() => {
    partsRef.current = parts
  })

  useLayoutEffect(() => {
    if (!enabled) return
    const slot = slotRef.current
    const measure = measureRef.current
    if (!slot || !measure || typeof ResizeObserver === "undefined") return
    const text = textRef?.current ?? null
    const read = () => {
      const trigger = triggerRef.current
      const summary = summaryRef.current
      if (!trigger || !summary) return
      const values = partsRef.current
      const widths = Array.from(
        measure.querySelectorAll<HTMLElement>("[data-measure-part]"),
        (span) => span.offsetWidth
      )
      const separator =
        measure.querySelector<HTMLElement>("[data-measure-separator]")
          ?.offsetWidth ?? 0
      const overhead = settled(
        overheadRef,
        trigger.offsetWidth - summary.offsetWidth
      )
      let room = slot.clientWidth
      if (text) {
        const rem =
          parseFloat(getComputedStyle(document.documentElement).fontSize) || 16
        room =
          settled(lineRef, slot.offsetWidth + text.offsetWidth) -
          MIN_TEXT_REM * rem
      }
      const { keys, truncated } = fitSummaryParts(
        values.map((part, index) => ({
          key: part.key,
          width: widths[index] ?? 0,
          priority: text
            ? index
            : (part.fitPriority ?? Number.MAX_SAFE_INTEGER),
        })),
        room - overhead,
        { separator, minTruncated: MIN_TRUNCATED_PX }
      )
      const next: SummaryFit = {
        textKey,
        shown: keys,
        truncated,
        fullWidth: text
          ? null
          : overhead +
            widths.reduce((sum, width) => sum + width, 0) +
            separator * Math.max(0, widths.length - 1),
        maxWidth: text && truncated !== null ? room : null,
      }
      setFit((prev) =>
        prev &&
        prev.textKey === next.textKey &&
        prev.truncated === next.truncated &&
        prev.fullWidth === next.fullWidth &&
        prev.maxWidth === next.maxWidth &&
        prev.shown.join("\u0000") === next.shown.join("\u0000")
          ? prev
          : next
      )
    }
    const ro = new ResizeObserver(read)
    ro.observe(slot)
    if (text) ro.observe(text)
    read()
    return () => ro.disconnect()
  }, [enabled, textKey, slotRef, triggerRef, summaryRef, measureRef, textRef])

  return enabled && fit?.textKey === textKey ? fit : null
}

/**
 * The composer's agent settings as ONE control: a chip that reads every
 * current value at once ("Opus 5.5 / High / Plan"), opening a popover that
 * lists the settings: the model's list always open, any other pick-one
 * setting as a row of its title and current value whose options open beside
 * it, a switch as a switch. A pick applies immediately and the popover stays
 * open, so several settings can be changed in one visit. With `agentPicker`
 * the agents run down the side of it, and the rest of the panel is the picked
 * one's: its settings, their loading, or why it cannot run.
 *
 * One dismissable layer only: every control in the popover is a plain button
 * (or the Radix Switch, which is not a layer), and a setting's options open
 * beside it from the same panel rather than as a menu of their own. Nesting
 * a second Radix layer — a DropdownMenu, a Select, a Tooltip — inside this
 * portal silently drops the selection on WKWebView.
 *
 * On the phone the same panel is a sheet from the bottom, its rows a finger
 * tall, and a setting's options are the sheet's second level: there is no room
 * beside it.
 *
 * With `fit` (the chat composer) the chip drops values by priority to fit
 * its slot — the model last, then the mode, then the effort — and cuts the
 * model short, or shows only the icon, when even that does not fit. On the
 * text's own line (`textRef`) it leaves the text its room first, and drops the
 * mode before the effort. Without
 * it, short values never truncate and long ones share the squeeze in
 * proportion to their width.
 */
export function SessionSettingsPicker({
  agentType,
  settings,
  loadingLabel,
  onChange,
  onOpen,
  agentPicker = null,
  own,
  fit = false,
  iconOnly = false,
  brief = false,
  textRef,
  slotClassName,
  slotStyle,
}: SessionSettingsPickerProps) {
  const t = useTranslations("Folder.chat.messageInput")
  const [open, setOpen] = useState(false)
  // Keep the popover open while one of its scrollbars is dragged — see
  // `useScrollbarSafeDismiss`.
  const { contentRef, onPointerDownOutside, onFocusOutside } =
    useScrollbarSafeDismiss()

  // Opened, or closed, by what the user did elsewhere.
  const told = agentPicker?.next?.panel ?? null
  const [heard, setHeard] = useState(told)
  if (told !== heard) {
    setHeard(told)
    if (told) setOpen(told.open)
  }

  // A popover left open over a session that lost its settings would reopen
  // the moment they come back.
  if (open && settings.length === 0 && !agentPicker && !own) setOpen(false)

  if (settings.length === 0 && !agentPicker && !own) {
    if (!loadingLabel) return null
    const placeholder = (
      <SettingsPlaceholder
        agentType={agentType}
        label={loadingLabel}
        iconOnly={iconOnly}
      />
    )
    // In its slot too: the host places the slot, not the chip.
    return fit ? (
      <div
        data-slot="settings-slot"
        className={cn("flex min-w-0 flex-col items-end", slotClassName)}
        style={slotStyle}
      >
        {placeholder}
      </div>
    ) : (
      placeholder
    )
  }

  // No agent enabled: the one a draft is set to is only a placeholder, so
  // neither it nor its settings are shown. A conversation keeps its own.
  if (agentPicker?.noneEnabled && agentPicker.error && !agentPicker.locked) {
    agentType = null
    settings = []
  }

  // The accessible name carries every setting, including the ones the visible
  // label leaves out (a `default` value, a switch that is off).
  const onLabel = t("toggleOn")
  const offLabel = t("toggleOff")
  const label = `${t("agentSettings")}: ${[
    ...(agentPicker && agentType ? [getAgentLabel(agentType)] : []),
    ...settings.flatMap((setting) => {
      const value =
        setting.kind === "switch"
          ? setting.checked
            ? onLabel
            : offLabel
          : setting.currentLabel
      // One whose value isn't known yet has nothing to say.
      return value ? [`${setting.title} ${value}`] : []
    }),
    ...(agentPicker?.error ? [agentPicker.error] : []),
  ].join(", ")}`
  const shown = settings.filter((setting) => setting.summary)
  // Brief: the model, the effort and the mode — or, for an agent with none of
  // them, what it has.
  const briefParts = brief ? shown.filter(isBriefSetting) : []
  const parts = briefParts.length > 0 ? briefParts : shown
  // The chip's measuring hooks live in `SettingsChip`, past the early returns.
  return (
    <SettingsChip
      agentType={agentType}
      settings={settings}
      loadingLabel={loadingLabel}
      agentPicker={agentPicker}
      own={own}
      parts={parts}
      textRef={textRef}
      label={label}
      open={open}
      setOpen={setOpen}
      onChange={onChange}
      onOpen={onOpen}
      contentRef={contentRef}
      onPointerDownOutside={onPointerDownOutside}
      onFocusOutside={onFocusOutside}
      fit={fit}
      iconOnly={iconOnly}
      slotClassName={slotClassName}
      slotStyle={slotStyle}
    />
  )
}

function SettingsChip({
  agentType,
  settings,
  loadingLabel,
  agentPicker,
  own,
  parts,
  textRef,
  label,
  open,
  setOpen,
  onChange,
  onOpen,
  contentRef,
  onPointerDownOutside,
  onFocusOutside,
  fit,
  iconOnly,
  slotClassName,
  slotStyle,
}: {
  agentType: AgentType | null
  settings: SessionSetting[]
  loadingLabel: string | null
  agentPicker: ComposerAgentPicker | null
  own?: SettingsOwnButton
  parts: SessionSetting[]
  textRef?: RefObject<HTMLElement | null>
  label: string
  open: boolean
  setOpen: (open: boolean) => void
  onChange: OnChange
  onOpen?: () => void
  contentRef: Dismiss["contentRef"]
  onPointerDownOutside: Dismiss["onPointerDownOutside"]
  onFocusOutside: Dismiss["onFocusOutside"]
  fit: boolean
  iconOnly: boolean
  slotClassName?: string
  slotStyle?: CSSProperties
}) {
  const t = useTranslations("Folder.chat.messageInput")
  const tSelector = useTranslations("Folder.chat.agentSelector")
  const tMenu = useTranslations("SourceMenu")
  const tNotices = useTranslations("Folder.chat.composerNotices")
  const phone = useMobileUi()
  const slotRef = useRef<HTMLDivElement | null>(null)
  const triggerRef = useRef<HTMLButtonElement | null>(null)
  const summaryRef = useRef<HTMLSpanElement | null>(null)
  const measureRef = useRef<HTMLSpanElement | null>(null)
  // Nothing to fit with no values shown.
  const fitting = useSummaryFit(fit && !iconOnly && parts.length > 0, parts, {
    slotRef,
    triggerRef,
    summaryRef,
    measureRef,
    textRef,
  })
  const shownParts = fitting
    ? parts.filter((part) => fitting.shown.includes(part.key))
    : parts
  // Beside the model's name the other values are secondary: a shade lighter.
  const showsModel = shownParts.some(isModelList)

  // The pick-one setting whose options are out beside the panel, if any — one
  // at a time. Looked up afresh each render, so a setting a live update took
  // away just closes.
  const [expandedKey, setExpandedKey] = useState<string | null>(null)
  // Opened from the keyboard: straight on into a search box, if it has one.
  const [expandedByKeyboard, setExpandedByKeyboard] = useState(false)
  const panelRef = useRef<HTMLDivElement | null>(null)
  const expanded =
    expandedKey !== null &&
    settings.some(
      (setting) =>
        setting.key === expandedKey &&
        setting.kind !== "switch" &&
        !setting.lock
    )
      ? expandedKey
      : null
  // Locked while its options were out: they close, and stay closed once it
  // can be changed again.
  if (
    expandedKey !== null &&
    settings.some((setting) => setting.key === expandedKey && setting.lock)
  ) {
    setExpandedKey(null)
  }
  const expandedSetting =
    expanded === null
      ? null
      : (settings.find(
          (setting): setting is SessionChoiceSetting =>
            setting.key === expanded && setting.kind !== "switch"
        ) ?? null)
  const toggleExpanded = (key: string, byKeyboard: boolean) => {
    setExpandedByKeyboard(byKeyboard)
    setExpandedKey((current) => (current === key ? null : key))
  }
  // Closing a setting's options hands focus back to its row when it was in
  // the panel (a pick, Escape), not when a press elsewhere closed them.
  const collapse = () => {
    const key = expanded
    setExpandedKey(null)
    if (key === null) return
    if (!contentRef.current?.contains(document.activeElement)) return
    findSettingRow(panelRef.current, key)?.focus({ preventScroll: true })
  }
  // The panel's height when an agent was last picked, kept as its least until
  // it closes. Standing on the chip, it would otherwise shrink and grow from
  // the top as the agents' settings load, moving the agents from under the
  // pointer that is going through them. The model list gives way for the same
  // reason, to an agent with a few more settings than the last.
  const [heldHeight, setHeldHeight] = useState<number | null>(null)
  const [wasOpen, setWasOpen] = useState(open)
  if (open !== wasOpen) {
    setWasOpen(open)
    // A sheet goes down as it is, and comes up at its first level.
    if (open || !phone) setExpandedKey(null)
    setHeldHeight(null)
  }
  const next = agentPicker?.next
  const handleOpenChange = (to: boolean) => {
    setOpen(to)
    if (to) onOpen?.()
    next?.onOpenChange(to)
    own?.onOpenChange(to)
  }
  // One that can't be used as it is takes the panel, not the chip.
  const shown = next?.shown ?? null
  const panelAgent = shown?.agent ?? agentType
  const lockedHint = useLockedHint(agentPicker ?? { locked: false })
  // An error takes the place of the loading: nothing more is on its way.
  const error = agentPicker?.error ?? null
  const noneEnabled = agentPicker?.noneEnabled ?? false
  // Nothing to pick from and nothing to set: the way to enable one instead.
  const empty = noneEnabled && error !== null
  const noAgent = empty && !agentType
  // Signed out, an agent lists no models: the sign-in stands in their place,
  // rather than a list that will not come.
  const signIn = agentPicker?.signInForModels
  const signInInstead = settings.length === 0 && !empty && signIn !== undefined
  // Nor do they before it is told whether it may open the folder: that
  // question is asked in their place, as this covers the card that asks it.
  const trust =
    settings.length === 0 && !error && !signInInstead
      ? (agentPicker?.trust ?? null)
      : null
  const awaited = !error && !signInInstead && !trust ? loadingLabel : null
  const loading = settings.length === 0 ? awaited : null
  const openSignIn = () => {
    handleOpenChange(false)
    signIn?.()
  }

  const button = own?.trigger ?? (
    <Button
      ref={triggerRef}
      variant="ghost"
      // `sm` (32px tall): level with the "+" and the send button on the
      // composer's bottom bar. `text-xs` keeps the summary at the size
      // it had as an `xs` chip.
      size="sm"
      aria-label={label}
      title={error ?? t("agentSettings")}
      // Like the "+": no fill at rest, a pill on hover and while the
      // popover is open (`COMPOSER_HOVER_PILL`).
      // The agent's mark is an SVG without a `size-*` class inside its
      // 16px AgentIcon box; hold such SVGs at the box's size so the mark
      // stays on the line the values are centered on.
      className={cn(
        "max-w-full min-w-0 shrink gap-1.5 px-2.5 text-xs [&_svg:not([class*='size-'])]:size-4",
        COMPOSER_HOVER_PILL
      )}
    >
      <span className="relative flex shrink-0">
        {noAgent ? (
          <Bot className="size-4 text-muted-foreground" />
        ) : (
          <TriggerIcon agentType={agentType} />
        )}
        {error && !noAgent ? (
          <span
            aria-hidden
            data-slot="settings-error-mark"
            className="absolute -end-0.5 -top-0.5 size-1.5 rounded-full bg-destructive ring-1 ring-background"
          />
        ) : null}
      </span>
      {/* `overflow-hidden`: when even the shortest form of every value
          does not fit, the last ones are cut at the chevron rather than
          drawn underneath it. */}
      <span
        ref={summaryRef}
        hidden={iconOnly}
        data-slot="settings-summary"
        className="flex min-w-0 items-center overflow-hidden"
      >
        {/* No value to read: the agent's name, fainter while they load. */}
        {parts.length > 0 ? null : agentType ? (
          <span
            className={cn(
              "min-w-0 truncate",
              awaited && "text-muted-foreground"
            )}
          >
            {getAgentLabel(agentType)}
          </span>
        ) : noAgent ? (
          <span className="min-w-0 truncate text-muted-foreground">
            {tSelector("noAgent")}
          </span>
        ) : null}
        {shownParts.map((setting, index) => (
          <Fragment key={setting.key}>
            {index > 0 ? (
              <span
                aria-hidden
                className="shrink-0 px-1 text-muted-foreground/50"
              >
                /
              </span>
            ) : null}
            <span
              className={cn(
                fitting
                  ? fitting.truncated === setting.key
                    ? "min-w-0 shrink truncate"
                    : "shrink-0"
                  : [...(setting.summary ?? "")].length <= 8
                    ? "shrink-0"
                    : "min-w-12 shrink truncate",
                showsModel && !isModelList(setting) && "opacity-75"
              )}
            >
              {setting.summary}
            </span>
          </Fragment>
        ))}
      </span>
      <ChevronDown className="size-3.5 shrink-0" />
    </Button>
  )
  const leastHeight =
    heldHeight && !noneEnabled
      ? {
          minHeight: `min(${heldHeight}px, var(--radix-popover-content-available-height))`,
        }
      : undefined
  const pending = shown ? null : next?.pending
  // Said once for them all, and only once there is one.
  const waiting = !shown && settings.some((setting) => setting.waiting)
  const heading =
    // The phone's sheet has it as its own title.
    own && !phone ? (
      <p className="truncate px-2 pt-1 pb-1.5 text-sm font-medium">
        {own.title}
      </p>
    ) : agentPicker && panelAgent && !empty ? (
      <>
        <div className="flex items-center gap-2 px-2 pt-1 pb-1.5 text-sm font-medium">
          <div
            className={cn(
              "truncate",
              waiting ? "max-w-1/2 shrink-0" : "min-w-0 flex-1"
            )}
          >
            {getAgentLabel(panelAgent)}
          </div>
          {/* Beside the name, so that nothing below moves for it. */}
          {waiting ? (
            <span
              role="status"
              data-slot="settings-waiting"
              title={tNotices("changesAfterTurn")}
              className="min-w-0 flex-1 truncate text-end text-xs font-normal text-muted-foreground"
            >
              {tNotices("changesAfterTurn")}
            </span>
          ) : null}
          {shown?.onSwitch ? (
            <Button
              type="button"
              size={phone ? "sm" : "xs"}
              className="-my-1 max-w-3/4"
              onClick={shown.onSwitch}
            >
              <span className="truncate">
                {tMenu("switchTo", { agent: getAgentLabel(panelAgent) })}
              </span>
            </Button>
          ) : null}
        </div>
        {pending ? (
          <NextAgentNotice
            agentType={panelAgent}
            settings={settings}
            carried={pending.carried}
            mode={pending.mode}
            unread={pending.unread}
            turnRuns={agentPicker.turnRuns ?? false}
          />
        ) : null}
      </>
    ) : null
  const panel = shown ? (
    shown.missing
  ) : (
    <>
      {agentPicker && empty ? (
        <NoAgents
          message={error}
          onOpenAgentsSettings={agentPicker.onOpenAgentsSettings}
          onLeave={() => handleOpenChange(false)}
        />
      ) : agentPicker && error ? (
        <AgentError
          message={error}
          onOpenAgentsSettings={agentPicker.onOpenAgentsSettings}
          onDiagnose={agentPicker.onDiagnose}
          onLeave={() => handleOpenChange(false)}
        />
      ) : null}
      {trust ? (
        <TrustCard
          key={trust.request.request_id}
          embedded
          request={trust.request}
          onRespond={(answer) => trust.onRespond(trust.request, answer)}
          agentType={agentType}
        />
      ) : null}
      {loading ? <SettingsLoading label={loading} /> : null}
      {signInInstead ? (
        <SignInForModels onSignIn={openSignIn} />
      ) : settings.length === 0 &&
        !loading &&
        !error &&
        !trust &&
        !own?.notice ? (
        <p className="px-2 py-1 text-xs text-muted-foreground">
          {t("noAgentSettings")}
        </p>
      ) : null}
      {(empty ? [] : settings).map((setting, index) => {
        const previous = settings[index - 1]
        // A rule around the model list (it scrolls on its own) and above the
        // switches, which read as a group of their own.
        const separated =
          previous !== undefined &&
          (isModelList(setting) ||
            isModelList(previous) ||
            (setting.kind === "switch" && previous.kind !== "switch"))
        return (
          <Fragment key={setting.key}>
            {separated ? (
              <div aria-hidden className="mx-2 my-1 h-px shrink-0 bg-border" />
            ) : null}
            {signIn && isModelList(setting) && !hasModels(setting) ? (
              <SignInForModels onSignIn={openSignIn} />
            ) : setting.lock ? (
              <LockedSetting setting={setting} lock={setting.lock} />
            ) : setting.kind === "switch" ? (
              <SwitchSetting setting={setting} onChange={onChange} />
            ) : setting.isModel ? (
              <ModelSetting
                setting={setting}
                fills={leastHeight !== undefined}
                onChange={onChange}
              />
            ) : (
              <ChoiceSetting
                setting={setting}
                expanded={expanded === setting.key}
                onToggle={toggleExpanded}
              />
            )}
          </Fragment>
        )
      })}
      {own?.notice}
    </>
  )
  const pick = (value: string) => {
    if (expandedSetting && value !== expandedSetting.currentValue) {
      onChange(expandedSetting.target, value)
    }
    collapse()
  }

  const rail =
    agentPicker && !noneEnabled ? (
      <SettingsAgentRail
        agentType={panelAgent}
        picker={agentPicker}
        onSelect={(picked) => {
          setExpandedKey(null)
          setHeldHeight(contentRef.current?.offsetHeight ?? null)
          agentPicker.onSelect(picked)
        }}
      />
    ) : null

  const chip = phone ? (
    <PhoneSheet
      open={open}
      onOpenChange={handleOpenChange}
      title={own?.title ?? t("agentSettings")}
      titleHidden={!own}
      // Why the others can't be picked, which only a tooltip says elsewhere.
      hint={lockedHint}
      trigger={button}
      column
      page={
        expandedSetting && !empty
          ? {
              title: expandedSetting.title,
              hint: expandedSetting.description,
              onBack: collapse,
              tall: expandedSetting.searchable,
              children: (
                <SheetOptions
                  key={expandedSetting.key}
                  setting={expandedSetting}
                  onPick={pick}
                />
              ),
            }
          : null
      }
    >
      <div className="flex min-h-0 flex-1">
        {rail}
        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          {/* Tall enough beside the agents to reach them in. */}
          <PhoneSheetScroll least={rail ? "20rem" : undefined}>
            <div
              // Per agent: a search typed for one is not the next one's.
              key={panelAgent}
              className="flex flex-col gap-0.5 pt-1.5"
            >
              {heading}
              {panel}
            </div>
          </PhoneSheetScroll>
        </div>
      </div>
    </PhoneSheet>
  ) : (
    <Popover open={open} onOpenChange={handleOpenChange}>
      <PopoverTrigger asChild>{button}</PopoverTrigger>
      <PopoverContent
        ref={contentRef}
        side="top"
        // In the composer the chip's end stays put, next to send, while its
        // width follows the values: aligned there, so does the panel.
        align={fit ? "end" : "start"}
        collisionPadding={8}
        aria-label={own?.title ?? t("agentSettings")}
        tabIndex={-1}
        // Focus the panel itself rather than its first control: when that is
        // a search box, focusing it raises the on-screen keyboard on a touch
        // device for a panel opened to flip a switch. Tab moves into it. (The
        // event is dispatched on the content element, Radix's focus scope.)
        onOpenAutoFocus={(event) => {
          event.preventDefault()
          if (event.currentTarget instanceof HTMLElement) {
            event.currentTarget.focus({ preventScroll: true })
          }
        }}
        onPointerDownOutside={onPointerDownOutside}
        onFocusOutside={onFocusOutside}
        // With a setting's options open, Escape closes them rather than the
        // panel.
        onEscapeKeyDown={(event) => {
          if (expanded === null) return
          event.preventDefault()
          collapse()
        }}
        // `max-h-(--radix-popover-content-available-height)`: the chip sits at
        // the bottom of the composer, so the panel opens upward and scrolls
        // when the room above it is short. `overflow-hidden` keeps the
        // scrollbar inside the rounded corners — on the scroll area, not the
        // content, which the options' flyout stands out of.
        // With the agents down its side the panel keeps a height they can be
        // reached in, whatever the picked one has to set.
        className={cn(
          "relative max-h-(--radix-popover-content-available-height) w-80 max-w-[calc(100vw-1rem)] p-0",
          agentPicker &&
            !noneEnabled &&
            "min-h-[min(20rem,var(--radix-popover-content-available-height))]"
        )}
        style={leastHeight}
      >
        {/* A press on anything but a setting's row closes the options out
            beside it. */}
        <div
          className="flex min-h-0 flex-1 overflow-hidden rounded-[inherit]"
          onPointerDownCapture={(event) => {
            if (expanded === null) return
            const target = event.target
            if (
              target instanceof Element &&
              target.closest("[data-setting-row]")
            )
              return
            setExpandedKey(null)
          }}
        >
          {rail}
          {/* The app's own scrollbar, here and in every list below, like the
              side panel's: a real element inside the content, so grabbing it
              is not a press outside the popover (see
              `useScrollbarSafeDismiss`). `min-h-0 flex-1` shrinks it to the
              capped height. */}
          <div className="flex min-h-0 min-w-0 flex-1 flex-col">
            <ScrollArea className="min-h-0 flex-1">
              <div
                // Per agent: a search typed for one is not the next one's.
                key={panelAgent}
                ref={panelRef}
                className="flex flex-col gap-0.5 p-1.5"
                style={leastHeight}
              >
                {heading}
                {panel}
              </div>
            </ScrollArea>
          </div>
        </div>
        {expandedSetting && !empty ? (
          <OptionsFlyout
            // Fresh per setting: its focus and roving state are its own.
            key={expandedSetting.key}
            setting={expandedSetting}
            panelRef={panelRef}
            focusSearch={expandedByKeyboard}
            onPick={pick}
          />
        ) : null}
      </PopoverContent>
    </Popover>
  )

  if (!fit) return chip
  return (
    <div
      ref={slotRef}
      data-slot="settings-slot"
      className={cn("relative flex min-w-0 flex-col items-end", slotClassName)}
      style={
        fitting?.maxWidth != null
          ? { ...slotStyle, maxWidth: fitting.maxWidth }
          : slotStyle
      }
    >
      {chip}
      {/* Asks the host for the chip's full natural width (its max-content),
          capped by the slot (`max-w-full`), so the room the slot is given
          never depends on how much of the chip is showing. */}
      {fitting?.fullWidth != null ? (
        <span
          aria-hidden
          className="block h-0 max-w-full"
          style={{ width: fitting.fullWidth }}
        />
      ) : null}
      {/* Each value at its natural width, out of the layout and unseen, in
          the chip's own text style. */}
      <span
        hidden={iconOnly}
        ref={measureRef}
        aria-hidden
        className="invisible pointer-events-none absolute top-0 start-0 flex h-0 items-center overflow-hidden text-xs font-medium whitespace-nowrap"
      >
        <span data-measure-separator className="px-1">
          /
        </span>
        {parts.map((setting) => (
          <span key={setting.key} data-measure-part>
            {setting.summary}
          </span>
        ))}
      </span>
    </div>
  )
}

function TriggerIcon({ agentType }: { agentType: AgentType | null }) {
  return agentType ? (
    <AgentIcon agentType={agentType} className="size-4" />
  ) : (
    <Cog className="size-4 shrink-0" />
  )
}

/**
 * Stand-in for the chip while the session is still being established. It holds
 * the row open at the chip's height and padding (`h-8`, like `Button
 * size="sm"`) so nothing jumps when the settings arrive, and it is visible
 * where they will be: opening a historical conversation spends seconds in
 * exactly this state, and showing nothing there made a live, still-connecting
 * composer look like a dead one.
 */
function SettingsPlaceholder({
  agentType,
  label,
  iconOnly,
}: {
  agentType: AgentType | null
  label: string
  iconOnly: boolean
}) {
  return (
    <div
      role="status"
      aria-live="polite"
      aria-label={label}
      title={label}
      className="flex h-8 max-w-full shrink-0 items-center gap-1.5 overflow-hidden px-2.5 text-muted-foreground"
    >
      <TriggerIcon agentType={agentType} />
      {iconOnly ? null : (
        <span className="min-w-0 truncate text-xs font-medium">
          {agentType ? getAgentLabel(agentType) : label}
        </span>
      )}
    </div>
  )
}

/** The picked agent's settings on their way. It takes its room at once, and
 *  is drawn only when the wait lasts long enough to be one: a moment's would
 *  just flash. */
function SettingsLoading({ label }: { label: string }) {
  return (
    <p
      role="status"
      aria-label={label}
      className="animate-in px-2 py-1 text-xs text-muted-foreground delay-150 fade-in-0 fill-mode-backwards motion-reduce:animate-none"
    >
      {label}
    </p>
  )
}

/** No agent is enabled: not a failure, only a step left to take. */
function NoAgents({
  message,
  onOpenAgentsSettings,
  onLeave,
}: {
  message: string
  onOpenAgentsSettings?: () => void
  /** The way out leads to another surface: the popover closes first. */
  onLeave: () => void
}) {
  const t = useTranslations("Folder.chat.agentSelector")
  return (
    <div
      role="status"
      data-slot="settings-no-agents"
      className="flex flex-col items-center px-4 py-6 text-center text-balance"
    >
      <div className="mb-3 flex size-10 items-center justify-center rounded-xl bg-muted text-muted-foreground">
        <Bot className="size-5" />
      </div>
      <p className="text-sm font-medium">{message}</p>
      <p className="mt-1 text-xs text-muted-foreground">
        {t("noEnabledAgentsHint")}
      </p>
      {onOpenAgentsSettings ? (
        <Button
          size="sm"
          className="mt-4"
          onClick={() => {
            onLeave()
            onOpenAgentsSettings()
          }}
        >
          {t("openAgentsSettings")}
        </Button>
      ) : null}
    </div>
  )
}

/** Why the picked agent cannot run, and where to put it right. */
function AgentError({
  message,
  onOpenAgentsSettings,
  onDiagnose,
  onLeave,
}: {
  message: string
  onOpenAgentsSettings?: () => void
  onDiagnose?: () => void
  /** Either way out leads to another surface: the popover closes first. */
  onLeave: () => void
}) {
  const t = useTranslations("Folder.chat.agentSelector")
  const tDiag = useTranslations("DiagnosticsSettings")
  const actions = [
    { label: t("openAgentsSettings"), run: onOpenAgentsSettings },
    { label: tDiag("button"), run: onDiagnose },
  ]
  return (
    <div
      role="alert"
      className="mb-1 flex flex-col gap-2 rounded-lg border border-destructive/30 bg-destructive/5 p-2 text-xs text-destructive"
    >
      <div className="flex items-start gap-1.5">
        <CircleAlert className="mt-px size-3.5 shrink-0" />
        {/* A connect error can be a whole stderr dump. */}
        <p className="line-clamp-6 min-w-0 flex-1 break-words" title={message}>
          {message}
        </p>
      </div>
      {onOpenAgentsSettings || onDiagnose ? (
        <div className="flex flex-wrap gap-1.5">
          {actions.map(({ label, run }) =>
            run ? (
              <button
                key={label}
                type="button"
                onClick={() => {
                  onLeave()
                  run()
                }}
                className="rounded-md border border-destructive/40 px-2 py-0.5 font-medium transition-colors outline-none hover:bg-destructive/10 focus-visible:ring-[3px] focus-visible:ring-destructive/20"
              >
                {label}
              </button>
            ) : null
          )}
        </div>
      ) : null}
    </div>
  )
}

function isModelList(setting: SessionSetting): boolean {
  return setting.kind !== "switch" && setting.isModel
}

/** Whether a model setting has models to pick from now. */
function hasModels(setting: SessionSetting): boolean {
  return (
    setting.lock !== "sign_in" &&
    setting.kind !== "switch" &&
    setting.groups.some((group) => group.options.length > 0)
  )
}

/** In place of the models of an agent that is signed out. */
function SignInForModels({ onSignIn }: { onSignIn: () => void }) {
  const t = useTranslations("Folder.chat.composerNotices")
  const tReadiness = useTranslations("AgentReadiness")
  const phone = useMobileUi()
  return (
    <div
      data-slot="settings-sign-in"
      className={cn(
        "flex flex-wrap items-center gap-2 px-2 py-1.5 text-xs",
        phone && TOUCH_ROW
      )}
    >
      <p className="min-w-0 flex-1 basis-32 text-muted-foreground">
        {t("signInForModels")}
      </p>
      <Button type="button" size={phone ? "sm" : "xs"} onClick={onSignIn}>
        {tReadiness("fix.signIn")}
      </Button>
    </div>
  )
}

/** The rows of the phone's sheet: the same ones, a finger tall. */
const TOUCH_ROW = "min-h-11"

const LOCK_TEXT = {
  models_loading: "lock.modelsLoading",
  sign_in: "signInForModels",
  session_start: "lock.sessionStart",
  other: "lock.other",
} as const satisfies Record<OptionLock, string>

/** A setting that can't be changed now: its value, and why. The reason is
 *  also written out, as a touch screen shows no tooltip (and a Radix one in
 *  here would lose the selection on WebKit, see `SessionSettingsPicker`). */
function LockedSetting({
  setting,
  lock,
}: {
  setting: SessionSetting
  lock: OptionLock
}) {
  const t = useTranslations("Folder.chat.messageInput")
  const tNotices = useTranslations("Folder.chat.composerNotices")
  const phone = useMobileUi()
  const reason = tNotices(LOCK_TEXT[lock])
  const value =
    setting.kind === "switch"
      ? setting.checked
        ? t("toggleOn")
        : t("toggleOff")
      : setting.currentLabel
  return (
    <div
      role="group"
      aria-disabled
      aria-label={`${setting.title}, ${value}, ${reason}`}
      title={reason}
      data-slot="settings-locked"
      className={cn(
        "flex shrink-0 cursor-not-allowed flex-col justify-center px-2 py-1.5 text-sm opacity-60",
        phone && TOUCH_ROW
      )}
    >
      <span className="flex min-w-0 items-center gap-3">
        <span className="max-w-1/2 shrink-0 truncate">{setting.title}</span>
        <span className="min-w-0 flex-1 truncate text-end text-muted-foreground">
          {value}
        </span>
      </span>
      <span className="text-xs text-muted-foreground">{reason}</span>
    </div>
  )
}

function SettingHeader({
  id,
  title,
  description,
}: {
  id: string
  title: string
  description: string | null
}) {
  return (
    <div className="flex h-6 shrink-0 items-center px-2 text-xs font-medium text-muted-foreground">
      <span id={id} className="truncate" title={description ?? undefined}>
        {title}
      </span>
    </div>
  )
}

/** A list of so few models is no taller than one that grows is at least
 *  (`LIST_GROWS`), and keeps its own height. */
const FEW_MODELS = 4

/** The model picker: its list always open under its title, searchable past a
 *  threshold — the one setting changed most, a click away. */
function ModelSetting({
  setting,
  fills,
  onChange,
}: {
  setting: SessionChoiceSetting
  /** The panel has a least height of its own, which the list makes up for. */
  fills: boolean
  onChange: OnChange
}) {
  const headerId = useId()
  const commit = (value: string) => {
    if (value !== setting.currentValue) onChange(setting.target, value)
  }
  const models = setting.groups.reduce(
    (count, group) => count + group.options.length,
    0
  )
  const grows = fills && models > FEW_MODELS
  return (
    <div className={cn("flex min-h-0 shrink-0 flex-col", grows && "grow")}>
      <SettingHeader
        id={headerId}
        title={setting.title}
        description={setting.description}
      />
      <ChoiceOptions
        setting={setting}
        labelId={headerId}
        focusOnMount={false}
        focusSearch={false}
        onPick={commit}
        grows={grows}
      />
    </div>
  )
}

/**
 * Any other pick-one setting: a row reading its title on the left and its
 * current value with a chevron on the right, whose options come out beside the
 * panel (`OptionsFlyout`), or on the phone as the sheet's second level
 * (`SheetOptions`).
 */
function ChoiceSetting({
  setting,
  expanded,
  onToggle,
}: {
  setting: SessionChoiceSetting
  expanded: boolean
  onToggle: (key: string, byKeyboard: boolean) => void
}) {
  const phone = useMobileUi()
  return (
    <button
      type="button"
      data-setting-row={setting.key}
      aria-label={[setting.title, setting.currentLabel]
        .filter(Boolean)
        .join(", ")}
      aria-expanded={expanded}
      title={setting.description ?? undefined}
      // `detail === 0`: activated from the keyboard, which goes on into a
      // search box (a tap does not, to keep a touch keyboard down).
      onClick={(event) => onToggle(setting.key, event.detail === 0)}
      onKeyDown={(event) => {
        // The arrow the chevron points along opens the options too.
        const rtl = getComputedStyle(event.currentTarget).direction === "rtl"
        if (event.key !== (rtl ? "ArrowLeft" : "ArrowRight") || expanded) return
        event.preventDefault()
        onToggle(setting.key, true)
      }}
      className={cn(
        phone && TOUCH_ROW,
        "flex h-8 w-full shrink-0 items-center gap-3 rounded-lg px-2 text-start text-sm transition-colors outline-none hover:bg-muted focus-visible:bg-muted aria-expanded:bg-muted dark:hover:bg-muted/50 dark:focus-visible:bg-muted/50 dark:aria-expanded:bg-muted/50"
      )}
    >
      <span className="max-w-1/2 shrink-0 truncate">{setting.title}</span>
      <span className="flex min-w-0 flex-1 items-center justify-end gap-1 text-muted-foreground">
        <span className="min-w-0 truncate">{setting.currentLabel}</span>
        <ChevronRight className="size-4 shrink-0 rtl:rotate-180" />
      </span>
    </button>
  )
}

function findSettingRow(
  panel: HTMLElement | null,
  key: string
): HTMLElement | null {
  return (
    Array.from(
      panel?.querySelectorAll<HTMLElement>("[data-setting-row]") ?? []
    ).find((row) => row.dataset.settingRow === key) ?? null
  )
}

/** Room kept between the flyout and the viewport's edges, and the panel's. */
const FLYOUT_MARGIN_PX = 8
const FLYOUT_GAP_PX = 4

/**
 * A setting's options, out beside the panel: on its inline-end side (the
 * right, in a left-to-right layout), level with the setting's row, else on
 * the other side, else — no room beside it, a phone or a narrow window — over
 * the panel itself, under the row's top. Kept inside the viewport, and on a
 * phone clear of its notch and home indicator (`useOverlaySafeArea`).
 *
 * A child of the popover's content, not a layer of its own (see
 * `SessionSettingsPicker`): it is placed by hand, absolutely, against the
 * content's box, and a press in it is a press inside the popover.
 */
function OptionsFlyout({
  setting,
  panelRef,
  focusSearch,
  onPick,
}: {
  setting: SessionChoiceSetting
  panelRef: RefObject<HTMLDivElement | null>
  focusSearch: boolean
  onPick: (value: string) => void
}) {
  const headerId = useId()
  const flyoutRef = useRef<HTMLDivElement | null>(null)
  const safeArea = useOverlaySafeArea()
  const [place, setPlace] = useState<{ left: number; top: number } | null>(null)

  useLayoutEffect(() => {
    const flyout = flyoutRef.current
    // Its parent, not the content's ref: Radix's popper re-attaches that ref
    // on every render, after the layout effects of what is inside, so here it
    // reads null and the options would never be placed, nor seen. (StrictMode
    // runs this twice, which hides it in development.)
    const content = flyout?.parentElement
    if (!flyout || !content) return
    const measure = () => {
      const box = content.getBoundingClientRect()
      const row = findSettingRow(panelRef.current, setting.key)
      const anchor = row?.getBoundingClientRect() ?? box
      const width = flyout.offsetWidth
      const height = flyout.offsetHeight
      const safe = safeArea?.getBoundingClientRect()
      const minLeft = (safe?.left ?? 0) + FLYOUT_MARGIN_PX
      const maxRight = (safe?.right ?? window.innerWidth) - FLYOUT_MARGIN_PX
      const minTop = (safe?.top ?? 0) + FLYOUT_MARGIN_PX
      const maxBottom = (safe?.bottom ?? window.innerHeight) - FLYOUT_MARGIN_PX
      const rtl = getComputedStyle(content).direction === "rtl"
      const roomRight = maxRight - box.right - FLYOUT_GAP_PX
      const roomLeft = box.left - FLYOUT_GAP_PX - minLeft
      const right = box.width + FLYOUT_GAP_PX
      const left = -FLYOUT_GAP_PX - width
      let x: number
      let y: number
      if ((rtl ? roomLeft : roomRight) >= width) {
        x = rtl ? left : right
        // Its first option level with the row (the flyout's own padding).
        y = anchor.top - box.top - 6
      } else if ((rtl ? roomRight : roomLeft) >= width) {
        x = rtl ? right : left
        y = anchor.top - box.top - 6
      } else {
        // Over the panel, its inline-end edges together, inside the viewport.
        const end = rtl ? 0 : box.width - width
        x = Math.min(
          Math.max(end, minLeft - box.left),
          maxRight - box.left - width
        )
        y = anchor.top - box.top
      }
      // Inside the viewport, top and bottom.
      const bottom = box.top + y + height - maxBottom
      if (bottom > 0) y -= bottom
      if (box.top + y < minTop) y = minTop - box.top
      setPlace((prev) =>
        prev && prev.left === x && prev.top === y ? prev : { left: x, top: y }
      )
    }
    measure()
    // Again when the panel scrolls (the row moves), when either box or the
    // window changes size.
    content.addEventListener("scroll", measure, true)
    window.addEventListener("resize", measure)
    const ro =
      typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure)
    ro?.observe(content)
    ro?.observe(flyout)
    return () => {
      content.removeEventListener("scroll", measure, true)
      window.removeEventListener("resize", measure)
      ro?.disconnect()
    }
  }, [panelRef, safeArea, setting.key])

  return (
    <div
      ref={flyoutRef}
      data-slot="settings-options"
      data-decor-part="menu"
      style={place ?? undefined}
      // Measured before it is seen: drawn once placed.
      className={cn(
        "absolute z-10 flex max-h-[calc(100dvh-1rem-var(--safe-top,0px)-var(--safe-bottom,0px))] w-60 max-w-[calc(100vw-1rem)] flex-col rounded-xl bg-popover p-1.5 text-popover-foreground shadow-xl ring-1 ring-foreground/10",
        place ? null : "invisible top-0 start-0"
      )}
    >
      <SettingHeader
        id={headerId}
        title={setting.title}
        description={setting.description}
      />
      <ChoiceOptions
        setting={setting}
        labelId={headerId}
        focusOnMount
        focusSearch={focusSearch}
        onPick={onPick}
        scrollClassName="min-h-0 flex-1"
      />
    </div>
  )
}

/** A setting's options as a sheet's second level, which names it. */
function SheetOptions({
  setting,
  onPick,
}: {
  setting: SessionChoiceSetting
  onPick: (value: string) => void
}) {
  const t = useTranslations("Folder.chat.messageInput")
  return setting.searchable ? (
    <SearchableOptions setting={setting} onPick={onPick} fill />
  ) : (
    <PlainList
      setting={setting}
      label={setting.title}
      recommendedLabel={t("recommendedBadge")}
      onPick={onPick}
    />
  )
}

function SearchableOptions({
  setting,
  onPick,
  autoFocus = false,
  fill = false,
  grows = false,
}: {
  setting: SessionChoiceSetting
  onPick: (value: string) => void
  autoFocus?: boolean
  fill?: boolean
  grows?: boolean
}) {
  const t = useTranslations("Folder.chat.messageInput")
  const phone = useMobileUi()
  return (
    <ModelOptionList
      groups={setting.groups}
      currentValue={setting.currentValue}
      recommendedValue={setting.recommendedValue}
      recommendedLabel={t("recommendedBadge")}
      asides={setting.effortRanges}
      asideTitle={(range) => t("effortRange", { range })}
      onSelect={onPick}
      searchPlaceholder={
        setting.isModel ? t("searchModel") : t("searchOptions")
      }
      searchAriaLabel={
        setting.isModel ? t("searchModelAria") : t("searchOptionsAria")
      }
      listAriaLabel={setting.title}
      emptyLabel={setting.isModel ? t("noModels") : t("noOptions")}
      autoFocus={autoFocus}
      maxHeightRem={phone ? 17 : 13}
      fill={fill}
      grows={grows}
    />
  )
}

/** A setting's options: the searchable list past a threshold, plain buttons
 *  otherwise. */
function ChoiceOptions({
  setting,
  labelId,
  focusOnMount,
  focusSearch,
  onPick,
  scrollClassName,
  grows = false,
}: {
  setting: SessionChoiceSetting
  labelId: string
  /** Take focus on arrival (just opened beside its row): the current option,
   *  or the search box when `focusSearch`. */
  focusOnMount: boolean
  focusSearch: boolean
  onPick: (value: string) => void
  /** The plain list's scroll box: capped on its own by default. */
  scrollClassName?: string
  /** The list takes the room there is (see `ModelOptionList`). */
  grows?: boolean
}) {
  const t = useTranslations("Folder.chat.messageInput")
  const phone = useMobileUi()
  const rootRef = useRef<HTMLDivElement | null>(null)
  useLayoutEffect(() => {
    const root = rootRef.current
    if (!root) return
    if (!focusOnMount || (setting.searchable && focusSearch)) return
    root
      .querySelector<HTMLElement>('[data-roving][tabindex="0"]')
      ?.focus({ preventScroll: true })
    // Mounted on arrival, and these are fixed until the options close.
  }, [focusOnMount, focusSearch, setting.searchable])
  return (
    <div ref={rootRef} className={cn("flex min-h-0 flex-col", grows && "grow")}>
      {setting.searchable ? (
        <SearchableOptions
          setting={setting}
          onPick={onPick}
          autoFocus={focusOnMount && focusSearch}
          grows={grows}
        />
      ) : (
        // Capped and scrolling on its own, so a long list never pushes the
        // settings below it out of the panel.
        <ScrollArea
          className={
            scrollClassName ??
            (grows
              ? LIST_GROWS
              : cn("shrink-0", phone ? "max-h-68" : "max-h-52"))
          }
        >
          <PlainList
            setting={setting}
            labelId={labelId}
            recommendedLabel={t("recommendedBadge")}
            onPick={onPick}
          />
        </ScrollArea>
      )}
    </div>
  )
}

function PlainList({
  setting,
  label,
  labelId,
  recommendedLabel,
  onPick,
}: {
  setting: SessionChoiceSetting
  /** Its accessible name, where nothing on screen has `labelId`. */
  label?: string
  labelId?: string
  recommendedLabel: string
  onPick: (value: string) => void
}) {
  const t = useTranslations("Folder.chat.messageInput")
  const phone = useMobileUi()
  const rows = flattenModelGroups(setting.groups)
  const options = rows.flatMap((row) => (row.kind === "option" ? [row] : []))
  const roving = useRovingFocus(
    options.map((row) => row.key),
    options.find((row) => row.option.value === setting.currentValue)?.key ??
      null
  )
  return (
    <div
      role="group"
      aria-label={label}
      aria-labelledby={labelId}
      {...roving.groupProps}
      className="flex flex-col gap-0.5"
    >
      {rows.map((row, rowIndex) => {
        if (row.kind === "header") {
          return (
            <div
              key={row.key}
              role="presentation"
              className={cn(
                "shrink-0 truncate px-2 pb-0.5 text-xs font-medium text-muted-foreground",
                rowIndex === 0 ? "pt-0.5" : "mt-1 border-t pt-2"
              )}
            >
              {row.name}
            </div>
          )
        }
        const { option } = row
        const selected = option.value === setting.currentValue
        const effortRange = setting.effortRanges?.get(option.value) ?? null
        return (
          <button
            key={row.key}
            type="button"
            aria-current={selected ? "true" : undefined}
            data-decor-part="menuItem"
            title={
              option.description
                ? `${option.name} — ${option.description}`
                : option.name
            }
            {...roving.itemProps(row.key)}
            onClick={() => onPick(option.value)}
            className={cn(
              "flex w-full shrink-0 items-start gap-2 rounded-md px-2 text-start text-sm transition-colors outline-none hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent focus-visible:text-accent-foreground",
              phone ? "py-3" : "py-1",
              selected && "bg-accent/60"
            )}
          >
            <span className="min-w-0 flex-1">
              {/* As `DropdownRadioItemContent`: the name first, the badge
                  under it when there is no room beside it. */}
              <span className="flex min-w-0 flex-wrap items-center gap-x-1.5">
                <span className="min-w-0 truncate">{option.name}</span>
                {option.value === setting.recommendedValue ? (
                  <Badge
                    variant="outline"
                    className="px-1 text-3xs font-normal"
                  >
                    {recommendedLabel}
                  </Badge>
                ) : null}
              </span>
              {effortRange || option.description ? (
                <span
                  className={cn(
                    "block text-xs text-muted-foreground",
                    // Nothing hovers on a phone: in full.
                    phone ? "wrap-anywhere" : "truncate"
                  )}
                >
                  {effortRange ? (
                    <span title={t("effortRange", { range: effortRange })}>
                      {effortRange}
                    </span>
                  ) : null}
                  {effortRange && option.description ? " · " : null}
                  {option.description}
                </span>
              ) : null}
            </span>
            {/* After the option, in a column kept for it: the names start
                where the list's title does. */}
            <span className="flex size-4 shrink-0 items-center justify-center pt-0.5">
              {selected ? <Check className="size-4" /> : null}
            </span>
          </button>
        )
      })}
    </div>
  )
}

function SwitchSetting({
  setting,
  onChange,
}: {
  setting: SessionSwitchSetting
  onChange: OnChange
}) {
  const phone = useMobileUi()
  const id = useId()
  const titleId = `${id}-title`
  const descriptionId = `${id}-description`
  return (
    // The whole row is the switch's label, so it toggles from anywhere on it.
    <label
      htmlFor={id}
      className={cn(
        "flex shrink-0 cursor-pointer items-center gap-3 rounded-lg px-2 py-1.5 transition-colors hover:bg-muted dark:hover:bg-muted/50",
        phone && TOUCH_ROW
      )}
    >
      <span className="min-w-0 flex-1">
        <span id={titleId} className="block text-sm">
          {setting.title}
        </span>
        {setting.description ? (
          <span
            id={descriptionId}
            className="block text-xs leading-snug text-muted-foreground"
          >
            {setting.description}
          </span>
        ) : null}
      </span>
      <Switch
        id={id}
        checked={setting.checked}
        aria-labelledby={titleId}
        aria-describedby={setting.description ? descriptionId : undefined}
        onCheckedChange={(next) =>
          onChange(setting.target, next ? setting.onValue : setting.offValue)
        }
      />
    </label>
  )
}
