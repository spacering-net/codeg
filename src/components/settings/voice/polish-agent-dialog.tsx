"use client"

import { useState } from "react"
import { Bot } from "lucide-react"
import { useTranslations } from "next-intl"

import { AgentInstanceRow } from "@/components/agents/instance-picker"
import { useAgentConfig } from "@/components/personal-agent/settings/use-agent-config"
import { AgentSelect } from "@/components/settings/agent-options-editor"
import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import type { AssistantAgentConfig } from "@/lib/types"
import { cn } from "@/lib/utils"

/**
 * Picks the agent that polishes, with every option of it — the flow of the
 * commit message settings. In a dialog rather than on the page: an agent has
 * to be started to be asked for its options, which merely opening Settings
 * should not do, and half a selection cannot be saved.
 *
 * Mounted while open.
 */
export function PolishAgentDialog({
  saved,
  onPick,
  onClose,
}: {
  saved: AssistantAgentConfig | null
  /** A complete selection, other than the saved one. */
  onPick: (agent: AssistantAgentConfig) => void
  onClose: () => void
}) {
  const t = useTranslations("VoiceSettings.polish")
  const ta = useTranslations("AcpAgentSettings.multiAgent.assistants")
  const { agents } = useAcpAgents()
  const editor = useAgentConfig({
    saved,
    disabled: false,
    missingText: (count) => ta("missingCount", { count }),
  })
  const [error, setError] = useState<string | null>(null)

  const submit = () => {
    const picked = editor.toSave()
    if (!picked.ok) {
      setError(picked.error)
      return
    }
    const { config } = picked
    if (config === null) {
      onClose()
      return
    }
    // The settings keep no account of their own accord, as an assistant's
    // save does: an edit of the options alone says which one it is.
    onPick({
      ...config,
      agent_instance: config.agent_instance ?? editor.instance,
    })
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
    >
      <DialogContent className="flex max-h-[85vh] flex-col gap-0 overflow-hidden p-0 sm:max-w-[36rem] [&_[data-slot=dialog-header]]:pr-16">
        <DialogHeader className="px-4 pt-6 pb-4 sm:px-6">
          <DialogTitle>{t("agent")}</DialogTitle>
          <DialogDescription>{t("agentHint")}</DialogDescription>
        </DialogHeader>
        <div
          className="relative min-h-0 flex-1 overflow-y-auto border-y border-border/60 px-4 py-4 sm:px-6"
          // What a refused save complained of is being seen to.
          onPointerDownCapture={() => setError(null)}
          onKeyDownCapture={() => setError(null)}
        >
          <SettingCard>
            <SettingRow
              icon={Bot}
              title={ta("agentLabel")}
              description={
                editor.agentType === null
                  ? ta("pickAgentFirst")
                  : ta("agentHint")
              }
              control={
                <AgentSelect
                  value={editor.agentType}
                  onChange={editor.pickAgent}
                  agents={agents.filter(
                    (a) => a.enabled || a.agent_type === editor.agentType
                  )}
                  fallbackLabel={editor.saved?.label_snapshot.agent}
                />
              }
            />
            <AgentInstanceRow
              kind={editor.agentType}
              value={editor.instance}
              onChange={editor.pickInstance}
            />
            {editor.options}
          </SettingCard>
        </div>
        <DialogFooter className="items-center gap-3 px-4 py-4 sm:justify-between sm:px-6">
          <p
            className={cn(
              "min-w-0 text-xs leading-5",
              error ? "text-destructive" : "text-muted-foreground"
            )}
            role={error ? "alert" : undefined}
          >
            {error ?? editor.missingHint}
          </p>
          <div className="flex shrink-0 gap-2">
            <Button type="button" variant="ghost" onClick={onClose}>
              {ta("cancel")}
            </Button>
            <Button type="button" onClick={submit}>
              {ta("save")}
            </Button>
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
