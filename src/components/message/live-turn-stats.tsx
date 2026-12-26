"use client"

import { useEffect, useMemo, useState, type ReactNode } from "react"
import { useLocale, useTranslations } from "next-intl"
import type { Item, ToolCall } from "@/lib/agent-contract"
import { describeEditFiles } from "@/lib/activity/edit"
import { toolInputText, toolRenderName } from "@/lib/tool-call-normalization"
import type { TimelineTurnView } from "@/stores/conversation-runtime/shape"
import { formatElapsedLabel } from "@/lib/format-elapsed"
import {
  countUnifiedDiffLineChanges,
  estimateChangedLineStats,
} from "@/lib/line-change-stats"
import { FilePenLine, Plane, Timer } from "lucide-react"
import {
  useTokenOutputSpeed,
  type SpeedSample,
} from "@/hooks/use-token-output-speed"

interface LiveTurnStatsProps {
  /** The running turn; `null` once it has ended while `trailing` still has
   *  something to say (work the turn left running). */
  turn: TimelineTurnView | null
  /** Drawn after the figures, at the row's end — the "N running" chip. */
  trailing?: ReactNode
  /** Suspend the elapsed clock and token-speed sampler while the surface is
   *  hidden (background tab, covered workspace, or minimized window). */
  paused?: boolean
}

interface LineChangeStats {
  additions: number
  deletions: number
}

interface LiveEditStats extends LineChangeStats {
  files: number
}

function formatCompactInt(n: number, formatter: Intl.NumberFormat): string {
  if (n < 1000) return String(n)
  return formatter.format(n)
}

function asObject(value: unknown): Record<string, unknown> | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null
  return value as Record<string, unknown>
}

function parseInputObject(
  input: string | null
): Record<string, unknown> | null {
  if (!input) return null
  try {
    return asObject(JSON.parse(input))
  } catch {
    return null
  }
}

function unescapeInlineEscapes(text: string): string {
  return text
    .replace(/\\r\\n/g, "\n")
    .replace(/\\n/g, "\n")
    .replace(/\\t/g, "\t")
}

function looksLikeDiffPayload(input: string): boolean {
  const normalized = unescapeInlineEscapes(input)
  return (
    normalized.includes("*** Begin Patch") ||
    normalized.includes("*** Update File:") ||
    /^diff --git /m.test(normalized) ||
    (/^--- .+/m.test(normalized) && /^\+\+\+ .+/m.test(normalized)) ||
    /^@@ /m.test(normalized)
  )
}

function extractPatchText(
  rawInput: string | null,
  parsed: Record<string, unknown> | null
): string | null {
  if (!rawInput) return null
  if (looksLikeDiffPayload(rawInput)) return unescapeInlineEscapes(rawInput)
  if (!parsed) return null

  const candidates = [
    parsed.patch,
    parsed.diff,
    parsed.unified_diff,
    parsed.unifiedDiff,
    parsed.command,
    parsed.input,
    parsed.arguments,
    parsed.payload,
  ]

  for (const candidate of candidates) {
    if (typeof candidate !== "string") continue
    if (looksLikeDiffPayload(candidate)) return unescapeInlineEscapes(candidate)
  }

  return null
}

function addPathIfValid(paths: Set<string>, value: unknown): void {
  if (typeof value !== "string") return
  const path = value.trim()
  if (!path) return
  paths.add(path)
}

function collectParsedPaths(
  parsed: Record<string, unknown> | null
): Set<string> {
  const paths = new Set<string>()
  if (!parsed) return paths

  addPathIfValid(
    paths,
    parsed.file_path ?? parsed.filePath ?? parsed.path ?? parsed.notebook_path
  )

  const changes = asObject(parsed.changes)
  if (changes) {
    for (const path of Object.keys(changes)) {
      addPathIfValid(paths, path)
    }
  }

  return paths
}

function parseApplyPatchStats(patch: string): {
  files: Set<string>
  additions: number
  deletions: number
} {
  const files = new Set<string>()
  let additions = 0
  let deletions = 0

  for (const line of patch.split("\n")) {
    if (line.startsWith("*** Add File: ")) {
      addPathIfValid(files, line.slice(14))
      continue
    }
    if (line.startsWith("*** Update File: ")) {
      addPathIfValid(files, line.slice(17))
      continue
    }
    if (line.startsWith("*** Delete File: ")) {
      addPathIfValid(files, line.slice(17))
      continue
    }
    if (line.startsWith("+++ ")) {
      const normalized = line.slice(4).replace(/^b\//, "").trim()
      if (normalized && normalized !== "/dev/null") {
        files.add(normalized)
      }
      continue
    }
    if (line.startsWith("+") && !line.startsWith("+++")) additions += 1
    if (line.startsWith("-") && !line.startsWith("---")) deletions += 1
  }

  return { files, additions, deletions }
}

function extractEditStats(parsed: Record<string, unknown>): LineChangeStats {
  const changes = asObject(parsed.changes)
  if (changes) {
    let additions = 0
    let deletions = 0

    for (const change of Object.values(changes)) {
      const record = asObject(change)
      if (!record) continue

      const unifiedDiff =
        (typeof record.unifiedDiff === "string" && record.unifiedDiff) ||
        (typeof record.unified_diff === "string" && record.unified_diff) ||
        null

      if (unifiedDiff) {
        const stats = countUnifiedDiffLineChanges(unifiedDiff)
        additions += stats.additions
        deletions += stats.deletions
        continue
      }

      const oldString =
        (typeof record.oldText === "string" && record.oldText) ||
        (typeof record.old_string === "string" && record.old_string) ||
        ""
      const newString =
        (typeof record.newText === "string" && record.newText) ||
        (typeof record.new_string === "string" && record.new_string) ||
        ""

      const estimated = estimateChangedLineStats(oldString, newString)
      additions += estimated.additions
      deletions += estimated.deletions
    }

    return { additions, deletions }
  }

  const oldString =
    (typeof parsed.old_string === "string" && parsed.old_string) ||
    (typeof parsed.oldText === "string" && parsed.oldText) ||
    ""
  const newString =
    (typeof parsed.new_string === "string" && parsed.new_string) ||
    (typeof parsed.newText === "string" && parsed.newText) ||
    ""

  return estimateChangedLineStats(oldString, newString)
}

function extractWriteStats(parsed: Record<string, unknown>): LineChangeStats {
  const content =
    (typeof parsed.content === "string" && parsed.content) ||
    (typeof parsed.new_source === "string" && parsed.new_source) ||
    ""

  const additions = content.length === 0 ? 0 : content.split("\n").length
  return { additions, deletions: 0 }
}

interface CallEditContribution {
  files: string[]
  additions: number
  deletions: number
}

// Parsing a tool call's input (JSON.parse + diff line counting) is the
// expensive part of the live edit stats, and it would re-run on every
// streaming token. The transcript keeps an unchanged item's object across
// deltas (only the item that changed is replaced), so each call's
// contribution is cached on the item: only the call being updated re-parses,
// and the WeakMap lets dropped items be collected.
const callEditContributionCache = new WeakMap<
  Item,
  CallEditContribution | null
>()

/** What one edit or write call changed: its structured changes when it
 *  carries them, else what its input says. */
function computeCallEditContribution(
  call: ToolCall
): CallEditContribution | null {
  if (call.canonical !== "edit" && call.canonical !== "write") return null

  if (call.changes && call.changes.length > 0) {
    const files = describeEditFiles("edit", null, null, call.changes)
    let additions = 0
    let deletions = 0
    for (const file of files) {
      additions += file.additions ?? 0
      deletions += file.deletions ?? 0
    }
    return { files: files.map((file) => file.path), additions, deletions }
  }

  const rawInput = toolInputText(call)
  const files = new Set<string>()
  let additions = 0
  let deletions = 0

  const parsed = parseInputObject(rawInput)
  for (const path of collectParsedPaths(parsed)) files.add(path)

  const patch =
    toolRenderName(call) === "apply_patch"
      ? extractPatchText(rawInput, parsed)
      : null
  if (patch) {
    const stats = parseApplyPatchStats(patch)
    for (const path of stats.files) files.add(path)
    additions += stats.additions
    deletions += stats.deletions
  } else if (parsed) {
    const stats =
      call.canonical === "write"
        ? extractWriteStats(parsed)
        : extractEditStats(parsed)
    additions += stats.additions
    deletions += stats.deletions
  }

  return { files: [...files], additions, deletions }
}

function callEditContribution(item: Item): CallEditContribution | null {
  if (item.type !== "tool_call") return null
  const cached = callEditContributionCache.get(item)
  if (cached !== undefined) return cached
  const contribution = computeCallEditContribution(item)
  callEditContributionCache.set(item, contribution)
  return contribution
}

/** The files a running turn's edit and write calls changed, and by how many
 *  lines. */
export function extractLiveEditStats(items: readonly Item[]): LiveEditStats {
  const files = new Set<string>()
  let additions = 0
  let deletions = 0

  for (const item of items) {
    const contribution = callEditContribution(item)
    if (!contribution) continue
    for (const path of contribution.files) files.add(path)
    additions += contribution.additions
    deletions += contribution.deletions
  }

  return { files: files.size, additions, deletions }
}

/** When the turn started, as its items say: the earliest timestamp among
 *  them; `null` when none carries one. */
function turnStartedAt(items: readonly Item[]): number | null {
  let first: number | null = null
  for (const item of items) {
    if (!item.at) continue
    const at = Date.parse(item.at)
    if (Number.isNaN(at)) continue
    if (first === null || at < first) first = at
  }
  return first
}

/**
 * The running turn's own prose as the token-speed sampler reads it: its text
 * and reasoning, root agent only (a sub-agent's output belongs to its card).
 */
export function speedSampleOf(turn: TimelineTurnView): SpeedSample {
  const texts: string[] = []
  for (const item of turn.items) {
    if (item.parent_id) continue
    if (item.type === "assistant_text" || item.type === "reasoning") {
      texts.push(item.text)
    }
  }
  return { id: turn.key, texts }
}

/**
 * The live activity row above the composer: the running turn's figures — how
 * long the turn has run, the files it has changed and how fast it is writing —
 * then whatever `trailing` adds (the "N running" chip), which can outlast the
 * turn. That the agent is at work, and at what — thinking, running a step,
 * writing — the transcript's own timeline says ("Working" on the reply's
 * header, a shimmer on the step, a turning ring at the foot of its rail), so
 * this row carries neither a word for it nor a pulsing mark.
 *
 * Narrow, the row sheds the edit figures first, then the speed; the time and
 * the trailing chip stay.
 */
export function LiveTurnStats({
  turn,
  trailing,
  paused = false,
}: LiveTurnStatsProps) {
  return (
    <div className="@container/turnstats shrink-0">
      <div className="flex min-h-8 flex-wrap items-center justify-center gap-x-3 gap-y-1 px-4 py-1 text-xs leading-none text-muted-foreground">
        {/* Keyed by its turn: a turn that starts while the last one's figures
            are still on screen gets figures of its own, its clock from zero. */}
        {turn && <LiveTurnFigures key={turn.key} turn={turn} paused={paused} />}
        {turn && trailing ? (
          <span className="text-border leading-none">|</span>
        ) : null}
        {trailing}
      </div>
    </div>
  )
}

function LiveTurnFigures({
  turn,
  paused,
}: {
  turn: TimelineTurnView
  paused: boolean
}) {
  const locale = useLocale()
  const t = useTranslations("Folder.chat.liveTurnStats")
  // The clock starts where the turn did, or — a turn whose items carry no
  // time — where this row first saw it. Fixed for the row's life (it is
  // keyed by the turn).
  const [startedAt] = useState(() => turnStartedAt(turn.items) ?? Date.now())
  const [elapsedSeconds, setElapsedSeconds] = useState(() =>
    Math.max(0, Math.floor((Date.now() - startedAt) / 1_000))
  )
  const editStats = useMemo(() => extractLiveEditStats(turn.items), [turn])
  const speedSample = useMemo(() => speedSampleOf(turn), [turn])
  const tps = useTokenOutputSpeed(speedSample, paused)
  const compactNumberFormatter = useMemo(
    () =>
      new Intl.NumberFormat(locale, {
        notation: "compact",
        maximumFractionDigits: 1,
      }),
    [locale]
  )

  useEffect(() => {
    if (paused) return
    const tick = () => {
      setElapsedSeconds(
        Math.max(0, Math.floor((Date.now() - startedAt) / 1_000))
      )
    }
    const resumeTimer = setTimeout(tick, 0)
    const timer = setInterval(tick, 1_000)
    return () => {
      clearTimeout(resumeTimer)
      clearInterval(timer)
    }
  }, [startedAt, paused])

  const elapsedLabel = formatElapsedLabel(elapsedSeconds * 1_000, t)

  return (
    <>
      <span className="inline-flex items-center gap-1 leading-none">
        <Timer className="h-3 w-3 shrink-0" />
        {elapsedLabel}
      </span>
      {editStats.files > 0 && (
        <>
          <span className="hidden text-border leading-none @[24rem]/turnstats:inline">
            |
          </span>
          <span className="hidden items-center gap-1 leading-none @[24rem]/turnstats:inline-flex">
            <FilePenLine className="h-3 w-3 shrink-0" />
            {editStats.files}F +
            {formatCompactInt(editStats.additions, compactNumberFormatter)}/-
            {formatCompactInt(editStats.deletions, compactNumberFormatter)}
          </span>
        </>
      )}
      {tps != null && (
        <>
          <span className="hidden text-border leading-none @[30rem]/turnstats:inline">
            |
          </span>
          {/* `tabular-nums` so the digits stop shimmering as the rate moves. */}
          <span
            className="hidden items-center gap-1 leading-none tabular-nums @[30rem]/turnstats:inline-flex"
            title={t("outputSpeedTooltip")}
          >
            {/* Name hangs off the icon, matching `ComposerContextUsage` —
                  `aria-label` on the bare wrapper span carries no role and
                  isn't reliably exposed. */}
            <Plane
              aria-label={t("outputSpeedAria")}
              className="h-3 w-3 shrink-0"
            />
            {tps.toFixed(1)} tok/s
          </span>
        </>
      )}
    </>
  )
}
