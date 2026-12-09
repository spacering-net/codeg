"use client"

/**
 * The text of a settings problem (the nine `SettingsProblem` kinds from the
 * backend, plus the form's own parse failures).
 */

import { useCallback } from "react"
import { useTranslations } from "next-intl"

import type { SettingType } from "@/lib/extensions/types.gen"

import type { FormProblem } from "./form-model"

/** A resolver for problem texts in the current language. */
export function useProblemText(): (problem: FormProblem) => string {
  const t = useTranslations("extensions.U4")
  const typeName = useCallback(
    (type: SettingType): string => {
      switch (type) {
        case "string":
          return t("type.string")
        case "number":
          return t("type.number")
        case "integer":
          return t("type.integer")
        case "boolean":
          return t("type.boolean")
      }
    },
    [t]
  )
  return useCallback(
    (problem: FormProblem): string => {
      switch (problem.kind) {
        case "notAnObject":
          return t("problem.notAnObject")
        case "unknownKey":
          return t("problem.unknownKey")
        case "secretInValues":
          return t("problem.secretInValues")
        case "wrongType":
          return t("problem.wrongType", { type: typeName(problem.expected) })
        case "notAllowed":
          return t("problem.notAllowed")
        case "belowMin":
          return t("problem.belowMin", { min: String(problem.min) })
        case "aboveMax":
          return t("problem.aboveMax", { max: String(problem.max) })
        case "required":
          return t("problem.required")
        case "secretRequired":
          return t("problem.secretRequired")
        case "notANumber":
          return t("problem.notANumber")
        case "notAnInteger":
          return t("problem.notAnInteger")
      }
    },
    [t, typeName]
  )
}
