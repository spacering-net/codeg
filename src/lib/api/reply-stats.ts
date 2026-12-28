// `conversation_reply_stats` (`commands::history_transcript`): what each reply
// of a conversation cost and which models gave it, as the agent's own records
// say. The transcript itself carries neither.
import type { ItemId } from "@/lib/agent-contract"
import { getTransport } from "@/lib/transport"
import type { TurnUsage } from "@/lib/types"

/** One reply's token counts and models (`codeg_history::reply_stats`). */
export interface ReplyStats {
  /** The reply's last item with something to show. */
  item_id: ItemId
  usage?: TurnUsage
  /** In the order they came in; absent when the records name none. */
  models?: string[]
}

/**
 * The conversation's finished replies, oldest first, named by the items of
 * the transcript of `connectionId`, or of its history when null. A reply the
 * records don't tell apart, or don't have yet, is left out.
 */
export async function getReplyStats(
  conversationId: number,
  connectionId: string | null
): Promise<ReplyStats[]> {
  const value = await getTransport().call<unknown>("conversation_reply_stats", {
    conversationId,
    connectionId,
  })
  return Array.isArray(value) ? (value as ReplyStats[]) : []
}
