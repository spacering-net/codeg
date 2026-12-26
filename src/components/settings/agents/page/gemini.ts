// Gemini CLI's variables: its model, and the ways into Vertex AI.

import type { AcpAgentInfo } from "@/lib/types"

import {
  asObjectRecord,
  findVariable,
  parseConfigJsonText,
  variablesOf,
} from "./config-json"
import type { SettingsFileChange } from "./use-settings-file"

const MODEL = "GEMINI_MODEL"
const GOOGLE_API_KEY = "GOOGLE_API_KEY"
const CLOUD_PROJECT = "GOOGLE_CLOUD_PROJECT"
const LEGACY_CLOUD_PROJECT = "GOOGLE_CLOUD_PROJECT_ID"
const CLOUD_LOCATION = "GOOGLE_CLOUD_LOCATION"
const CREDENTIALS = "GOOGLE_APPLICATION_CREDENTIALS"

// With any of these set Gemini CLI goes there instead of to Vertex AI.
const OTHER_WAYS = [
  "GOOGLE_GEMINI_BASE_URL",
  "GEMINI_BASE_URL",
  "GEMINI_API_KEY",
  "GOOGLE_GEMINI_API_KEY",
]

/** What `security.auth.selectedType` of its settings.json says for Vertex AI.
 *  The variables alone don't make Gemini CLI use it. */
const VERTEX_AUTH = "vertex-ai"

type Stored = Pick<AcpAgentInfo, "env" | "config_json">

export function geminiModelOf(agent: Stored): string {
  return findVariable(variablesOf(agent), MODEL, "MODEL")
}

export function geminiModelChange(
  agent: Stored,
  model: string
): SettingsFileChange {
  const { config } = parseConfigJsonText(agent.config_json ?? "")
  const change: SettingsFileChange = { env: { [MODEL]: model.trim() || null } }
  // The file's own model would win over the variable.
  const held = ["model", "model_name"].filter((key) => key in config)
  if (held.length > 0) {
    change.config = Object.fromEntries(held.map((key) => [key, null]))
  }
  return change
}

export const GEMINI_VERTEX_MODES = [
  "vertex_adc",
  "vertex_service_account",
  "vertex_api_key",
] as const
export type GeminiVertexMode = (typeof GEMINI_VERTEX_MODES)[number]

export interface GeminiVertex {
  mode: GeminiVertexMode
  project: string
  location: string
  /** The service account's file. */
  credentials: string
  apiKey: string
}

export function geminiVertexOf(agent: Stored): GeminiVertex {
  const env = variablesOf(agent)
  const credentials = findVariable(env, CREDENTIALS)
  const apiKey = findVariable(env, GOOGLE_API_KEY)
  return {
    mode: apiKey
      ? "vertex_api_key"
      : credentials
        ? "vertex_service_account"
        : "vertex_adc",
    project: findVariable(env, CLOUD_PROJECT, LEGACY_CLOUD_PROJECT),
    location: findVariable(env, CLOUD_LOCATION),
    credentials,
    apiKey,
  }
}

/** The way in that is chosen in settings.json. */
function selectedAuth(agent: Stored): unknown {
  const { config } = parseConfigJsonText(agent.config_json ?? "")
  const auth = asObjectRecord(asObjectRecord(config.security)?.auth)
  return auth?.selectedType
}

export function geminiVertexConfigured(agent: Stored): boolean {
  const { project, credentials, apiKey } = geminiVertexOf(agent)
  return (
    selectedAuth(agent) === VERTEX_AUTH ||
    Boolean(project || credentials || apiKey)
  )
}

/** Points Gemini CLI at Vertex AI: only what the way needs is kept, since what
 *  is left of another one would be used instead. `null` takes Vertex AI out
 *  and leaves the others alone, a sign-in chosen since too. */
export function geminiVertexChange(
  agent: Stored,
  form: GeminiVertex | null
): SettingsFileChange {
  const kept = (value: string | undefined, by?: GeminiVertexMode) =>
    by === undefined || form?.mode === by ? value?.trim() || null : null
  const env = {
    ...(form ? Object.fromEntries(OTHER_WAYS.map((key) => [key, null])) : {}),
    [LEGACY_CLOUD_PROJECT]: null,
    [CLOUD_PROJECT]: kept(form?.project),
    [CLOUD_LOCATION]: kept(form?.location),
    [CREDENTIALS]: kept(form?.credentials, "vertex_service_account"),
    [GOOGLE_API_KEY]: kept(form?.apiKey, "vertex_api_key"),
  }
  if (!form && selectedAuth(agent) !== VERTEX_AUTH) return { env }
  const selectedType = form ? VERTEX_AUTH : null
  return { env, config: { security: { auth: { selectedType } } } }
}
