"use client"

import { acpUpdateHermesConfig } from "@/lib/api"

import { hermesConfigOf, hermesProvider, withHermesConfig } from "../hermes"
import { useAgentPage } from "../use-agents"
import { OwnModel } from "./own-models"

export function HermesDefaults() {
  const { agent, save, write } = useAgentPage()
  return (
    <OwnModel
      value={hermesConfigOf(agent.config_json).model}
      onChange={(model) =>
        void save(
          write(
            agent.agent_type,
            (now) => {
              const config = hermesConfigOf(now.config_json)
              const provider = hermesProvider(config.provider)
              return acpUpdateHermesConfig({
                provider: config.provider,
                model,
                baseUrl: provider?.needsBaseUrl ? config.baseUrl : null,
              })
            },
            (now) => ({
              config_json: withHermesConfig(now.config_json, { model }),
            })
          )
        )
      }
    />
  )
}
