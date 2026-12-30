"use client"

/**
 * The optional ACP client capabilities, one row each: what codeg tells a custom
 * agent, on `initialize`, that it can do.
 *
 * An agent holds back what the client did not claim, and nothing it answers
 * tells which claims it reads. So codeg decides by the CLI where it knows it
 * ("automatic"), and the user can turn each on or off. Only capabilities codeg
 * can act on are here; the Rust twin of the list is `ClientCapability`.
 */

import { useTranslations } from "next-intl"

import { SettingRow } from "@/components/shared/setting-card"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"

/** By the capability's path under `clientCapabilities`. */
export type ClientCapabilityChoices = Record<string, boolean>

const CAPABILITIES = [
  {
    key: "elicitation.form",
    label: "clientCapabilityFormLabel",
    hint: "clientCapabilityFormHint",
  },
  {
    key: "session.notices",
    label: "clientCapabilityNoticesLabel",
    hint: "clientCapabilityNoticesHint",
  },
  {
    key: "session.compaction",
    label: "clientCapabilityCompactionLabel",
    hint: "clientCapabilityCompactionHint",
  },
  {
    key: "session.configOptions.boolean",
    label: "clientCapabilityBooleanLabel",
    hint: "clientCapabilityBooleanHint",
  },
  {
    key: "session.tokenUsage",
    label: "clientCapabilityTokensLabel",
    hint: "clientCapabilityTokensHint",
  },
  {
    key: "session.promptSuggestions",
    label: "clientCapabilitySuggestionsLabel",
    hint: "clientCapabilitySuggestionsHint",
  },
] as const

interface ClientCapabilityRowsProps {
  /** The ones turned on or off; one that is missing is automatic. */
  value: ClientCapabilityChoices
  /** What automatic does for this agent, where that is known. */
  defaults?: ClientCapabilityChoices
  /** Null is back to automatic. */
  onChange: (key: string, on: boolean | null) => void
  disabled?: boolean
}

export function ClientCapabilityRows({
  value,
  defaults,
  onChange,
  disabled,
}: ClientCapabilityRowsProps) {
  const t = useTranslations("AcpAgentSettings")

  return CAPABILITIES.map(({ key, label, hint }) => {
    const id = `client-capability-${key.replaceAll(".", "-")}`
    const chosen = value[key]
    const byDefault = defaults?.[key]
    return (
      <SettingRow
        key={key}
        title={t(label)}
        description={
          <>
            {t(hint)}{" "}
            <code dir="ltr" className="font-mono text-[0.6875rem]">
              {key}
            </code>
          </>
        }
        htmlFor={id}
        control={
          <Select
            value={chosen === undefined ? "auto" : chosen ? "on" : "off"}
            onValueChange={(choice) =>
              onChange(key, choice === "auto" ? null : choice === "on")
            }
            disabled={disabled}
          >
            <SelectTrigger
              id={id}
              size="sm"
              aria-label={t(label)}
              className="bg-background"
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent align="end">
              <SelectItem value="auto">
                {byDefault === undefined
                  ? t("clientCapabilityAuto")
                  : byDefault
                    ? t("clientCapabilityAutoOn")
                    : t("clientCapabilityAutoOff")}
              </SelectItem>
              <SelectItem value="on">{t("clientCapabilityOn")}</SelectItem>
              <SelectItem value="off">{t("clientCapabilityOff")}</SelectItem>
            </SelectContent>
          </Select>
        }
      />
    )
  })
}
