// The one question after an agent got its second source: whether that may be
// used without asking when the other can't be.
import type { KindSources, SourceSummary } from "@/lib/agent-contract"
import { setSourcePolicy, updateSource } from "@/lib/api/sources"
import { refreshSources } from "@/stores/sources-store"

/**
 * Whether adding `added` leaves something to ask: it is the agent's second
 * one, and the answer would change what happens when one can't be used. With
 * a third the user has made up their mind.
 */
export function asksAboutUse(
  current: KindSources,
  added: SourceSummary
): boolean {
  if (current.sources.length !== 2) return false
  const { when_out } = current.policy
  if (when_out === "wait_for_reset" || when_out === "stop") return false
  return when_out === "ask" || !added.auto_use
}

/**
 * Saves the answer for `source`; `model` is the one it is gone on with where
 * the usual one is missing. Resolves to whether the agent switches by itself
 * from now on, which it didn't before.
 */
export async function answerUse(
  { current, source }: { current: KindSources; source: SourceSummary },
  yes: boolean,
  model: string | null = null
): Promise<boolean> {
  await updateSource(source.id, {
    autoUse: yes,
    ...(yes && model ? { fallbackModel: model } : {}),
  })
  const switches = yes && current.policy.when_out === "ask"
  if (switches) {
    await setSourcePolicy(current.kind, {
      ...current.policy,
      when_out: "switch_in_order",
    })
  }
  await refreshSources(current.kind)
  return switches
}
