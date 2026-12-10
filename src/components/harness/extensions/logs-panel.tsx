"use client"

/**
 * An extension's logs, as the detail's Logs tab shows them: all / warnings /
 * errors (filtered here), follow (`extensions_logs` with `waitMs` in a loop,
 * stopped when the tab closes), copy. Restarting is the status strip's.
 */

import { useEffect, useMemo, useRef, useState } from "react"
import { Copy } from "lucide-react"
import { useTranslations } from "next-intl"
import { ToggleGroup } from "radix-ui"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { Switch } from "@/components/ui/switch"
import {
  HARNESS_SEGMENT_CLASS,
  HARNESS_SEGMENTS_CLASS,
} from "@/components/harness/harness-styles"
import { FailureNote } from "@/components/harness/skills/skill-bits"
import { getExtensionLogs, MAX_LOG_WAIT_MS } from "@/lib/extensions/api"
import type {
  ExtensionLogLine,
  InstanceId,
  LogsResponse,
  RuntimeState,
} from "@/lib/extensions/types.gen"
import { copyTextToClipboard, cn } from "@/lib/utils"
import { useExtensionLabels } from "./extension-parts"
import { extMessageOf } from "./extensions-state"

export interface ExtensionLogsPanelProps {
  instance: InstanceId
}

type LogFilter = "all" | "warnings" | "errors"

/** The backend keeps 500 lines; this keeps a little more history. */
const MAX_SHOWN_LINES = 1000
/** A waiting read that came back empty at once is not asked again sooner
 *  than this, so a backend that cannot wait does not get a busy loop. */
const EMPTY_READ_PAUSE_MS = 1000
/** While following, a failed read (the backend restarting, a dropped
 *  connection) is tried again after this long. */
const FAILED_READ_RETRY_MS = 3000

function shows(filter: LogFilter, line: ExtensionLogLine): boolean {
  if (filter === "errors") return line.level === "error"
  if (filter === "warnings") {
    return line.level === "warn" || line.level === "error"
  }
  return true
}

const pad = (value: number, size = 2) => String(value).padStart(size, "0")

/** `14:02:11.204`, in local time. */
function clock(at: number): string {
  const date = new Date(at)
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(
    date.getSeconds()
  )}.${pad(date.getMilliseconds(), 3)}`
}

/** How one line reads, on screen and when copied. */
function lineText(line: ExtensionLogLine): string {
  const level = line.source === "stderr" ? "stderr" : line.level
  return `${clock(line.at)} ${level} ${line.message}`
}

const LEVEL_CLASS: Record<string, string> = {
  error: "text-tone-danger",
  warn: "text-tone-warning",
}

export function ExtensionLogsPanel({ instance }: ExtensionLogsPanelProps) {
  const t = useTranslations("extensions.U1")
  const labels = useExtensionLabels()

  const [lines, setLines] = useState<ExtensionLogLine[]>([])
  const [gap, setGap] = useState(false)
  const [runtime, setRuntime] = useState<RuntimeState | null>(null)
  const [follow, setFollow] = useState(true)
  const [filter, setFilter] = useState<LogFilter>("all")
  const [error, setError] = useState<string | null>(null)
  // Where the next read starts (`next` of the last answer).
  const nextRef = useRef(0)

  // Read what is there, then — while following — wait for more, one read
  // after another, until the tab closes or following stops. A closed tab
  // (or following turned off) cancels the read in flight: in a browser a
  // waiting read holds one of the few connections to the host for up to
  // half a minute, and a few left behind stall every other call.
  useEffect(() => {
    let stopped = false
    let pause: number | null = null
    const cancel = new AbortController()
    const sleep = (ms: number) =>
      new Promise<void>((resolve) => {
        pause = window.setTimeout(() => {
          pause = null
          resolve()
        }, ms)
      })
    const run = async () => {
      let waiting = false
      while (!stopped) {
        let answer: LogsResponse
        try {
          answer = await getExtensionLogs(
            instance,
            nextRef.current,
            waiting ? MAX_LOG_WAIT_MS : null,
            cancel.signal
          )
        } catch (failure) {
          if (stopped) return
          setError(extMessageOf(failure))
          // Shown either way; while following, tried again after a pause.
          if (!follow) return
          await sleep(FAILED_READ_RETRY_MS)
          continue
        }
        if (stopped) return
        nextRef.current = answer.next
        const fresh = answer.lines
        if (fresh.length > 0) {
          setLines((prev) => prev.concat(fresh).slice(-MAX_SHOWN_LINES))
        }
        if (answer.gap) setGap(true)
        setRuntime(answer.runtime)
        setError(null)
        if (!follow) return
        if (waiting && fresh.length === 0) await sleep(EMPTY_READ_PAUSE_MS)
        waiting = true
      }
    }
    void run()
    return () => {
      stopped = true
      cancel.abort()
      if (pause !== null) window.clearTimeout(pause)
    }
  }, [instance, follow])

  const shown = useMemo(
    () => lines.filter((line) => shows(filter, line)),
    [lines, filter]
  )

  const copy = async () => {
    const ok = await copyTextToClipboard(shown.map(lineText).join("\n"))
    if (ok) toast.success(t("logs.copied"))
    else toast.error(t("logs.copyFailed"))
  }

  const pid =
    runtime?.kind === "running" && runtime.pid != null ? runtime.pid : null

  const runtimeText = runtime
    ? pid !== null
      ? t("logs.runtimeWithPid", { runtime: labels.runtime(runtime), pid })
      : labels.runtime(runtime)
    : null

  return (
    <div className="min-w-0 overflow-hidden rounded-xl border bg-card">
      <div className="flex min-w-0 flex-wrap items-center gap-2 border-b px-4 py-3">
        <ToggleGroup.Root
          type="single"
          value={filter}
          aria-label={t("logs.filter")}
          onValueChange={(value) => {
            if (value === "all" || value === "warnings" || value === "errors")
              setFilter(value)
          }}
          className={HARNESS_SEGMENTS_CLASS}
        >
          <ToggleGroup.Item value="all" className={HARNESS_SEGMENT_CLASS}>
            {t("logs.all")}
          </ToggleGroup.Item>
          <ToggleGroup.Item value="warnings" className={HARNESS_SEGMENT_CLASS}>
            {t("logs.warnings")}
          </ToggleGroup.Item>
          <ToggleGroup.Item value="errors" className={HARNESS_SEGMENT_CLASS}>
            {t("logs.errors")}
          </ToggleGroup.Item>
        </ToggleGroup.Root>
        {runtimeText && (
          <span className="min-w-0 truncate text-xs text-muted-foreground">
            {runtimeText}
          </span>
        )}
        <label className="ms-auto inline-flex items-center gap-2 text-sm">
          <Switch
            checked={follow}
            aria-label={t("logs.follow")}
            onCheckedChange={setFollow}
          />
          {t("logs.follow")}
        </label>
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={shown.length === 0}
          onClick={() => void copy()}
        >
          <Copy aria-hidden="true" />
          {t("logs.copy")}
        </Button>
      </div>

      {(gap || error) && (
        <div className="space-y-2 border-b px-4 py-3">
          {gap && (
            <p role="status" className="text-xs text-tone-warning">
              {t("logs.gap")}
            </p>
          )}
          {error && (
            <FailureNote>
              <p className="font-medium">{t("logs.failed")}</p>
              <p>{error}</p>
            </FailureNote>
          )}
        </div>
      )}

      <div
        role="log"
        aria-label={t("logs.label")}
        className="h-96 overflow-auto bg-muted/30 px-4 py-3 font-mono text-xs"
      >
        {shown.length === 0 ? (
          <p className="text-muted-foreground">{t("logs.empty")}</p>
        ) : (
          <ol className="space-y-0.5">
            {shown.map((line) => (
              <li
                key={line.seq}
                className={cn(
                  "break-words whitespace-pre-wrap",
                  LEVEL_CLASS[line.level],
                  line.source === "stderr" && "text-tone-danger/80"
                )}
              >
                {lineText(line)}
              </li>
            ))}
          </ol>
        )}
      </div>
      <p className="border-t px-4 py-2.5 text-xs text-muted-foreground">
        {t("logs.retention")}
      </p>
    </div>
  )
}
