"use client"

import { useTranslations } from "next-intl"
import { FileText } from "lucide-react"
import { toast } from "sonner"

import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import { copyTextToClipboard } from "@/lib/utils"

import { FilePath } from "./file-path"
import { AgentTextField } from "./text-field"
import { useAgentPage } from "./use-agents"

/** The agent's standing instructions: the text of its own file. */
export function AgentInstructionsSection() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, writeConfig } = useAgentPage()
  const path = agent.system_instructions_file_path
  if (!path) return null
  return (
    <SettingCard>
      <SettingRow
        icon={FileText}
        title={t("systemInstructions.label")}
        description={t("systemInstructions.hint")}
      >
        <FilePath
          path={path}
          copyLabel={t("systemInstructions.copyPath")}
          onCopy={async () => {
            if (await copyTextToClipboard(path)) {
              toast.success(t("systemInstructions.pathCopied"))
            }
          }}
        />
        <AgentTextField
          // What is typed belongs to the file it was typed for.
          field={`instructions:${path}`}
          label={t("systemInstructions.label")}
          stored={agent.system_instructions_content ?? ""}
          write={(text) =>
            writeConfig(
              agent.agent_type,
              () => ({
                params: {
                  system_instructions_content: text,
                  system_instructions_file_path: path,
                },
                known: { system_instructions_content: text },
              }),
              false
            )
          }
          placeholder={t("systemInstructions.placeholder")}
          className="min-h-64 max-h-[60vh] leading-relaxed"
        />
      </SettingRow>
    </SettingCard>
  )
}
