"use client"

import { useTranslations } from "next-intl"

import type { UsageNotApplicable } from "@/lib/types"

/** Why an enabled agent has no limits to show, in one line. */
export function useNotApplicableText() {
  const t = useTranslations("UsageLimits")
  return (reason: UsageNotApplicable) => {
    switch (reason.kind) {
      case "api_key":
        return t("na.apiKey", { var: reason.var })
      case "provider_without_balance":
        return t("na.providerWithoutBalance", { name: reason.provider_name })
      case "provider_without_key":
        return t("na.providerWithoutKey", { name: reason.provider_name })
      case "provider_endpoint_refused":
        return t("na.providerEndpointRefused", { name: reason.provider_name })
      case "no_source":
        return t("na.noSource")
      case "unknown_auth":
        return t("na.unknownAuth")
      case "custom_home":
        return t("na.customHome", { var: reason.var })
    }
  }
}
