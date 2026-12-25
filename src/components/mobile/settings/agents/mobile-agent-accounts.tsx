"use client"

import { useEffect } from "react"
import { createPortal } from "react-dom"
import { useTranslations } from "next-intl"
import { Users } from "lucide-react"

import {
  AccountColorDot,
  AccountRow,
  AccountsLoading,
  AddAccountButton,
  AgentAccountsDesktopLayout,
  UsageLimitsCard,
  type AccountListItem,
  type AgentAccountsParts,
} from "@/components/settings/agents/accounts"
import {
  accountModeLabel,
  accountStatusLabel,
} from "@/components/settings/agents/accounts/account-labels"
import {
  SettingsError,
  SettingsSection,
} from "@/components/shared/settings-section"
import type { AgentInstanceId } from "@/lib/agent-contract"

import { MobileSettingsBar } from "../mobile-settings-bar"

/**
 * An agent's Accounts section in the touch UI: on a phone the accounts in the
 * agent's details, each opening a screen of its own (`sub`'s second level);
 * on a wide screen the desktop's, an account's details under its row.
 *
 * The section holds the accounts' state and is part of the agent's details,
 * so an account's screen is drawn from here, into the `screen` the details
 * keep for it (`MobileAgentDetail`): both stay the one instance, and the
 * details are where they were on the way back.
 */
export function MobileAgentAccounts({
  parts,
  instance,
  wide,
  screen,
  onBack,
  onUnknown,
}: {
  parts: AgentAccountsParts
  /** The account the address names, unchecked. */
  instance: AgentInstanceId | null
  wide: boolean
  screen: HTMLElement | null
  onBack: () => void
  /** `instance` names none of the agent's accounts. */
  onUnknown: () => void
}) {
  const t = useTranslations("AgentAccounts")
  const unknown = instance !== null && !parts.loading && parts.selected === null
  useEffect(() => {
    if (unknown) onUnknown()
  }, [onUnknown, unknown])

  if (wide) return <AgentAccountsDesktopLayout parts={parts} />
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
            {parts.accounts.map((item) => (
              <li
                key={item.id}
                data-instance={item.id}
                className="overflow-hidden rounded-lg border bg-card"
              >
                <AccountRow
                  item={item}
                  parts={parts}
                  onOpen={() => parts.select(item.id)}
                />
              </li>
            ))}
          </ul>
          <UsageLimitsCard parts={parts} />
        </>
      )}
      {parts.dialogs}
      {instance !== null && screen
        ? createPortal(<AccountScreen parts={parts} onBack={onBack} />, screen)
        : null}
    </SettingsSection>
  )
}

/** One account's screen: ← back to its agent and the account's name, over
 *  what it is and the section's own editor. */
function AccountScreen({
  parts,
  onBack,
}: {
  parts: AgentAccountsParts
  onBack: () => void
}) {
  const { selected } = parts
  return (
    <>
      <MobileSettingsBar
        title={selected?.name ?? parts.agent}
        onBack={onBack}
        nested
      />
      <div className="min-h-0 flex-1 overflow-y-auto">
        {selected ? (
          <>
            <AccountSummary item={selected} agent={parts.agent} />
            {parts.detail}
          </>
        ) : parts.loading ? (
          <div className="p-4">
            <AccountsLoading />
          </div>
        ) : null}
      </div>
    </>
  )
}

/** What the account's row says of it: whose it is, how it is kept and how it
 *  is doing. */
function AccountSummary({
  item,
  agent,
}: {
  item: AccountListItem
  agent: string
}) {
  const t = useTranslations("AgentAccounts")
  return (
    <p className="flex flex-wrap items-center gap-x-1.5 px-4 pt-3 text-xs leading-5 text-muted-foreground">
      <AccountColorDot color={item.color} />
      {item.isDefault ? null : (
        <>
          <span>{agent}</span>
          <span aria-hidden>·</span>
        </>
      )}
      <span>{accountModeLabel(t, item.mode)}</span>
      {item.status ? (
        <>
          <span aria-hidden>·</span>
          <span aria-live="polite" aria-atomic="true">
            {accountStatusLabel(t, item.status, agent)}
          </span>
        </>
      ) : null}
    </p>
  )
}
