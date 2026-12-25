"use client"

import { useCallback, useId, type PointerEvent, type ReactNode } from "react"
import { Reorder, useDragControls } from "motion/react"
import { useTranslations } from "next-intl"
import {
  ChevronDown,
  ChevronRight,
  GripVertical,
  Loader2,
  Plus,
  Users,
} from "lucide-react"

import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import {
  SettingsError,
  SettingsSection,
} from "@/components/shared/settings-section"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Switch } from "@/components/ui/switch"
import { cn } from "@/lib/utils"

import { AccountColorDot } from "./account-color"
import { accountModeLabel, accountStatusLabel } from "./account-labels"
import type { AccountListItem } from "./account-model"
import type { AgentAccountsParts } from "./accounts-parts"

/** The default layout of `AgentAccountsSection` (`renderLayout`). */
export function renderAgentAccountsLayout(parts: AgentAccountsParts) {
  return <AgentAccountsDesktopLayout parts={parts} />
}

/**
 * The desktop's Accounts section: the accounts, the chosen one's details
 * opened under its row, then the usage-limit switch and the backups' order.
 */
export function AgentAccountsDesktopLayout({
  parts,
}: {
  parts: AgentAccountsParts
}) {
  const t = useTranslations("AgentAccounts")
  const { accounts, selectedId, select } = parts
  return (
    <SettingsSection
      icon={Users}
      title={t("title")}
      description={t("description", { agent: parts.agent })}
      control={<AddAccountButton parts={parts} />}
    >
      {parts.error ? <SettingsError>{parts.error}</SettingsError> : null}
      {parts.loading ? (
        <AccountsLoading />
      ) : (
        <>
          <ul aria-label={t("listLabel")} className="space-y-2">
            {accounts.map((item) => {
              const open = selectedId === item.id
              return (
                <li
                  key={item.id}
                  data-instance={item.id}
                  className={cn(
                    "overflow-hidden rounded-lg border bg-card",
                    open && "border-primary/40"
                  )}
                >
                  <AccountRow
                    item={item}
                    parts={parts}
                    expanded={open}
                    onOpen={() => select(open ? null : item.id)}
                  />
                  {open && parts.detail ? (
                    <div className="border-t bg-muted/20">{parts.detail}</div>
                  ) : null}
                </li>
              )
            })}
          </ul>
          <UsageLimitsCard parts={parts} />
        </>
      )}
      {parts.dialogs}
    </SettingsSection>
  )
}

export function AddAccountButton({ parts }: { parts: AgentAccountsParts }) {
  const t = useTranslations("AgentAccounts")
  return (
    <Button
      type="button"
      size="sm"
      variant="outline"
      disabled={!parts.canAddAccount}
      onClick={parts.addAccount}
    >
      <Plus aria-hidden />
      {t("addAccount")}
    </Button>
  )
}

export function AccountsLoading() {
  const t = useTranslations("AgentAccounts")
  return (
    <p
      role="status"
      className="flex items-center gap-2 text-xs text-muted-foreground"
    >
      <Loader2 className="size-3.5 animate-spin" aria-hidden />
      {t("loading")}
    </p>
  )
}

/**
 * One account's line: its colour, name and badges, how it keeps its account
 * and its readiness, opening its details; beside it the one action its
 * readiness asks for and its mode has (`offersRepair` only sharing history,
 * `offersSignIn` never a preset). `expanded` set: the details open under the
 * row (the desktop); left out: they open somewhere else (the phone's next
 * level).
 */
export function AccountRow({
  item,
  parts,
  expanded,
  onOpen,
}: {
  item: AccountListItem
  parts: AgentAccountsParts
  expanded?: boolean
  onOpen: () => void
}) {
  const t = useTranslations("AgentAccounts")
  const busy = parts.busy.has(item.id)
  const status =
    item.status === null
      ? null
      : accountStatusLabel(t, item.status, parts.agent)
  let action: ReactNode = null
  if (item.offersRepair) {
    action = (
      <Button
        type="button"
        size="xs"
        variant="outline"
        disabled={busy}
        onClick={() => parts.repair(item.id)}
      >
        {t("actions.repair")}
      </Button>
    )
  } else if (item.offersSignIn) {
    action = (
      <Button
        type="button"
        size="xs"
        disabled={busy}
        onClick={() => parts.signIn(item.id)}
      >
        {t("actions.signIn")}
      </Button>
    )
  }
  return (
    <div className="flex items-center gap-2 px-3 py-2">
      <button
        type="button"
        aria-expanded={expanded}
        onClick={onOpen}
        className="flex min-w-0 flex-1 cursor-pointer items-center gap-2.5 rounded-md text-start outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
      >
        <AccountColorDot color={item.color} />
        <span className="min-w-0 flex-1">
          <span className="flex min-w-0 items-center gap-1.5">
            <span className="truncate text-sm font-medium">{item.name}</span>
            {item.isDefault ? (
              <Badge variant="secondary">{t("badge.default")}</Badge>
            ) : null}
            {!item.enabled ? (
              <Badge variant="outline">{t("badge.off")}</Badge>
            ) : null}
          </span>
          <span className="flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground">
            <span className="shrink-0">{accountModeLabel(t, item.mode)}</span>
            {status ? (
              <>
                <span aria-hidden>·</span>
                <span
                  className="truncate"
                  aria-live="polite"
                  aria-atomic="true"
                >
                  {status}
                </span>
              </>
            ) : null}
          </span>
        </span>
        {expanded === undefined ? (
          <ChevronRight
            aria-hidden
            className="size-4 shrink-0 text-muted-foreground rtl:rotate-180"
          />
        ) : (
          <ChevronDown
            aria-hidden
            className={cn(
              "size-4 shrink-0 text-muted-foreground transition-transform",
              expanded && "rotate-180"
            )}
          />
        )}
      </button>
      {action}
    </div>
  )
}

/**
 * The global switch for moving a conversation to a backup account when its
 * account reaches a usage limit, and the order the backups are tried in.
 */
export function UsageLimitsCard({ parts }: { parts: AgentAccountsParts }) {
  const t = useTranslations("AgentAccounts")
  const switchId = useId()
  const { autoSwitch, backups } = parts
  return (
    <SettingCard>
      <SettingRow
        htmlFor={switchId}
        title={t("autoSwitch.title")}
        description={t("autoSwitch.description")}
        control={
          <Switch
            id={switchId}
            checked={autoSwitch.on === true}
            disabled={autoSwitch.on === null || autoSwitch.busy}
            onCheckedChange={autoSwitch.set}
          />
        }
      />
      {backups.items.length > 1 ? <BackupOrder parts={parts} /> : null}
    </SettingCard>
  )
}

function BackupOrder({ parts }: { parts: AgentAccountsParts }) {
  const t = useTranslations("AgentAccounts")
  const { backups } = parts
  return (
    <div className="space-y-2 p-3">
      <div className="space-y-1">
        <p className="text-sm font-medium">{t("backups.title")}</p>
        <p className="text-xs leading-5 text-muted-foreground">
          {t("backups.description")}
        </p>
      </div>
      <Reorder.Group
        as="ol"
        axis="y"
        values={backups.items.map((item) => item.id)}
        onReorder={backups.preview}
        aria-label={t("backups.title")}
        className="space-y-1.5"
      >
        {backups.items.map((item, index) => (
          <BackupOrderRow
            key={item.id}
            item={item}
            place={index + 1}
            busy={backups.busy}
            onDrop={backups.commit}
          />
        ))}
      </Reorder.Group>
    </div>
  )
}

function BackupOrderRow({
  item,
  place,
  busy,
  onDrop,
}: {
  item: AccountListItem
  place: number
  busy: boolean
  onDrop: () => void
}) {
  const t = useTranslations("AgentAccounts")
  const dragControls = useDragControls()
  const startDrag = useCallback(
    (event: PointerEvent<HTMLButtonElement>) => {
      event.preventDefault()
      dragControls.start(event)
    },
    [dragControls]
  )
  return (
    <Reorder.Item
      as="li"
      value={item.id}
      data-instance={item.id}
      drag={busy ? false : "y"}
      dragListener={false}
      dragControls={dragControls}
      dragMomentum={false}
      layout="position"
      onDragEnd={onDrop}
      className="flex items-center gap-2 rounded-md border bg-card px-2 py-1.5"
    >
      <button
        type="button"
        className="cursor-grab touch-none rounded p-0.5 text-muted-foreground hover:bg-muted active:cursor-grabbing pointer-coarse:p-2.5"
        title={t("backups.drag")}
        aria-label={t("backups.dragAccount", { name: item.name })}
        disabled={busy}
        onPointerDown={startDrag}
      >
        <GripVertical className="size-3.5" />
      </button>
      <span className="w-4 shrink-0 text-xs text-muted-foreground tabular-nums">
        {place}
      </span>
      <AccountColorDot color={item.color} />
      <span className="truncate text-sm">{item.name}</span>
      {!item.enabled ? <Badge variant="outline">{t("badge.off")}</Badge> : null}
    </Reorder.Item>
  )
}
