"use client"

import {
  DeepSeekModelListEditor,
  deepseekReadsHarnessCatalog,
  deepseekReadsProviderRoutes,
} from "@/components/settings/deepseek-model-list-editor"
import { DeepSeekProviderRoutesEditor } from "@/components/settings/deepseek-provider-routes-editor"

import { findVariable } from "../config-json"
import { ownKey } from "../own-key"
import { useAgentPage } from "../use-agents"
import { OwnModel } from "./own-models"

/** What a DeepSeek session starts on. */
const MODEL = "DEEPSEEK_ACP_MODEL"

/** The default endpoint of deepseek-acp 0.9.0 and earlier, which spoke OpenAI
 *  Chat Completions and listed its models the OpenAI way. */
const LEGACY_BASE_URL = "https://api.deepseek.com"

export function DeepSeekDefaults() {
  const { agent, save, writeEnv } = useAgentPage()
  const version = agent.installed_version ?? agent.registry_version
  const model = findVariable(agent.env, MODEL)
  const readsRoutes = deepseekReadsProviderRoutes(version)
  // Releases that read the routes speak Anthropic Messages, and may have
  // another endpoint in the document: which one their models come from can't be
  // told from the variables.
  const endpoint = readsRoutes
    ? undefined
    : {
        baseUrl:
          findVariable(agent.env, "DEEPSEEK_BASE_URL") || LEGACY_BASE_URL,
        ...ownKey(
          agent.agent_type,
          findVariable(agent.env, "DEEPSEEK_API_KEY")
        ),
      }

  return (
    <>
      <OwnModel
        value={model}
        onChange={(next) =>
          void save(writeEnv(agent.agent_type, { [MODEL]: next || null }))
        }
      />
      {deepseekReadsHarnessCatalog(version) ? (
        <DeepSeekModelListEditor
          key={version}
          version={version}
          launchModel={model}
          endpoint={endpoint}
        />
      ) : null}
      {readsRoutes ? <DeepSeekProviderRoutesEditor /> : null}
    </>
  )
}
