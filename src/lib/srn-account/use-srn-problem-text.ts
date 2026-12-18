"use client"

import { useCallback } from "react"
import { useTranslations } from "next-intl"

import type { SrnProblem } from "./problems"

/** A problem in the person's language: the backend's key when it named one,
 *  its own English otherwise. As the status bar's entry says them. Stable
 *  across renders, so effects may depend on it. */
export function useSrnProblemText(): (problem: SrnProblem) => string {
  const t = useTranslations("SrnAccount")
  return useCallback(
    (problem: SrnProblem) => {
      if (!problem.name) {
        return t("unknownError", { message: problem.fallback })
      }
      const { seconds = "", status = "", url = "" } = problem.params
      if (problem.name === "rateLimited" && !seconds) {
        return t("errorsPlain.rateLimited")
      }
      if (problem.name === "server" && !status) return t("errorsPlain.server")
      return t(`errors.${problem.name}`, { seconds, status, url })
    },
    [t]
  )
}
