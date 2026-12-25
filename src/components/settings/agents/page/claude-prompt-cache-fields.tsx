"use client"

// Claude Code's one-hour prompt cache switches.

import { useTranslations } from "next-intl"
import { AgentPanelCard } from "@/components/settings/agent-panel-layout"
import { Switch } from "@/components/ui/switch"

import {
  CLAUDE_PROMPT_CACHE_TTL_KEY,
  CLAUDE_SUBAGENT_PROMPT_CACHE_TTL_KEY,
  type ClaudePromptCacheTtlKey,
  claudePromptCacheOneHourEnabled,
} from "./claude"
import { parseConfigJsonText } from "./config-json"

const CLAUDE_PROMPT_CACHE_SWITCHES = [
  { key: CLAUDE_PROMPT_CACHE_TTL_KEY, label: "claude.promptCacheMain" },
  {
    key: CLAUDE_SUBAGENT_PROMPT_CACHE_TTL_KEY,
    label: "claude.promptCacheSubagent",
  },
] as const

/** Claude Code's one-hour prompt cache switches. Each one reads its key off the
 *  native config text, so a hand edit of the JSON moves the switch with it;
 *  while the JSON doesn't parse they are locked rather than guessing. */
export function ClaudePromptCacheFields({
  configText,
  onChange,
}: {
  configText: string
  onChange: (key: ClaudePromptCacheTtlKey, enabled: boolean) => void
}) {
  const t = useTranslations("AcpAgentSettings")
  const invalid = parseConfigJsonText(configText).error !== null
  return (
    <AgentPanelCard
      title={t("claude.promptCacheMode")}
      description={t("claude.promptCacheHint")}
    >
      <div className="space-y-2">
        {CLAUDE_PROMPT_CACHE_SWITCHES.map(({ key, label }) => (
          <div key={key} className="flex items-center justify-between gap-3">
            <label
              htmlFor={`claude-prompt-cache-${key}`}
              className="text-xs text-muted-foreground"
            >
              {t(label)}
              <code className="ml-1.5 font-mono">{key}</code>
            </label>
            <Switch
              id={`claude-prompt-cache-${key}`}
              checked={claudePromptCacheOneHourEnabled(configText, key)}
              disabled={invalid}
              onCheckedChange={(checked) => onChange(key, checked)}
              aria-label={t(label)}
            />
          </div>
        ))}
      </div>
    </AgentPanelCard>
  )
}
