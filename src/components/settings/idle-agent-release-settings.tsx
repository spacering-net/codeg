"use client"

/**
 * How long an open-but-inactive tab keeps its agent process alive.
 *
 * codeg's keepalive touches every held-open tab every 30 s, which also means
 * the backend idle sweep (`CODEG_ACP_IDLE_TIMEOUT_SECS`, default 180 s) can
 * never reap an agent whose conversation is still in a tab — even a tab the
 * user opened days ago and never came back to. Each such tab holds a whole
 * agent CLI plus its MCP servers.
 *
 * This setting bounds that: a tab that has not been the active tab for N
 * minutes stops being touched, the sweep reclaims its agent, and the tab
 * re-attaches on the next click or message. The default is 30 minutes: long
 * enough that a tab being worked in is never released, short enough that tabs
 * the user forgot about stop costing an agent CLI each. `Off` restores the
 * historical behaviour (every open tab stays warm) for anyone who wants it.
 *
 * Stored in `localStorage` rather than through the backend: the value only
 * steers this client's keepalive timer, so there is nothing for a server to
 * enforce and a remote workspace window configures its own client.
 */

import { useCallback, useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import { MoonStar } from "lucide-react"

import { SettingsSection } from "@/components/shared/settings-section"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { CONNECTION_IDLE_RELEASE_OPTIONS } from "@/lib/constants"
import {
  IDLE_RELEASE_CHANGED_EVENT,
  readIdleReleaseMinutes,
  writeIdleReleaseMinutes,
} from "@/lib/idle-release"

const MINUTE_LABEL_KEYS = {
  0: "optionOff",
  10: "option10",
  30: "option30",
  60: "option60",
  120: "option120",
} as const

export function IdleAgentReleaseSettingsSection() {
  const t = useTranslations("IdleAgentReleaseSettings")
  const [minutes, setMinutes] = useState<number | null>(null)

  // Read after mount: `localStorage` does not exist during the static export's
  // server pass, and rendering a guessed value would flash the wrong selection.
  useEffect(() => {
    const sync = () => setMinutes(readIdleReleaseMinutes())
    sync()
    window.addEventListener("storage", sync)
    window.addEventListener(IDLE_RELEASE_CHANGED_EVENT, sync)
    return () => {
      window.removeEventListener("storage", sync)
      window.removeEventListener(IDLE_RELEASE_CHANGED_EVENT, sync)
    }
  }, [])

  const onChange = useCallback((next: string) => {
    const value = Number.parseInt(next, 10)
    setMinutes(Number.isFinite(value) ? value : 0)
    writeIdleReleaseMinutes(value)
  }, [])

  if (minutes === null) return null

  return (
    <SettingsSection
      icon={MoonStar}
      title={t("title")}
      description={t("description")}
      htmlFor="idle-agent-release"
      control={
        <Select value={String(minutes)} onValueChange={onChange}>
          <SelectTrigger
            id="idle-agent-release"
            size="sm"
            className="w-52 bg-background text-xs"
          >
            <SelectValue />
          </SelectTrigger>
          <SelectContent align="end">
            {CONNECTION_IDLE_RELEASE_OPTIONS.map((option) => (
              <SelectItem key={option} value={String(option)}>
                {t(MINUTE_LABEL_KEYS[option])}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      }
    />
  )
}
