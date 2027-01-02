import type { DbConversationSummary } from "@/lib/types"

type WorkFields = Pick<
  DbConversationSummary,
  "status" | "cut_off_at" | "background_work"
>

/**
 * Whether the conversation's last turn ended with a sub-agent or a workflow
 * still running behind it: not finished yet. A command or a monitor may run
 * for good, so nothing waits for one. The backend's
 * `waits_for_background_work` (`crates/codeg-core/src/models/conversation.rs`)
 * is the same rule.
 */
export function waitsForBackgroundWork(row: WorkFields): boolean {
  return (
    row.status === "pending_review" &&
    row.cut_off_at == null &&
    (row.background_work ?? []).some(
      ({ kind }) => kind === "agent" || kind === "workflow"
    )
  )
}
