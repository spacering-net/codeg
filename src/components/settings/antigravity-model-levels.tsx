"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { Plus, X } from "lucide-react"

import { FetchedModelPicker } from "@/components/settings/provider-models"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import type { ProviderModelsState } from "@/hooks/use-provider-models"
import { normalizeModelIds } from "@/lib/types"
import { cn } from "@/lib/utils"

/**
 * The reasoning levels an Antigravity binding declares per model.
 *
 * `agy acp` offers a reasoning level only for a model its list holds as
 * `<id>-<level>` variants, and gateways list bare ids — so the binding's model
 * value names, per model, the levels it takes, and the launch writes the
 * whole list as `AGY_LLM_GATEWAY_MODELS` (`src-tauri/src/acp/antigravity_gateway.rs`,
 * which this mirrors).
 */

/** The level suffixes `agy acp` groups into its reasoning-level option. */
export const ANTIGRAVITY_LEVELS = [
  "low",
  "medium",
  "high",
  "xhigh",
  "max",
] as const
export type AntigravityLevel = (typeof ANTIGRAVITY_LEVELS)[number]

export interface AntigravityModelLevels {
  id: string
  levels?: AntigravityLevel[]
  defaultLevel?: AntigravityLevel
}

/** The binding's model value: the CLI's default model and the gateway's
 *  models with their levels. */
export interface AntigravityBindingModel {
  default?: string
  models?: AntigravityModelLevels[]
}

function isLevel(value: unknown): value is AntigravityLevel {
  return (ANTIGRAVITY_LEVELS as readonly unknown[]).includes(value)
}

/** The stored value, read leniently: a plain string is the default model. */
export function parseAntigravityBindingModel(
  raw: string | null | undefined
): AntigravityBindingModel {
  const text = raw?.trim()
  if (!text) return {}
  if (!text.startsWith("{")) return { default: text }
  try {
    const value = JSON.parse(text) as Record<string, unknown>
    const out: AntigravityBindingModel = {}
    if (typeof value.default === "string" && value.default.trim()) {
      out.default = value.default.trim()
    }
    if (Array.isArray(value.models)) {
      out.models = value.models.flatMap((entry): AntigravityModelLevels[] => {
        if (!entry || typeof entry !== "object") return []
        const { id, levels, defaultLevel } = entry as Record<string, unknown>
        if (typeof id !== "string" || !id.trim()) return []
        const row: AntigravityModelLevels = { id: id.trim() }
        const picked = Array.isArray(levels) ? levels.filter(isLevel) : []
        if (picked.length > 0) row.levels = picked
        if (isLevel(defaultLevel) && picked.includes(defaultLevel)) {
          row.defaultLevel = defaultLevel
        }
        return [row]
      })
    }
    return out
  } catch {
    return {}
  }
}

/** The value to store, or null when it holds nothing. */
export function serializeAntigravityBindingModel(
  value: AntigravityBindingModel
): string | null {
  const out: AntigravityBindingModel = {}
  const defaultModel = value.default?.trim()
  if (defaultModel) out.default = defaultModel
  const models = (value.models ?? []).flatMap((row) => {
    const id = row.id.trim()
    if (!id) return []
    const levels = ANTIGRAVITY_LEVELS.filter((level) =>
      row.levels?.includes(level)
    )
    const entry: AntigravityModelLevels = { id }
    if (levels.length > 0) {
      entry.levels = levels
      entry.defaultLevel =
        row.defaultLevel && levels.includes(row.defaultLevel)
          ? row.defaultLevel
          : defaultLevelOf(levels)
    }
    return [entry]
  })
  // An emptied list is kept as one: it is the user's, and a missing list is
  // what the panel fills from the provider's models.
  if (value.models) out.models = models
  return out.default || out.models ? JSON.stringify(out) : null
}

/** The stored value with its default model replaced — the raw editor owns
 *  `AGY_ACP_DEFAULT_MODEL`, the levels stay as stored. */
export function withAntigravityDefaultModel(
  raw: string | null | undefined,
  defaultModel: string | null
): string | null {
  const value = parseAntigravityBindingModel(raw)
  return serializeAntigravityBindingModel({
    ...value,
    default: defaultModel ?? undefined,
  })
}

/** The level a model starts a session on when none is picked: high when it
 *  has one (the CLI's own default for its Gemini models), else its first. */
function defaultLevelOf(
  levels: readonly AntigravityLevel[]
): AntigravityLevel | undefined {
  return levels.includes("high") ? "high" : levels[0]
}

/** The levels Antigravity's own Google catalog gives these models (`agy acp`
 *  1.6.4), filled in when such a model is added. Only models in
 *  {@link SPLIT_VERIFIED}: its `gemini-3.1-pro` (low, high) is not one. */
const KNOWN_LEVELS: Record<string, AntigravityLevel[]> = {
  "gemini-4-neon": ["low", "medium", "high", "xhigh"],
  "gemini-4-hydrogen": ["low", "medium", "high", "xhigh"],
  "gemini-4-carbon": ["low", "medium", "high"],
  "gemini-4-argon": ["low", "medium", "high"],
  "gemini-3.8-flash": ["low", "medium", "high"],
  "gemini-3.7-flash": ["low", "medium", "high"],
  "gemini-3.6-flash": ["low", "medium", "high"],
}

/** The models `agy acp` 1.5.20–1.6.4 sends as base id + level. For
 *  another id it sends the suffixed variant itself (`<id>-high`), which a
 *  gateway is unlikely to know, or, for `gemini-3.1-pro`,
 *  `gemini-3.1-pro-preview` at medium effort with `high` picked. */
const SPLIT_VERIFIED = new Set([
  "gemini-3.6-flash",
  "gemini-3.7-flash",
  "gemini-3.8-flash",
  "gemini-4-argon",
  "gemini-4-carbon",
  "gemini-4-hydrogen",
  "gemini-4-neon",
])

/** A row for a model just added: the levels Antigravity's catalog knows for
 *  it, or none. */
export function antigravityRowFor(id: string): AntigravityModelLevels {
  const levels = KNOWN_LEVELS[id]
  return levels
    ? { id, levels: [...levels], defaultLevel: defaultLevelOf(levels) }
    : { id }
}

/** Whether these rows replace the gateway's list at launch: only once a
 *  model has a level (`gateway_models` in the Rust twin). */
export function antigravityRowsReplaceList(
  rows: readonly AntigravityModelLevels[]
): boolean {
  return rows.some((row) => (row.levels?.length ?? 0) > 0)
}

/** Whether `model` — a bare id or one of its `<id>-<level>` variants — is in
 *  the list these rows make. */
export function antigravityRowsList(
  rows: readonly AntigravityModelLevels[],
  model: string
): boolean {
  return rows.some(
    (row) =>
      row.id === model ||
      (row.levels ?? []).some((level) => `${row.id}-${level}` === model)
  )
}

/** Whether `agy acp` is known to send this model's levels correctly. */
export function antigravitySplitVerified(id: string): boolean {
  return SPLIT_VERIFIED.has(id)
}

/** The rows for `ids`, keeping those already there. */
function rowsFor(
  ids: readonly string[],
  rows: readonly AntigravityModelLevels[]
): AntigravityModelLevels[] {
  const byId = new Map(rows.map((row) => [row.id, row]))
  return normalizeModelIds(ids).map(
    (id) => byId.get(id) ?? antigravityRowFor(id)
  )
}

export function AntigravityModelLevelsEditor({
  rows,
  onChange,
  state,
  disabled = false,
}: {
  rows: AntigravityModelLevels[]
  onChange: (rows: AntigravityModelLevels[]) => void
  /** The bound provider's models; `null` when they cannot be fetched. */
  state: ProviderModelsState | null
  disabled?: boolean
}) {
  const t = useTranslations("AcpAgentSettings.antigravity.levels")
  const tList = useTranslations("ProviderModels.list")
  const [typed, setTyped] = useState("")
  const ids = rows.map((row) => row.id)

  const add = () => {
    const next = rowsFor([...ids, ...typed.split(/[\s,]+/)], rows)
    if (next.length !== rows.length) onChange(next)
    setTyped("")
  }
  const update = (id: string, patch: Partial<AntigravityModelLevels>) =>
    onChange(rows.map((row) => (row.id === id ? { ...row, ...patch } : row)))
  const toggle = (row: AntigravityModelLevels, level: AntigravityLevel) => {
    const had = row.levels ?? []
    const levels = had.includes(level)
      ? had.filter((l) => l !== level)
      : ANTIGRAVITY_LEVELS.filter((l) => l === level || had.includes(l))
    update(row.id, {
      levels,
      defaultLevel:
        row.defaultLevel && levels.includes(row.defaultLevel)
          ? row.defaultLevel
          : defaultLevelOf(levels),
    })
  }

  return (
    <div className="space-y-2">
      <div className="flex min-h-7 items-center justify-between gap-2">
        <span className="text-2xs text-muted-foreground">{t("models")}</span>
        {state && (state.request != null || state.missing != null) ? (
          <FetchedModelPicker
            state={state}
            configured={ids}
            onConfirm={(picked) => onChange(rowsFor(picked, rows))}
            disabled={disabled}
          />
        ) : null}
      </div>

      {rows.length > 0 ? (
        <div className="divide-y rounded-md border">
          {rows.map((row) => {
            const levels = row.levels ?? []
            return (
              <div key={row.id} className="space-y-1.5 px-2.5 py-2">
                <div className="flex items-center gap-2">
                  <span className="min-w-0 flex-1 truncate font-mono text-2xs">
                    {row.id}
                  </span>
                  {levels.length > 1 ? (
                    <Select
                      disabled={disabled}
                      onValueChange={(value) => {
                        if (isLevel(value))
                          update(row.id, { defaultLevel: value })
                      }}
                      value={row.defaultLevel ?? defaultLevelOf(levels)}
                    >
                      <SelectTrigger
                        aria-label={t("defaultLevelOf", { id: row.id })}
                        className="h-6 w-auto gap-1 px-2 text-2xs"
                      >
                        <span className="text-muted-foreground">
                          {t("defaultLevel")}
                        </span>
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent align="end">
                        {levels.map((level) => (
                          <SelectItem key={level} value={level}>
                            {t(`names.${level}`)}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  ) : null}
                  <Button
                    aria-label={tList("remove", { id: row.id })}
                    className="h-6 w-6 shrink-0 text-muted-foreground"
                    disabled={disabled}
                    onClick={() =>
                      onChange(rows.filter((other) => other.id !== row.id))
                    }
                    size="icon"
                    type="button"
                    variant="ghost"
                  >
                    <X className="size-3" />
                  </Button>
                </div>
                <div className="flex flex-wrap gap-1">
                  {ANTIGRAVITY_LEVELS.map((level) => {
                    const on = levels.includes(level)
                    return (
                      <button
                        aria-pressed={on}
                        className={cn(
                          "h-6 rounded-4xl border px-2.5 text-2xs transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50",
                          on
                            ? "border-primary bg-primary/10 text-foreground"
                            : "text-muted-foreground hover:text-foreground"
                        )}
                        disabled={disabled}
                        key={level}
                        onClick={() => toggle(row, level)}
                        type="button"
                      >
                        {t(`names.${level}`)}
                      </button>
                    )
                  })}
                </div>
                {levels.length > 0 && !antigravitySplitVerified(row.id) ? (
                  <p className="text-2xs text-amber-600 dark:text-amber-400">
                    {t("unverified", { id: row.id })}
                  </p>
                ) : null}
              </div>
            )
          })}
        </div>
      ) : (
        <p className="text-2xs text-muted-foreground">{t("empty")}</p>
      )}

      <div className="flex items-center gap-1">
        <Input
          aria-label={tList("addPlaceholder")}
          className="h-7 text-xs"
          disabled={disabled}
          onChange={(event) => setTyped(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.nativeEvent.isComposing) {
              event.preventDefault()
              add()
            }
          }}
          placeholder={tList("addPlaceholder")}
          value={typed}
        />
        <Button
          className="h-7"
          disabled={disabled || !typed.trim()}
          onClick={add}
          size="xs"
          type="button"
          variant="outline"
        >
          <Plus />
          {tList("add")}
        </Button>
      </div>
    </div>
  )
}
