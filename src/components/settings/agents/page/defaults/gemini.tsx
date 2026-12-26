"use client"

import { geminiModelChange, geminiModelOf } from "../gemini"
import { useAgentPage } from "../use-agents"
import { useSettingsFile } from "../use-settings-file"
import { OwnModel } from "./own-models"

export function GeminiDefaults() {
  const { agent, save } = useAgentPage()
  const change = useSettingsFile()
  return (
    <OwnModel
      value={geminiModelOf(agent)}
      onChange={(model) =>
        void save(change((now) => geminiModelChange(now, model)))
      }
    />
  )
}
