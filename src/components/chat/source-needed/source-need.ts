// Why nothing can be sent until the user does something about what the agent
// runs on, worked out from what the backend answered.

import type { ComposerSource } from "@/components/chat/source-menu"
import { isAllowed } from "@/components/chat/source-menu/source-state"
import type {
  AgentInstanceId,
  KindSources,
  OutReason,
  SourceSummary,
  Timestamp,
} from "@/lib/agent-contract"
import { hasSignIn, keyIsOurs } from "@/lib/source-label"

export type SourceNeed =
  /** There is nothing to run the agent on. */
  | { type: "none" }
  /** The conversation's own, or the one picked for the draft, can't be used
   *  any more. */
  | { type: "gone"; instance: AgentInstanceId; because: OutReason }
  /** These could be used, but not without asking. */
  | { type: "ask"; sources: AgentInstanceId[] }
  | { type: "all_off"; sources: AgentInstanceId[] }
  /** Every one is shut out: these can be signed in to, or given a key. With
   *  none of them, a folder that is `limited` could use others. */
  | { type: "signed_out"; sources: AgentInstanceId[]; limited: boolean }
  /** `first`: the one that is back first, `at` when. */
  | { type: "all_out"; first?: AgentInstanceId; at?: Timestamp }
  /** The folder doesn't use any that could be used. */
  | { type: "not_in_this_folder" }
  | { type: "unusable" }

export function sourceNeedOf({
  current,
  source,
  hold,
  held,
  preview,
  limits,
}: Pick<ComposerSource, "source" | "hold" | "held" | "preview" | "limits"> & {
  /** The agent's sources; `null` until they are read, and for an agent that
   *  has none to choose. */
  current: KindSources | null
}): SourceNeed | null {
  if (!current || !held) return null
  if (current.sources.length === 0) return { type: "none" }
  if (hold && source) return { type: "gone", instance: source, because: hold }
  if (preview?.type === "ask_user") {
    return { type: "ask", sources: preview.candidates }
  }
  if (preview?.type !== "no_source") return null
  const { why } = preview
  const ids = (of: readonly SourceSummary[]) => of.map(({ id }) => id)
  switch (why.type) {
    case "not_set_up":
      return { type: "none" }
    case "all_off":
      return { type: "all_off", sources: ids(current.sources) }
    case "sign_in_needed":
      return {
        type: "signed_out",
        sources: ids(
          current.sources.filter(
            (one) =>
              one.enabled &&
              isAllowed(current, one.id, limits) &&
              (hasSignIn(one) || keyIsOurs(one))
          )
        ),
        limited: limits !== null,
      }
    case "all_out":
      return { type: "all_out", first: why.instance, at: why.earliest }
    case "not_in_this_folder":
      return { type: "not_in_this_folder" }
    default:
      return { type: "unusable" }
  }
}
