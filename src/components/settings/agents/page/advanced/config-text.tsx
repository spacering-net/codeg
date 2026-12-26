"use client"

import type { ReactNode } from "react"
import { useTranslations } from "next-intl"
import { FolderOpen } from "lucide-react"
import { toast } from "sonner"

import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import { Button } from "@/components/ui/button"
import { isLocalDesktop, revealItemInDir } from "@/lib/platform"
import { copyTextToClipboard } from "@/lib/utils"

import { FilePath } from "../file-path"
import { AgentTextField, type AgentTextFieldProps } from "../text-field"
import { useAgentPage } from "../use-agents"

/** One configuration file of the agent, edited as text. */
export function ConfigText({
  title,
  description,
  path,
  ...field
}: Omit<AgentTextFieldProps, "label"> & {
  title: string
  description?: ReactNode
  path?: string | null
}) {
  return (
    <SettingCard>
      <SettingRow title={title} description={description}>
        {path ? <ConfigPath path={path} /> : null}
        <AgentTextField label={title} {...field} />
      </SettingRow>
    </SettingCard>
  )
}

export function ConfigPath({ path }: { path: string }) {
  const t = useTranslations("AcpAgentSettings")
  return (
    <FilePath
      path={path}
      copyLabel={t("systemInstructions.copyPath")}
      onCopy={async () => {
        if (await copyTextToClipboard(path)) {
          toast.success(t("systemInstructions.pathCopied"))
        }
      }}
      actions={
        // The file is on the computer that runs Codeg.
        isLocalDesktop() ? (
          <Button
            type="button"
            variant="ghost"
            size="icon-xs"
            title={t("showInFolder")}
            aria-label={t("showInFolder")}
            onClick={() => void revealItemInDir(path)}
          >
            <FolderOpen className="size-3" aria-hidden="true" />
          </Button>
        ) : null
      }
    />
  )
}

/** Where the agent keeps settings that aren't edited here. */
export function ConfigFileRow({ hint }: { hint?: string }) {
  const t = useTranslations("AcpAgentSettings")
  const { agent } = useAgentPage()
  if (!agent.config_file_path) return null
  return (
    <SettingCard>
      <SettingRow title={t("configFile")} description={hint}>
        <ConfigPath path={agent.config_file_path} />
      </SettingRow>
    </SettingCard>
  )
}
