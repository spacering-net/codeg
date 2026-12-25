import type { useTranslations } from "next-intl"

import type { AccountMode } from "@/lib/agent-contract"

import type { AccountStatus, SlugIssue } from "./account-model"

export type AccountsT = ReturnType<typeof useTranslations<"AgentAccounts">>

/** How an account keeps its account; `null` is the default account. */
export function accountModeLabel(t: AccountsT, mode: AccountMode | null) {
  switch (mode) {
    case null:
      return t("mode.default")
    case "separate_folder":
      return t("mode.separateFolder")
    case "share_history":
      return t("mode.shareHistory")
    case "preset":
      return t("mode.preset")
  }
}

/** What choosing `mode` in the add dialog means. */
export function accountModeHint(
  t: AccountsT,
  mode: AccountMode,
  agent: string
) {
  switch (mode) {
    case "separate_folder":
      return t("add.modeHint.separateFolder", { agent })
    case "share_history":
      return t("add.modeHint.shareHistory", { agent })
    case "preset":
      return t("add.modeHint.preset", { agent })
  }
}

/** An unknown sign-in reads as its own words, never as signed out. */
export function accountStatusLabel(
  t: AccountsT,
  status: AccountStatus,
  agent: string
) {
  switch (status) {
    case "checking":
      return t("status.checking")
    case "signed_in":
      return t("status.signedIn")
    case "signed_out":
      return t("status.signedOut")
    case "sign_in_unknown":
      return t("status.signInUnknown")
    case "disabled":
      return t("status.disabled")
    case "needs_repair":
      return t("status.needsRepair")
    case "broken":
      return t("status.broken")
    case "unavailable":
      return t("status.unavailable", { agent })
    case "unknown":
      return t("status.unknown")
  }
}

export function slugIssueLabel(t: AccountsT, issue: SlugIssue) {
  switch (issue) {
    case "empty":
      return t("add.slugEmpty")
    case "invalid":
      return t("add.slugInvalid")
    case "taken":
      return t("add.slugTaken")
  }
}
