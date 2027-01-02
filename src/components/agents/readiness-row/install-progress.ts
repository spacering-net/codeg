import type { useFormatter, useTranslations } from "next-intl"

import type { InstallState } from "@/lib/agent-contract"

export type Installing = Extract<InstallState, { type: "installing" }>

const MB = 1024 * 1024

/**
 * What a running install says about itself, on the rows and in the install
 * dialog: "x / y MB" while it downloads, that it is trying again after the
 * connection was lost, else how far it is.
 */
export function installProgressText(
  t: ReturnType<typeof useTranslations<"AgentReadiness">>,
  format: ReturnType<typeof useFormatter>,
  { retrying, done, total, progress }: Installing
): string {
  if (retrying) return t("status.retrying")
  if (done !== undefined && (total === undefined || done < total)) {
    // Both numbers get the same digits, so they read as one measure.
    const digits = (total ?? done) >= 10 * MB ? 0 : 1
    const mb = (bytes: number) =>
      format.number(bytes / MB, {
        minimumFractionDigits: digits,
        maximumFractionDigits: digits,
      })
    return total === undefined
      ? t("status.downloadingSoFar", { done: mb(done) })
      : t("status.downloading", { done: mb(done), total: mb(total) })
  }
  return progress === undefined
    ? t("status.installing")
    : t("status.installingProgress", { progress: Math.round(progress) })
}
