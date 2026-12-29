"use client"

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react"
import { useTranslations } from "next-intl"
import { MoreHorizontal } from "lucide-react"
import { Reorder, motion, motionValue, type MotionValue } from "motion/react"
import { toast } from "sonner"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import { useNotInstalledAgents } from "@/hooks/use-agent-availability"
import { useIsCoarsePointer } from "@/hooks/use-is-coarse-pointer"
import { toErrorMessage } from "@/lib/app-error"
import {
  acquireDragSelectionGuard,
  releaseDragSelectionGuard,
} from "@/lib/drag-selection-guard"
import type { AgentType, AcpAgentInfo } from "@/lib/types"
import { getAgentLabel } from "@/lib/custom-agents"
import { AgentIcon } from "@/components/agent-icon"
import {
  enqueueAgentOrderSave,
  mergeRowOrder,
} from "@/components/chat/agent-row-order"
import { SelectorTooltip } from "@/components/chat/selector-tooltip"
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { cn } from "@/lib/utils"

// Matches the local idiom in `use-reference-search.ts` / `suggestion-popup.tsx`:
// measure before paint in the browser, fall back to `useEffect` on the static
// prerender where `useLayoutEffect` would warn.
const useIsomorphicLayoutEffect =
  typeof window !== "undefined" ? useLayoutEffect : useEffect

// How much wider the selected pill is than an icon-only one, from padding
// alone (`px-3` vs `px-2`, both sides). The fit math needs the selected pill's
// SETTLED width, but its padding is animated (`transition-all`), so measuring
// the live box mid-transition would report a too-narrow pill and briefly admit
// one agent too many. Deriving it — icon-only width + this + the label's
// natural text width — is stable from the first frame. Keep in step with the
// `px-3` / `px-2` pair below if either changes.
const SELECTED_PADDING_EXTRA = 8

interface AgentSelectorProps {
  defaultAgentType?: AgentType
  /** Fires on user click. The caller should treat this as confirmation. */
  onSelect: (agentType: AgentType) => void
  /**
   * Fires when `defaultAgentType` is missing/unavailable and the selector
   * had to pick a substitute on its own. Distinct from `onSelect` so the
   * caller can avoid promoting a system pick to a confirmed user choice
   * (which would otherwise mask a stale-default correction upstream).
   * When omitted, falls back to `onSelect` for backwards compatibility.
   */
  onFallback?: (agentType: AgentType) => void
  onAgentsLoaded?: (agents: AcpAgentInfo[]) => void
  onOpenAgentsSettings?: () => void
  /** Lock a bound conversation; draft pickers stay usable during startup. */
  disabled?: boolean
  /**
   * Where the pill sits inside the row it is given. The selector now spans the
   * full available width (it has to, to know how much room it has — see the
   * wrapper below), so a caller that used to centre it with `justify-center`
   * on its own container has to push that intent down here instead.
   */
  align?: "start" | "center"
}

/** `parseFloat` for computed styles, with a 0 for `""` / `auto` / NaN. */
function px(value: string): number {
  const n = Number.parseFloat(value)
  return Number.isFinite(n) ? n : 0
}

export function AgentSelector({
  defaultAgentType,
  onSelect,
  onFallback,
  onAgentsLoaded,
  onOpenAgentsSettings,
  disabled = false,
  align = "start",
}: AgentSelectorProps) {
  const t = useTranslations("Folder.chat.agentSelector")
  const tSettings = useTranslations("AcpAgentSettings")
  const { agents: rawAgents, refresh: refreshAgents } = useAcpAgents()
  const notInstalledAgents = useNotInstalledAgents()
  // The full order a drop just saved, shown until the reload that carries it
  // lands. Without it the row would snap back to the old order for the length
  // of the round trip, then jump forward again.
  const [savedOrder, setSavedOrder] = useState<AgentType[] | null>(null)
  const orderedAgents = useMemo<AcpAgentInfo[]>(() => {
    if (!savedOrder) return rawAgents
    const rank = new Map(savedOrder.map((type, index) => [type, index]))
    const last = savedOrder.length
    // `sort` is stable, so anything the saved order doesn't name (an agent
    // added meanwhile) keeps its place relative to its peers.
    return [...rawAgents].sort(
      (a, b) =>
        (rank.get(a.agent_type) ?? last) - (rank.get(b.agent_type) ?? last)
    )
  }, [rawAgents, savedOrder])
  const agents = useMemo<AcpAgentInfo[]>(
    () => orderedAgents.filter((a) => a.enabled),
    [orderedAgents]
  )
  const onSelectRef = useRef(onSelect)
  const onFallbackRef = useRef(onFallback)
  const onAgentsLoadedRef = useRef(onAgentsLoaded)

  // Effective selection. Priority: prop default (when still available) →
  // first available. Derived so we don't have to call setState inside an
  // effect. Click handling lives on the parent — `handleSelect` just
  // forwards via `onSelect`, which patches `defaultAgentType` upstream.
  const selected = useMemo<AgentType | null>(() => {
    const found = defaultAgentType
      ? agents.find((a) => a.agent_type === defaultAgentType && a.available)
      : null
    if (found) return found.agent_type
    const first = agents.find((a) => a.available)
    return first?.agent_type ?? null
  }, [agents, defaultAgentType])

  // Sliding indicator state
  const wrapperRef = useRef<HTMLDivElement>(null)
  const frameRef = useRef<HTMLDivElement>(null)
  const itemRefs = useRef<Map<AgentType, HTMLButtonElement>>(new Map())
  const moreRef = useRef<HTMLButtonElement>(null)
  const selectedLabelRef = useRef<HTMLSpanElement>(null)
  // Width of one icon-only pill. Identical for every agent (fixed padding
  // around a 16px mark), so one sample sizes the whole row — and it has to be
  // remembered, because once the row collapses to just the selected pill there
  // is nothing left to sample.
  const unitWidthRef = useRef(0)
  const [indicator, setIndicator] = useState<{
    left: number
    width: number
  } | null>(null)
  // How many NON-selected agents the row has room for. `null` = everything
  // fits (or we couldn't measure — see `measure`), which is also the first
  // render, so the natural widths are always available for that first sample.
  const [visibleOtherCount, setVisibleOtherCount] = useState<number | null>(
    null
  )
  const [moreOpen, setMoreOpen] = useState(false)

  // The row as rendered, plus what got pushed into the "more" popover.
  // The selected agent is never pushed out: it keeps its place in the running
  // order, so when it sits past the cut it simply lands at the end of the row
  // (ahead of the ⋯ button) — picking an agent from the popover always leaves
  // it visible, named, and wearing the droplet.
  const { visible, hidden } = useMemo(() => {
    if (visibleOtherCount === null) {
      return { visible: agents, hidden: [] as AcpAgentInfo[] }
    }
    const visible: AcpAgentInfo[] = []
    const hidden: AcpAgentInfo[] = []
    let taken = 0
    for (const agent of agents) {
      if (agent.agent_type === selected) {
        visible.push(agent)
      } else if (taken < visibleOtherCount) {
        visible.push(agent)
        taken += 1
      } else {
        hidden.push(agent)
      }
    }
    return { visible, hidden }
  }, [agents, selected, visibleOtherCount])

  // ── Drag to reorder ──────────────────────────────────────────────────────
  // While a pill is being dragged, the row is a snapshot of the pills that were
  // visible when the drag began, permuted live by `Reorder`. It is not just
  // `visible`, for two reasons:
  // - Nothing may join or leave the row mid-drag. A `Reorder.Item` unmounted
  //   during a live drag never ends its gesture, and Motion's module-level
  //   x-axis drag lock stays latched: every `drag="x"` element in the app, both
  //   tab strips included, is dead until reload. See
  //   `motion-drag-end-contract.test.tsx`.
  // - The agents behind the ⋯ button can't be dragged, so a drag only permutes
  //   the pills the user can see.
  const [dragRow, setDragRow] = useState<AcpAgentInfo[] | null>(null)
  const dragRowRef = useRef<AcpAgentInfo[] | null>(null)
  const [draggedType, setDraggedType] = useState<AgentType | null>(null)
  // Motion reports `onDragEnd` on the frame AFTER the release, and by then the
  // release's own click has already reached the pill. Armed at drag start, so
  // that click doesn't also select the agent that was just dropped.
  const suppressClickRef = useRef(false)
  const guardHeldRef = useRef(false)
  const saveSeqRef = useRef(0)
  // The row's order when the drag began. A drop that leaves it as it was saves
  // nothing, even if the registry changed under the drag (Settings, another
  // window): merging that unchanged row into the NEW registry would write the
  // old relative order back over it.
  const dragStartTypesRef = useRef<AgentType[] | null>(null)
  // Motion's x-axis `Reorder` steps through `values` assuming they run left to
  // right on screen. When the row runs right to left, the group is handed the
  // row reversed, and its reorders are reversed back. Read off the row's own
  // computed `direction`, not the app's: the canvas (React Flow) forces `ltr`
  // on its subtree even in Arabic. Taken on pointerdown, a discrete event whose
  // render lands before the first pointermove, so the drag's first swap
  // already sees the right order.
  const [isRtl, setIsRtl] = useState(false)
  const isRtlRef = useRef(false)
  const readRowDirection = useCallback(() => {
    const frame = frameRef.current
    if (!frame) return
    const rtl = window.getComputedStyle(frame).direction === "rtl"
    isRtlRef.current = rtl
    setIsRtl(rtl)
  }, [])
  const row = dragRow ?? visible
  // No dragging on a touch screen. A finger tap drifts past Motion's 3px drag
  // threshold far more often than a mouse click does, and the drag would then
  // swallow the tap. The tab strips handle this with a long press
  // (`useLongPressDrag`); here the order is still editable in Settings →
  // Agents, so touch keeps the row a plain picker.
  const isCoarsePointer = useIsCoarsePointer()

  // One `x` per pill, shared with the droplet: when the selected pill is the
  // one being dragged, the droplet rides along with it instead of staying at
  // the pill's layout position. Created on first use and kept for the life of
  // the selector, so a pill's value never changes identity mid-drag.
  const [pillXs] = useState(() => new Map<AgentType, MotionValue<number>>())
  const pillX = useCallback(
    (agentType: AgentType) => {
      let x = pillXs.get(agentType)
      if (!x) {
        x = motionValue(0)
        pillXs.set(agentType, x)
      }
      return x
    },
    [pillXs]
  )

  const releaseGuard = useCallback(() => {
    if (!guardHeldRef.current) return
    guardHeldRef.current = false
    releaseDragSelectionGuard()
  }, [])
  useEffect(() => releaseGuard, [releaseGuard])

  const persistOrder = useCallback(
    async (order: AgentType[]) => {
      const seq = ++saveSeqRef.current
      setSavedOrder(order)
      // A later drop owns `savedOrder` now; leave it to that one.
      const settle = () => {
        if (saveSeqRef.current === seq) setSavedOrder(null)
      }
      let outcome: "saved" | "stalled" | "failed"
      try {
        // Queued behind every other save, from any selector (see the queue).
        outcome = await enqueueAgentOrderSave(order)
      } catch (err) {
        outcome = "failed"
        console.error("[AgentSelector] reorder agents failed:", err)
        toast.error(tSettings("toasts.saveAgentOrderFailed"), {
          description: toErrorMessage(err),
        })
      }
      if (outcome === "saved") {
        // The backend's `acp-agents-updated` event reloads the list as well.
        // Awaiting the reload here is what lets `savedOrder` go without a
        // flash of the old order in between — and while it is pending,
        // `savedOrder` IS the stored order, so showing it is never wrong.
        await refreshAgents().catch(() => {})
        settle()
        return
      }
      // Failed or given up on: `savedOrder` may not be what is stored, so it
      // goes now rather than after a reload that could itself hang. The
      // reload still runs: the backend has no transaction and emits nothing
      // on error, so part of the order may already be written, and the row
      // has to show what actually is — as Settings → Agents does.
      settle()
      void refreshAgents().catch(() => {})
    },
    [refreshAgents, tSettings]
  )

  const handleDragStart = useCallback(
    (agentType: AgentType) => {
      suppressClickRef.current = true
      if (!guardHeldRef.current) {
        guardHeldRef.current = true
        acquireDragSelectionGuard()
      }
      dragRowRef.current = visible
      dragStartTypesRef.current = visible.map((a) => a.agent_type)
      setDragRow(visible)
      setDraggedType(agentType)
    },
    [visible]
  )

  const handleReorder = useCallback((values: AgentType[]) => {
    const current = dragRowRef.current
    if (!current) return
    const types = isRtlRef.current ? [...values].reverse() : values
    const byType = new Map(current.map((a) => [a.agent_type, a]))
    const next = types.flatMap((type) => {
      const agent = byType.get(type)
      return agent ? [agent] : []
    })
    dragRowRef.current = next
    setDragRow(next)
  }, [])

  const handleDragEnd = useCallback(() => {
    const dropped = dragRowRef.current
    const startTypes = dragStartTypesRef.current
    dragRowRef.current = null
    dragStartTypesRef.current = null
    setDragRow(null)
    setDraggedType(null)
    releaseGuard()
    // The release's click has been dispatched by now (see `suppressClickRef`).
    setTimeout(() => {
      suppressClickRef.current = false
    }, 0)
    if (!dropped) return
    if (
      startTypes &&
      startTypes.length === dropped.length &&
      startTypes.every((type, i) => type === dropped[i].agent_type)
    ) {
      return
    }
    const order = mergeRowOrder(
      orderedAgents,
      dropped.map((a) => a.agent_type)
    )
    // `persistOrder` sets `savedOrder` before its first await, so it lands in
    // the same render as `dragRow` clearing and the row never shows the old
    // order in between.
    if (order) void persistOrder(order)
  }, [orderedAgents, persistOrder, releaseGuard])

  // One pass, two answers: how many pills fit, and where the droplet goes.
  // Both read the same boxes, and the fit result changes those boxes, so
  // splitting them would just make the two measurements disagree for a frame.
  //
  // ⚠️ Every measurement here is LAYOUT px (`offsetWidth` / `offsetLeft`), never
  // `getBoundingClientRect()`. The rects are in SCREEN px — scaled by any CSS
  // transform above us — while `scrollWidth` below (the label's natural width)
  // is not, so mixing the two makes the fit arithmetic wrong the moment this
  // selector is rendered inside something scaled. The infinite-conversation
  // canvas does exactly that: a card at 60% zoom compared a shrunken `inner`
  // against a full-size `labelWidth` and collapsed the row, and the droplet —
  // positioned with screen px inside the scaled subtree — sat off its pill
  // entirely. `offsetWidth`/`offsetLeft` are transform-independent, which also
  // covers the app's own zoom control rewriting the root font-size.
  const measure = useCallback(() => {
    const wrapper = wrapperRef.current
    const frame = frameRef.current
    if (!wrapper || !frame) return

    // --- how many pills fit ---
    // The wrapper is a size-containment context (`@container`), so its width
    // is handed down by the layout and never reflects what we put inside it.
    // That is what makes this loop converge: dropping a pill narrows the frame
    // but leaves `outer` untouched.
    const outer = wrapper.offsetWidth
    let unit = 0
    let samples = 0
    for (const [agentType, el] of itemRefs.current) {
      if (agentType === selected) continue
      const width = el.offsetWidth
      // Smallest sample wins: a pill that was just deselected is still
      // shrinking out of its label, and its in-flight width would overstate
      // how much room its settled siblings need.
      if (width > 0) {
        unit = unit > 0 ? Math.min(unit, width) : width
        samples += 1
      }
    }
    // Only the just-deselected pill animates, so with two or more samples the
    // minimum is necessarily a settled pill. With exactly one, that sample MAY
    // be the shrinking pill — take it only when it doesn't grow the cache,
    // because an over-large unit is the one error that can't heal itself: it
    // collapses the row, which removes the very samples a correction needs.
    // Under-estimating is self-healing (too many pills = more samples).
    const cached = unitWidthRef.current
    if (unit > 0 && (samples > 1 || cached === 0 || unit <= cached)) {
      unitWidthRef.current = unit
    } else {
      unit = cached
    }

    const style = window.getComputedStyle(frame)
    const inner =
      outer -
      px(style.paddingLeft) -
      px(style.paddingRight) -
      px(style.borderLeftWidth) -
      px(style.borderRightWidth)
    // `scrollWidth` is the label's natural text width — unaffected by the
    // `grid-cols-[0fr→1fr]` reveal animation wrapping it.
    const labelWidth = selectedLabelRef.current?.scrollWidth ?? 0
    const selectedWidth = unit + SELECTED_PADDING_EXTRA + labelWidth
    const others = agents.length - (selected ? 1 : 0)

    // Nothing measurable (jsdom, a display:none ancestor, first paint before
    // layout): show every agent rather than guess a cut. Collapsing on a bad
    // number would hide agents that had room all along.
    let next: number | null
    if (outer <= 0 || unit <= 0) {
      next = null
    } else if (selectedWidth + others * unit <= inner) {
      next = null
    } else {
      const moreWidth = moreRef.current?.offsetWidth || unit
      const fits = Math.floor((inner - selectedWidth - moreWidth) / unit)
      next = Math.max(0, Math.min(others, fits))
    }
    setVisibleOtherCount(next)
    // Nothing left to collapse. Close the popover instead of leaving `moreOpen`
    // latched: the Popover unmounts with the last hidden agent, so it only
    // *looks* closed, and a later narrowing would re-mount it already open —
    // a menu the user never asked for.
    if (next === null || next >= others) setMoreOpen(false)

    // --- droplet position ---
    const btn = selected ? itemRefs.current.get(selected) : null
    if (!btn) {
      setIndicator(null)
      return
    }
    // `offsetLeft` is already relative to the frame: it is `position: relative`,
    // making it the offsetParent of every pill.
    setIndicator({
      left: btn.offsetLeft,
      width: btn.offsetWidth,
    })
  }, [agents.length, selected])

  // Measure before the first paint so the row is never shown mid-collapse.
  // Keyed on `row`, not `visible`: a drag permutes the pills without touching
  // `visible`, and the droplet has to follow the selected pill's new slot.
  useIsomorphicLayoutEffect(() => {
    measure()
  }, [measure, row])

  // Re-measure as the boxes change: buttons resize through the droplet's
  // 300ms transition, and the wrapper resizes when the window, sidebar or
  // dialog around it does.
  useEffect(() => {
    const wrapper = wrapperRef.current
    if (!wrapper || typeof ResizeObserver === "undefined") return

    const ro = new ResizeObserver(() => measure())
    for (const btn of itemRefs.current.values()) ro.observe(btn)
    if (moreRef.current) ro.observe(moreRef.current)
    ro.observe(wrapper)

    const onResize = () => measure()
    window.addEventListener("resize", onResize)

    return () => {
      ro.disconnect()
      window.removeEventListener("resize", onResize)
    }
  }, [measure, row])

  useEffect(() => {
    onSelectRef.current = onSelect
  }, [onSelect])

  useEffect(() => {
    onFallbackRef.current = onFallback
  }, [onFallback])

  useEffect(() => {
    onAgentsLoadedRef.current = onAgentsLoaded
  }, [onAgentsLoaded])

  // Notify parent when the agent list changes, and emit a *fallback* event
  // (not onSelect) when the requested preferred agent is unavailable and
  // we had to pick a substitute. Splitting the channel matters: the caller
  // treats `onSelect` as a confirmed user choice and clears any "this is a
  // provisional default" flag upstream — if the auto-fallback came through
  // the same path, a hydrated draft whose old agent is now disabled would
  // be silently locked onto sortedTypes[0] before TabProvider's correction
  // effect has a chance to apply the folder's saved default. Callers that
  // don't supply `onFallback` get the legacy behavior (fallback as
  // onSelect) so this prop stays optional.
  useEffect(() => {
    onAgentsLoadedRef.current?.(agents)
    const found = defaultAgentType
      ? agents.find((a) => a.agent_type === defaultAgentType && a.available)
      : null
    if (found) return
    const first = agents.find((a) => a.available)
    if (!first) return
    const fallback = onFallbackRef.current
    if (fallback) {
      fallback(first.agent_type)
    } else {
      onSelectRef.current(first.agent_type)
    }
  }, [agents, defaultAgentType])

  const handleSelect = (agentType: AgentType) => {
    if (suppressClickRef.current) return
    onSelect(agentType)
  }

  const setItemRef = useCallback(
    (agentType: AgentType) => (el: HTMLButtonElement | null) => {
      if (el) {
        itemRefs.current.set(agentType, el)
      } else {
        itemRefs.current.delete(agentType)
      }
    },
    []
  )

  if (agents.length === 0) {
    return (
      <div className="rounded-lg border border-dashed bg-muted/30 px-4 py-3 text-center text-sm text-muted-foreground">
        <div>{t("noEnabledAgents")}</div>
        {onOpenAgentsSettings ? (
          <button
            type="button"
            onClick={onOpenAgentsSettings}
            className="mt-2 inline-flex items-center rounded-md border px-2 py-1 text-xs text-foreground transition-colors hover:bg-accent cursor-pointer"
          >
            {t("openAgentsSettings")}
          </button>
        ) : null}
      </div>
    )
  }

  return (
    // `@container` is load-bearing, not decoration. It gives this box inline
    // size containment, which is the ONLY thing that stops a long agent row
    // from inflating everything above it: `min-w-0` and `overflow-hidden` both
    // leave the pills' min-content size propagating up, and in a Dialog (a
    // `grid` whose `overflow-y-auto` makes `overflow-x` compute to `auto`) that
    // widened the whole dialog and gave it a horizontal scrollbar. Verified in
    // both engines — Chromium and the WKWebView the desktop app actually runs.
    // It also means our own width never feeds back into the fit math below.
    <div
      ref={wrapperRef}
      data-slot="agent-selector"
      className={cn(
        "@container flex min-w-0 flex-1 items-center",
        align === "center" && "justify-center"
      )}
    >
      <Reorder.Group
        as="div"
        ref={frameRef}
        axis="x"
        values={
          isRtl
            ? row.map((agent) => agent.agent_type).reverse()
            : row.map((agent) => agent.agent_type)
        }
        onReorder={handleReorder}
        className="relative inline-flex max-w-full items-center overflow-hidden rounded-4xl bg-muted/50 p-0.5 border border-border/50"
      >
        {/* Sliding droplet indicator. Its `x` is the selected pill's drag
            offset (zero unless that pill is being dragged), and its slide is
            switched off while that drag is live: the pill's slot changes with
            every swap, and a 300ms slide to the new slot would trail the pill
            that is already there. */}
        {indicator && selected && (
          <motion.div
            className={cn(
              "absolute top-0.5 bottom-0.5 rounded-4xl bg-background shadow-sm ring-1 ring-border/50",
              draggedType !== selected &&
                "transition-[left,width] duration-300 ease-[cubic-bezier(0.4,0,0.2,1)]"
            )}
            style={{
              left: indicator.left,
              width: indicator.width,
              x: pillX(selected),
            }}
          />
        )}
        {row.map((agent) => {
          const isSelected = selected === agent.agent_type
          const canDrag = !disabled && agent.available && !isCoarsePointer
          // Enabled + platform-available, but the CLI/SDK isn't installed. Kept
          // clickable (selecting it surfaces a persistent install prompt in the
          // composer) but flagged with a marker + tooltip so it reads as "needs
          // install" instead of looking identical to a ready agent.
          const notInstalled =
            agent.available && notInstalledAgents.includes(agent.agent_type)
          const label = getAgentLabel(agent.agent_type)
          return (
            // A collapsed pill is icon-only, so the hint names it; the selected
            // one already spells its name out and only gets a hint when there
            // is something extra to say. `disabled` (a platform-unavailable
            // agent) falls back to a native `title`: those pills are the
            // icon-only ones that most need naming, and a disabled element
            // takes no pointer events.
            <SelectorTooltip
              key={agent.agent_type}
              label={notInstalled || !isSelected ? label : null}
              description={notInstalled ? t("notInstalled") : null}
              suppressed={draggedType !== null}
              disabled={disabled || !agent.available}
            >
              {/* The pill IS the `Reorder.Item`, with no wrapper element, so
                  `offsetLeft` stays relative to the frame (its offsetParent)
                  for `measure` and the droplet. `layout="position"`: a pill's
                  width only changes through its own CSS transition, so only
                  the slot changes a swap causes is Motion's to animate. */}
              <Reorder.Item
                as="button"
                value={agent.agent_type}
                ref={setItemRef(agent.agent_type)}
                drag={canDrag ? "x" : false}
                layout="position"
                style={{ x: pillX(agent.agent_type) }}
                onPointerDownCapture={canDrag ? readRowDirection : undefined}
                onDragStart={() => handleDragStart(agent.agent_type)}
                onDragEnd={handleDragEnd}
                data-slot="agent-pill"
                data-agent-type={agent.agent_type}
                aria-pressed={isSelected}
                disabled={disabled || !agent.available}
                onClick={() => handleSelect(agent.agent_type)}
                className={cn(
                  // `shrink-0` keeps every pill at its natural width. Without it
                  // a row that briefly overflows (the frame before the first
                  // measurement, or a window narrower than a single pill) gets
                  // squeezed by flexbox, and since the label below is
                  // `min-w-0 overflow-hidden` the SELECTED agent's name is the
                  // first thing to be crushed to zero — the one label the row
                  // exists to show.
                  //
                  // The transition names its properties instead of `all`: an
                  // `all` would also ease every `transform` Motion writes while
                  // dragging or sliding a pill, so the pill would trail the
                  // pointer by 300ms.
                  //
                  // No z-index class: `Reorder.Item` writes its own inline
                  // `zIndex` (1 while the pill is moving, `unset` otherwise),
                  // and tree order already paints every pill over the droplet
                  // that precedes them.
                  "relative inline-flex shrink-0 items-center justify-center gap-1.5 rounded-4xl text-xs font-medium transition-[padding,color,opacity] duration-300",
                  isSelected ? "px-3 py-2" : "px-2 py-2",
                  disabled || !agent.available
                    ? "cursor-not-allowed opacity-40"
                    : draggedType === agent.agent_type
                      ? "cursor-grabbing"
                      : "cursor-pointer",
                  isSelected
                    ? "text-foreground"
                    : "text-muted-foreground hover:text-foreground/70"
                )}
              >
                {/* `inline-flex` is load-bearing, not decoration: as a bare
                    inline box this wrapper would lay its icon out on a text
                    baseline, so the strut's descender (~4px at text-xs/Inter)
                    hung below the 16px mark and made the wrapper 20px tall. The
                    row's `items-center` then centered *that* box, parking every
                    icon 2px above the pill's true center while the label — a
                    grid item with no strut — sat dead center. Making the wrapper
                    a flex container drops the line box entirely: its height is
                    the icon's, so icon and label share one centerline. Keep it a
                    flex box if this markup is ever touched. */}
                <span className="relative inline-flex shrink-0 items-center">
                  <AgentIcon agentType={agent.agent_type} className="h-4 w-4" />
                  {notInstalled ? (
                    <span
                      aria-hidden
                      className="absolute -top-0.5 -right-0.5 h-1.5 w-1.5 rounded-full bg-amber-500 ring-1 ring-background"
                    />
                  ) : null}
                </span>
                <span
                  className={cn(
                    "grid transition-[grid-template-columns] duration-300",
                    isSelected ? "grid-cols-[1fr]" : "grid-cols-[0fr]"
                  )}
                >
                  <span
                    ref={isSelected ? selectedLabelRef : undefined}
                    className={cn(
                      "min-w-0 overflow-hidden whitespace-nowrap transition-opacity duration-300",
                      isSelected ? "opacity-100" : "opacity-0"
                    )}
                  >
                    {label}
                  </span>
                </span>
              </Reorder.Item>
            </SelectorTooltip>
          )
        })}
        {hidden.length > 0 ? (
          <Popover open={moreOpen} onOpenChange={setMoreOpen}>
            <SelectorTooltip
              label={t("moreAgents", { count: hidden.length })}
              suppressed={moreOpen}
              disabled={disabled}
            >
              <PopoverTrigger asChild>
                <button
                  ref={moreRef}
                  type="button"
                  data-slot="agent-selector-more"
                  disabled={disabled}
                  aria-label={t("moreAgents", { count: hidden.length })}
                  className={cn(
                    // No z-index, like the pills: it already paints over the
                    // droplet by tree order, and a `z-10` would put it over a
                    // pill being dragged to the end of the row.
                    "relative inline-flex shrink-0 cursor-pointer items-center justify-center rounded-4xl px-2 py-2 text-muted-foreground transition-colors",
                    "hover:text-foreground/70",
                    // Driven off `moreOpen`, NOT `data-[state=open]`: the
                    // wrapping TooltipTrigger's own `data-state` lands on this
                    // button and shadows the Popover's (see SelectorTooltip).
                    moreOpen && "bg-background/70 text-foreground",
                    disabled && "cursor-not-allowed opacity-40"
                  )}
                >
                  <MoreHorizontal className="h-4 w-4" aria-hidden />
                </button>
              </PopoverTrigger>
            </SelectorTooltip>
            <PopoverContent
              align="end"
              className="w-56 gap-0.5 p-1"
              aria-label={t("moreAgents", { count: hidden.length })}
            >
              {hidden.map((agent) => {
                const notInstalled =
                  agent.available &&
                  notInstalledAgents.includes(agent.agent_type)
                const label = getAgentLabel(agent.agent_type)
                return (
                  <button
                    key={agent.agent_type}
                    type="button"
                    data-slot="agent-option"
                    disabled={disabled || !agent.available}
                    title={
                      notInstalled
                        ? `${label} · ${t("notInstalled")}`
                        : undefined
                    }
                    onClick={() => {
                      setMoreOpen(false)
                      handleSelect(agent.agent_type)
                    }}
                    className={cn(
                      "flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm transition-colors",
                      disabled || !agent.available
                        ? "cursor-not-allowed opacity-40"
                        : "cursor-pointer hover:bg-accent hover:text-accent-foreground"
                    )}
                  >
                    <span className="relative flex shrink-0 items-center">
                      <AgentIcon
                        agentType={agent.agent_type}
                        className="h-4 w-4"
                      />
                      {notInstalled ? (
                        <span
                          aria-hidden
                          className="absolute -top-0.5 -right-0.5 h-1.5 w-1.5 rounded-full bg-amber-500 ring-1 ring-background"
                        />
                      ) : null}
                    </span>
                    <span className="min-w-0 flex-1 truncate">{label}</span>
                  </button>
                )
              })}
            </PopoverContent>
          </Popover>
        ) : null}
      </Reorder.Group>
    </div>
  )
}
