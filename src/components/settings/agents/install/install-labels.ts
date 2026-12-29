import type { useTranslations } from "next-intl"

import type { InstallPlan } from "@/lib/api/agent-readiness"

import type { DirectFix } from "./install-model"

export type InstallT = ReturnType<typeof useTranslations<"AgentInstall">>
type ReadinessT = ReturnType<typeof useTranslations<"AgentReadiness">>

/** How the plan installs the agent; an unknown route reads as "Other". */
export function routeLabel(t: InstallT, route: InstallPlan["route"]): string {
  switch (route) {
    case "managed_download":
      return t("install.routes.managed_download")
    case "npm":
      return t("install.routes.npm")
    case "binary_release":
      return t("install.routes.binary_release")
    default:
      return t("install.routes.unknown")
  }
}

/** Where a candidate was found; an unknown origin reads as "Other place". */
export function originLabel(t: InstallT, origin: string): string {
  switch (origin) {
    case "explicit":
      return t("diagnostics.origin.explicit")
    case "path":
      return t("diagnostics.origin.path")
    case "login_shell":
      return t("diagnostics.origin.login_shell")
    case "vendor_dir":
      return t("diagnostics.origin.vendor_dir")
    case "version_manager":
      return t("diagnostics.origin.version_manager")
    case "managed":
      return t("diagnostics.origin.managed")
    default:
      return t("diagnostics.origin.unknown")
  }
}

/** Why a candidate was used or skipped; an unknown verdict reads "Skipped". */
export function verdictLabel(t: InstallT, verdict: string): string {
  switch (verdict) {
    case "used":
      return t("diagnostics.verdict.used")
    case "superseded":
      return t("diagnostics.verdict.superseded")
    case "duplicate":
      return t("diagnostics.verdict.duplicate")
    case "too_old":
      return t("diagnostics.verdict.too_old")
    case "broken":
      return t("diagnostics.verdict.broken")
    case "unreadable_version":
      return t("diagnostics.verdict.unreadable_version")
    case "not_executable":
      return t("diagnostics.verdict.not_executable")
    case "excluded_by_source":
      return t("diagnostics.verdict.excluded_by_source")
    default:
      return t("diagnostics.verdict.unknown")
  }
}

/** A prerequisite's fix, worded as on the readiness rows. */
export function directFixLabel(t: ReadinessT, fix: DirectFix): string {
  switch (fix) {
    case "enable":
      return t("fix.enable")
    case "install_runtime":
      // The only one a plan asks for.
      return t("fix.installRuntime", { runtime: "Node.js" })
    case "use_managed":
      return t("fix.useManaged")
    case "update_mine":
      return t("fix.updateMine")
    case "repair_shared_folder":
      return t("fix.repairSharedFolder")
  }
}
