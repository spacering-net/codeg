import { useFormatter, useLocale, useTranslations } from "next-intl"

import { installProgressText } from "@/components/agents/readiness-row"
import { resetClock } from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"

import type {
  ConnectionProblem,
  ProgramState,
  RowConnection,
} from "./agent-row"

/** The state of an agent's program in words; `newer`: the version it can be
 *  upgraded to. */
export function useProgramText(): (
  program: ProgramState,
  newer: string | null
) => string {
  const t = useTranslations("AcpAgentSettings.list.state")
  const tReadiness = useTranslations("AgentReadiness")
  const format = useFormatter()
  return (program, newer) => {
    switch (program.type) {
      case "installing": {
        const { upgrading, retrying, done } = program.install
        // How much is downloaded says more.
        if (!upgrading || retrying || done !== undefined) {
          return installProgressText(tReadiness, format, program.install)
        }
        return newer ? t("upgrading_to", { version: newer }) : t("upgrading")
      }
      case "broken":
        return program.why === "needs_runtime"
          ? t(program.why, { runtime: program.runtime })
          : t(program.why)
      default:
        return t(program.type)
    }
  }
}

/** Why there is nothing to run on, in words. */
export function useProblemText(): (problem: ConnectionProblem) => string {
  const t = useTranslations("AcpAgentSettings.list.state")
  const tStatus = useTranslations("Sources.status")
  const locale = useLocale()
  const now = useNow(60_000)
  return (problem) => {
    switch (problem.type) {
      case "used_up":
        return problem.until
          ? t("used_up_until", {
              time: resetClock(Date.parse(problem.until), now, locale),
            })
          : t("used_up")
      case "key_refused":
      case "no_key":
      case "no_address":
        return tStatus(problem.type)
      default:
        return t(problem.type)
    }
  }
}

/** What is left of a connection, or that it is paid by use; `null`: nothing
 *  is known. */
export function useWhatIsLeft(): (connection: RowConnection) => string | null {
  const t = useTranslations("AcpAgentSettings.list")
  return ({ left, metered }) =>
    left !== null ? t("left", { percent: left }) : metered ? t("metered") : null
}
