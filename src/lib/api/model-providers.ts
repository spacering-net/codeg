// Calls for `commands::model_provider`: the services an API key was entered
// for, shared by every agent that can talk to them. New calls go here, not in
// `@/lib/api`. No answer holds a key but `revealModelProviderKey`'s.
import type { AgentInstanceId, Billing } from "@/lib/agent-contract"
import { getTransport } from "@/lib/transport"
import type {
  AgentType,
  ModelProviderInfo,
  ProviderEndpoint,
  ProviderModelEntry,
  UpdateModelProviderResult,
} from "@/lib/types"

export function listModelProviders(): Promise<ModelProviderInfo[]> {
  return getTransport().call("list_model_providers")
}

export interface ModelProviderInput {
  name: string
  /** Empty with `noKey`. */
  apiKey: string
  endpoints: ProviderEndpoint[]
  models?: ProviderModelEntry[]
  presetId?: string | null
  /** Absent or `null`: as the preset says. */
  billing?: Billing | null
  /** The service takes no key. */
  noKey?: boolean
}

export function createModelProvider(
  input: ModelProviderInput
): Promise<ModelProviderInfo> {
  return getTransport().call("create_model_provider", {
    input: {
      name: input.name,
      apiKey: input.apiKey,
      endpoints: input.endpoints,
      models: input.models ?? [],
      presetId: input.presetId ?? null,
      billing: input.billing ?? null,
      noKey: input.noKey ?? false,
    },
  })
}

/** An edit; an absent field is left as it is. */
export interface ModelProviderPatch {
  id: number
  name?: string
  /** A new key, sent with the `endpoints` it is for. Absent keeps the stored
   *  one. */
  apiKey?: string
  endpoints?: ProviderEndpoint[]
  models?: ProviderModelEntry[]
  /** `""` clears it. */
  presetId?: string
  /** `null`: as the preset says. */
  billing?: Billing | null
  noKey?: boolean
}

/** Its sources use what changed from their next message on. */
export function updateModelProvider(
  input: ModelProviderPatch
): Promise<UpdateModelProviderResult> {
  return getTransport().call("update_model_provider", { input })
}

/** What deleting a provider touches. */
export interface ProviderDeleteImpact {
  /** The sources that go with it. */
  sources: { instance: AgentInstanceId; name: string }[]
  /** Conversations on them; they stay readable. */
  conversations: number
  /** What is fixed to one of them, by name; it goes by the rules again. */
  fixed?: string[]
  /** The agents that have no other source. */
  last?: AgentType[]
  /** Cloud speech recognition uses its key. */
  speech: boolean
}

export function getProviderDeleteImpact(
  id: number
): Promise<ProviderDeleteImpact> {
  return getTransport().call("model_provider_delete_impact", { id })
}

/** Deletes it and the sources that run on it. */
export function deleteModelProvider(id: number): Promise<void> {
  return getTransport().call("delete_model_provider", { id })
}

/** The stored key, for the user who asked to see it. */
export function revealModelProviderKey(id: number): Promise<string> {
  return getTransport().call("model_provider_reveal_key", { id })
}

export interface ModelProviderTest {
  /** A saved provider whose stored key is used while `apiKey` is absent. */
  id?: number
  endpoint: ProviderEndpoint
  apiKey?: string
}

export interface ModelProviderTestResult {
  ok: boolean
  /** Why it did not work: a `ProviderModels.errors` text with its `params`,
   *  or `message` in English. */
  code?: string | null
  params?: Record<string, string>
  message?: string | null
}

/** Asks the endpoint for its models: never a call that costs anything. */
export function testModelProvider(
  test: ModelProviderTest
): Promise<ModelProviderTestResult> {
  return getTransport().call("model_provider_test", {
    id: test.id ?? null,
    endpoint: test.endpoint,
    apiKey: test.apiKey ?? null,
  })
}
