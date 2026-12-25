"use client"

import { useCallback, useState, type PointerEvent } from "react"
import { Reorder, useDragControls } from "motion/react"
import { useTranslations } from "next-intl"
import {
  ChevronRight,
  GripVertical,
  Loader2,
  Plus,
  RefreshCw,
} from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
import type {
  AgentListItem,
  AgentSettingsParts,
} from "@/components/settings/agents/agent-settings-parts"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

import { MOBILE_ICON, MOBILE_ICON_BUTTON } from "../../mobile-metrics"
import { MobileSettingsBar } from "../mobile-settings-bar"
import { MobileAgentsLoading } from "./mobile-agents-loading"

/** A word in the header ("Edit order", "Done"), as tall as its buttons. */
const HEADER_TEXT_BUTTON =
  "inline-flex h-10 shrink-0 items-center rounded-4xl px-3 text-sm font-medium text-primary hover:bg-muted active:bg-muted disabled:pointer-events-none disabled:opacity-40"

/**
 * The agents on the phone: one row each — its icon, name, readiness and the
 * one fix that asks for — that opens its details, with a button to check it
 * again. Their order is changed in a mode of its own ("Edit order"), where
 * each row shows a handle to drag it by and a tap no longer opens it.
 */
export function MobileAgentList({
  parts,
  onBack,
}: {
  parts: AgentSettingsParts
  onBack: () => void
}) {
  const t = useTranslations("AcpAgentSettings")
  const tMobile = useTranslations("MobileAgentSettings")
  const tShell = useTranslations("SettingsShell")
  const [editing, setEditing] = useState(false)
  const { reorder } = parts

  const actions = editing ? (
    <button
      type="button"
      className={HEADER_TEXT_BUTTON}
      onClick={() => {
        // Any drag has saved its order as it ended; this only leaves.
        setEditing(false)
      }}
    >
      {tMobile("done")}
    </button>
  ) : (
    <>
      <button
        type="button"
        className={HEADER_TEXT_BUTTON}
        disabled={parts.loading || parts.list.length < 2}
        onClick={() => setEditing(true)}
      >
        {tMobile("editOrder")}
      </button>
      <button
        type="button"
        className={MOBILE_ICON_BUTTON}
        aria-label={t("addCustomAgent")}
        disabled={parts.loading}
        onClick={parts.addCustomAgent}
      >
        <Plus className={MOBILE_ICON} aria-hidden />
      </button>
    </>
  )

  return (
    <>
      <MobileSettingsBar
        title={tShell("nav.agents")}
        onBack={onBack}
        actions={actions}
      />
      <div className="min-h-0 flex-1">
        {parts.loading ? (
          <MobileAgentsLoading />
        ) : (
          <div className="h-full overflow-y-auto">
            {parts.error ? (
              <div className="px-4 pt-3">{parts.error}</div>
            ) : null}
            {editing ? (
              <p className="px-4 pt-3 pb-1 text-xs text-muted-foreground">
                {t("actions.dragSort")}
              </p>
            ) : null}
            {parts.list.length === 0 && !parts.error ? (
              <p className="px-4 py-10 text-center text-sm text-muted-foreground">
                {t("emptyNoAgent")}
              </p>
            ) : (
              <Reorder.Group
                as="ul"
                axis="y"
                values={reorder.agents}
                onReorder={reorder.preview}
                className="divide-y divide-border/60 pb-4"
              >
                {parts.list.map((item) => (
                  <MobileAgentRow
                    key={item.agentType}
                    item={item}
                    editing={editing}
                    parts={parts}
                  />
                ))}
              </Reorder.Group>
            )}
          </div>
        )}
      </div>
      {parts.dialogs}
    </>
  )
}

function MobileAgentRow({
  item,
  editing,
  parts,
}: {
  item: AgentListItem
  editing: boolean
  parts: AgentSettingsParts
}) {
  const t = useTranslations("AcpAgentSettings")
  const dragControls = useDragControls()
  const { reorder } = parts
  const { agent } = item
  const agentType: AgentType = item.agentType

  const startDrag = useCallback(
    (event: PointerEvent<HTMLButtonElement>) => {
      event.preventDefault()
      event.stopPropagation()
      dragControls.start(event)
    },
    [dragControls]
  )

  return (
    <Reorder.Item
      as="li"
      value={agent}
      data-agent-type={agentType}
      drag={reorder.busy ? false : "y"}
      dragListener={false}
      dragControls={dragControls}
      dragMomentum={false}
      layout="position"
      onDragStart={() => {
        reorder.setDragging(agentType)
      }}
      onDragEnd={reorder.commit}
      className={cn(
        "relative flex min-h-14 items-center gap-3 bg-background px-4",
        editing && "ps-1",
        reorder.dragging === agentType && "bg-muted shadow-sm"
      )}
    >
      {editing ? (
        <button
          type="button"
          className="relative z-10 inline-flex size-11 shrink-0 cursor-grab touch-none items-center justify-center rounded-4xl text-muted-foreground active:cursor-grabbing active:bg-muted disabled:opacity-40"
          aria-label={t("actions.dragSortAgent", { name: item.name })}
          onPointerDown={startDrag}
          disabled={reorder.busy}
        >
          <GripVertical className="size-5" aria-hidden />
        </button>
      ) : null}
      <AgentIcon agentType={agentType} className="size-6" />
      <div className="min-w-0 flex-1 py-2">
        {/* The whole row is this button's (`after:inset-0`); the buttons
            beside it stand above it. In "Edit order" it is off, so a tap
            on the row opens nothing. */}
        <button
          type="button"
          disabled={editing}
          onClick={() => parts.select(agentType)}
          className="block w-full truncate text-start text-[0.9375rem] font-medium after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:bg-muted/60 enabled:active:after:bg-muted/60"
        >
          {item.name}
        </button>
        <div className="mt-1 flex min-w-0 flex-wrap items-center gap-1.5">
          <Badge
            variant="outline"
            className={cn(
              "h-5 shrink-0 gap-1 px-1.5 text-2xs leading-none",
              item.toneClass
            )}
          >
            {item.statusLabel}
            {item.status === "checking" ? (
              <Loader2 className="size-3 animate-spin" aria-hidden />
            ) : null}
          </Badge>
          {item.enabled ? null : (
            <span className="truncate text-xs text-muted-foreground">
              {t("status.disabled")}
            </span>
          )}
          {item.fix && !editing ? (
            <Button
              type="button"
              variant="outline"
              size="xs"
              // Above the row's own button; the taller hit area is for touch.
              className="relative z-10 ms-auto shrink-0 after:absolute after:-inset-x-2 after:-inset-y-1.5"
              disabled={item.fixBusy}
              aria-label={t("readiness.fixAria", {
                fix: item.fix.label,
                name: item.name,
              })}
              onClick={() => parts.fix(agentType)}
            >
              {item.fixBusy ? (
                <Loader2 className="size-3 animate-spin" aria-hidden />
              ) : null}
              {item.fix.label}
            </Button>
          ) : null}
        </div>
      </div>
      {editing ? null : (
        <>
          <button
            type="button"
            className="relative z-10 inline-flex size-11 shrink-0 items-center justify-center rounded-4xl text-muted-foreground hover:bg-muted active:bg-muted disabled:opacity-40"
            aria-label={t("actions.refreshCheckAgent", { name: item.name })}
            disabled={item.checking}
            onClick={() => parts.recheck(agentType)}
          >
            <RefreshCw
              className={cn("size-4", item.checking && "animate-spin")}
              aria-hidden
            />
          </button>
          <ChevronRight
            className="-ms-2 size-4 shrink-0 text-muted-foreground rtl:rotate-180"
            aria-hidden
          />
        </>
      )}
    </Reorder.Item>
  )
}
