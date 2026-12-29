import type { ProviderModelsInput } from "@/hooks/use-provider-models"
import type { AgentType } from "@/lib/types"

/** What a stored key is shown as: this and its last characters. */
const MASK = "\u2022\u2022\u2022\u2022"

/** Whether it is a stored key as it is shown, and not one that was typed. */
export function isMaskedKey(key: string): boolean {
  return key.trim().startsWith(MASK)
}

/** A key of an agent's own settings, for the list of its models: one typed is
 *  sent, one shown masked is looked up where the agent keeps it. */
export function ownKey(
  agentType: AgentType,
  key: string
): Pick<ProviderModelsInput, "apiKey" | "storedKey"> {
  const text = key.trim()
  return isMaskedKey(text)
    ? { storedKey: { kind: "agentOwn", agentType, masked: text } }
    : { apiKey: text }
}
