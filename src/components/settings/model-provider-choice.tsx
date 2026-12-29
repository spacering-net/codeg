"use client"

import { useCallback, type ReactNode } from "react"
import { useTranslations } from "next-intl"

import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import {
  PROVIDER_PRESETS,
  findPreset,
  type ProviderPreset,
} from "@/lib/provider-presets"
import type { ModelProviderInfo, ProviderProtocol } from "@/lib/types"

/** The choice of an address of the user's own. */
export const CUSTOM_PROVIDER = "__custom__"

/** A provider there is (its id), a well-known service (its preset's), or
 *  {@link CUSTOM_PROVIDER}. */
export type ProviderPick = number | string

/** "Kimi (China)" / "Anthropic". */
export function usePresetLabel() {
  const t = useTranslations("ModelProviderSettings")
  return useCallback(
    (preset: ProviderPreset) =>
      preset.region
        ? t("presetWithRegion", {
            name: preset.name,
            region: t(`presetRegion.${preset.region}`),
          })
        : preset.name,
    [t]
  )
}

/** A labelled part of a provider's form. */
export function ProviderField({
  label,
  htmlFor,
  children,
}: {
  label: string
  htmlFor?: string
  children: ReactNode
}) {
  return (
    <div className="space-y-1.5">
      <label htmlFor={htmlFor} className="text-xs font-medium">
        {label}
      </label>
      {children}
    </div>
  )
}

/** The hosts a provider is at. */
function hostsOf({ endpoints }: ModelProviderInfo): string {
  const hosts = endpoints.map(({ baseUrl }) => {
    try {
      return new URL(baseUrl).host
    } catch {
      return baseUrl
    }
  })
  return [...new Set(hosts)].join(", ")
}

/**
 * Which provider: the ones there are, then the well-known services, an
 * address of the user's own last.
 */
export function ProviderChoice({
  label,
  value,
  existing = [],
  protocols,
  disabled,
  onChange,
  children,
}: {
  label: string
  /** `null`: nothing chosen yet. */
  value: ProviderPick | null
  existing?: readonly ModelProviderInfo[]
  /** Only the services that serve one of these; absent: all of them. */
  protocols?: readonly ProviderProtocol[]
  disabled?: boolean
  onChange: (value: ProviderPick) => void
  /** What goes beside it. */
  children?: ReactNode
}) {
  const t = useTranslations("ModelProviderSettings")
  const presetLabel = usePresetLabel()
  const presets = PROVIDER_PRESETS.filter(
    ({ endpoints }) =>
      !protocols || endpoints.some((e) => protocols.includes(e.protocol))
  )
  const pick = (next: string) => {
    if (next === CUSTOM_PROVIDER || findPreset(next)) onChange(next)
    // Radix may report an empty value of its own as the items change.
    else if (next) onChange(Number(next))
  }
  return (
    <ProviderField label={label}>
      <div className="flex items-center gap-2">
        <Select
          value={value === null ? "" : String(value)}
          disabled={disabled}
          onValueChange={pick}
        >
          <SelectTrigger
            className="h-8 min-w-0 flex-1 text-xs"
            aria-label={label}
          >
            <SelectValue placeholder={t("choosePlaceholder")} />
          </SelectTrigger>
          <SelectContent>
            {existing.length > 0 ? (
              <SelectGroup>
                <SelectLabel>{t("chooseExisting")}</SelectLabel>
                {existing.map((provider) => (
                  <SelectItem
                    key={provider.id}
                    value={String(provider.id)}
                    description={hostsOf(provider)}
                  >
                    {provider.name}
                  </SelectItem>
                ))}
              </SelectGroup>
            ) : null}
            <SelectGroup>
              {existing.length > 0 ? (
                <SelectLabel>{t("newProvider")}</SelectLabel>
              ) : null}
              {presets.map((preset) => (
                <SelectItem key={preset.id} value={preset.id}>
                  {presetLabel(preset)}
                </SelectItem>
              ))}
              <SelectItem value={CUSTOM_PROVIDER}>
                {t("presetCustom")}
              </SelectItem>
            </SelectGroup>
          </SelectContent>
        </Select>
        {children}
      </div>
    </ProviderField>
  )
}
