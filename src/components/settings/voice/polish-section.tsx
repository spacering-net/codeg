"use client"

import { useState } from "react"
import { Sparkles } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  instanceOf,
  useAgentInstanceChoices,
} from "@/components/agents/instance-picker"
import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import { SettingsSection } from "@/components/shared/settings-section"
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { Button } from "@/components/ui/button"
import { Switch } from "@/components/ui/switch"
import { Textarea } from "@/components/ui/textarea"
import { MODEL_CONFIG_OPTION_ID } from "@/lib/model-config-groups"
import type { AssistantAgentConfig } from "@/lib/types"
import type { VoicePolishSettings, VoiceSettings } from "@/lib/voice/types"

import { PolishAgentDialog } from "./polish-agent-dialog"
import {
  useSaveVoiceChange,
  useTextDraft,
  useVoiceProblemText,
} from "./use-voice-settings"

/** The model's name as it was picked; an agent may have none to pick. */
function modelLabel(agent: AssistantAgentConfig): string | null {
  return (
    agent.label_snapshot.options.find((o) => o.id === MODEL_CONFIG_OPTION_ID)
      ?.value_label ?? null
  )
}

/** What the user agrees to: this agent, on this account. */
function consentOf(agent: AssistantAgentConfig): string {
  return instanceOf(agent.agent_type, agent.agent_instance)
}

/** The agent's name, and which account of it when that is an added one. */
function useAgentName(agent: AssistantAgentConfig | null): string {
  const { options, selected } = useAgentInstanceChoices(
    agent?.agent_type ?? null,
    agent?.agent_instance
  )
  if (agent === null) return ""
  const account = options.find((choice) => choice.id === selected)
  return [
    agent.label_snapshot.agent,
    account && !account.isDefault ? account.name : null,
  ]
    .filter(Boolean)
    .join(" · ")
}

export function PolishSection({ settings }: { settings: VoiceSettings }) {
  const t = useTranslations("VoiceSettings.polish")
  const ta = useTranslations("AcpAgentSettings.multiAgent.assistants")
  const save = useSaveVoiceChange()
  const { problemText } = useVoiceProblemText()
  const { polish } = settings
  const { agent } = polish

  const [picking, setPicking] = useState(false)
  /** The agent the user is being asked to send their words through. */
  const [asking, setAsking] = useState<AssistantAgentConfig | null>(null)
  const agentName = useAgentName(agent)
  const askingName = useAgentName(asking)

  const change = (patch: Partial<VoicePolishSettings>) =>
    save((s) => ({ ...s, polish: { ...s.polish, ...patch } }))
  const agreedTo = (config: AssistantAgentConfig) =>
    polish.consentedAgent === consentOf(config)

  const setEnabled = (enabled: boolean) => {
    if (enabled && agent && !agreedTo(agent)) setAsking(agent)
    else void change({ enabled })
  }

  const pick = (config: AssistantAgentConfig) => {
    setPicking(false)
    // While it is off nothing is sent: turning it on asks. While it is on,
    // another agent takes over only once it was agreed to.
    if (polish.enabled && !agreedTo(config)) setAsking(config)
    else void change({ agent: config })
  }

  const instructions = useTextDraft({
    saved: polish.instructions,
    save: (text) => change({ instructions: text.trim() }),
  })

  const model = agent ? modelLabel(agent) : null
  return (
    <SettingsSection
      icon={Sparkles}
      title={t("title")}
      description={t("description")}
    >
      <SettingCard>
        <SettingRow
          title={t("enabled")}
          description={agent ? null : problemText("polish_not_configured")}
          htmlFor="voice-polish"
          control={
            <Switch
              id="voice-polish"
              checked={polish.enabled && agent !== null && agreedTo(agent)}
              disabled={agent === null}
              onCheckedChange={setEnabled}
            />
          }
        />
        <SettingRow
          title={t("agent")}
          description={t("agentHint")}
          control={
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="max-w-64 bg-background"
              aria-label={t("agent")}
              onClick={() => setPicking(true)}
            >
              <span className="truncate">
                {agent
                  ? [agentName, model].filter(Boolean).join(" · ")
                  : ta("agentPlaceholder")}
              </span>
            </Button>
          }
        />
        <SettingRow title={t("instructions")} htmlFor="voice-polish-extra">
          <Textarea
            id="voice-polish-extra"
            dir="auto"
            value={instructions.value}
            onChange={(event) => instructions.onChange(event.target.value)}
            onBlur={instructions.onBlur}
            placeholder={t("instructionsPlaceholder")}
            className="field-scrollbar max-h-48 min-h-16 bg-background text-sm"
          />
        </SettingRow>
      </SettingCard>

      {picking ? (
        <PolishAgentDialog
          saved={agent}
          onPick={pick}
          onClose={() => setPicking(false)}
        />
      ) : null}

      <AlertDialog
        open={asking !== null}
        onOpenChange={(open) => {
          if (!open) setAsking(null)
        }}
      >
        {asking ? (
          <AlertDialogContent>
            <AlertDialogHeader>
              <AlertDialogTitle>
                {t("consentTitle", { agent: askingName })}
              </AlertDialogTitle>
              <AlertDialogDescription>
                {t("consentDescription", {
                  agent: askingName,
                  model: modelLabel(asking) ?? t("consentDefaultModel"),
                })}
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel>{t("consentCancel")}</AlertDialogCancel>
              <AlertDialogAction
                onClick={() =>
                  void change({
                    enabled: true,
                    agent: asking,
                    consentedAgent: consentOf(asking),
                  })
                }
              >
                {t("consentAccept")}
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        ) : null}
      </AlertDialog>
    </SettingsSection>
  )
}
