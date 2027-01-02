"use client"

import { useId } from "react"
import { useTranslations } from "next-intl"

import { ProviderField } from "@/components/settings/model-provider-choice"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import type { KeyForm } from "@/lib/agent-contract"

/** Which network CodeBuddy signs in to; unset is the one outside China. */
const CODEBUDDY_REGION = "CODEBUDDY_INTERNET_ENVIRONMENT"
const CODEBUDDY_REGIONS = ["internal", "ioa"] as const
const REGION_UNSET = "@unset"

/** The variables with a value, trimmed: an empty field sets none. */
export function filledIn(
  values: Readonly<Record<string, string>>
): Record<string, string> {
  return Object.fromEntries(
    Object.entries(values)
      .map(([name, value]) => [name, value.trim()] as const)
      .filter(([, value]) => value !== "")
  )
}

/**
 * The key of an agent's own vendor and what goes with it: a region, an
 * address of a company's own.
 */
export function KeyFields({
  form,
  values,
  storedKey,
  disabled = false,
  autoFocus = false,
  onChange,
}: {
  form: KeyForm
  /** By variable. */
  values: Readonly<Record<string, string>>
  /** The stored key as it may be shown; an empty field then keeps it. */
  storedKey?: string
  disabled?: boolean
  autoFocus?: boolean
  onChange: (values: Record<string, string>) => void
}) {
  const t = useTranslations("SourceSettings.key")
  const id = useId()
  const set = (name: string, value: string) =>
    onChange({ ...values, [name]: value })
  return (
    <>
      <ProviderField htmlFor={`${id}-key`} label={t("key")} variable={form.env}>
        <Input
          id={`${id}-key`}
          type="password"
          autoComplete="off"
          spellCheck={false}
          autoFocus={autoFocus}
          value={values[form.env] ?? ""}
          placeholder={storedKey ? t("keep", { key: storedKey }) : undefined}
          disabled={disabled}
          onChange={(event) => set(form.env, event.target.value)}
        />
      </ProviderField>
      {form.extra?.map((name) => {
        const fieldId = `${id}-${name}`
        const value = values[name] ?? ""
        if (name === CODEBUDDY_REGION) {
          return (
            <ProviderField
              key={name}
              htmlFor={fieldId}
              label={t("region.title")}
              variable={name}
            >
              <Select
                value={value || REGION_UNSET}
                onValueChange={(next) =>
                  set(name, next === REGION_UNSET ? "" : next)
                }
                disabled={disabled}
              >
                <SelectTrigger id={fieldId} className="w-full">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value={REGION_UNSET}>
                    {t("region.unset")}
                  </SelectItem>
                  {CODEBUDDY_REGIONS.map((region) => (
                    <SelectItem key={region} value={region}>
                      {t(`region.${region}`)}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </ProviderField>
          )
        }
        const isAddress = /_(URL|HOST)$/.test(name)
        return (
          <ProviderField
            key={name}
            htmlFor={fieldId}
            label={isAddress ? t("address") : name}
            variable={isAddress ? name : undefined}
          >
            <Input
              id={fieldId}
              value={value}
              autoComplete="off"
              spellCheck={false}
              placeholder={isAddress ? "https://" : undefined}
              disabled={disabled}
              onChange={(event) => set(name, event.target.value)}
            />
          </ProviderField>
        )
      })}
    </>
  )
}
