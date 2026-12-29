import { listAllConversations } from "@/lib/api"
import {
  searchConversations,
  type ConversationSearchHit,
  type ConversationSearchStatus,
} from "@/lib/api/conversation-search"
import { extractAppCommandError } from "@/lib/app-error"
import { isUnsupportedCommandError } from "@/lib/harness/errors"
import { getTransport, type Transport } from "@/lib/transport"
import type { AgentType } from "@/lib/types"

/** How many conversations are listed when the server doesn't limit them
 *  itself (an agent's, or a search by title). */
const LISTED_MAX = 200

export interface SearchAnswer {
  hits: ConversationSearchHit[]
  more: boolean
  /** Null when only titles could be asked for. */
  status: ConversationSearchStatus | null
}

/** The servers that have no `conversation_search`, by what reaches them. */
const titlesOnly = new WeakSet<Transport>()

/**
 * Whether a failed search says that the server, an older one, has no such
 * command. Codeg says so itself on every transport
 * ({@link isUnsupportedCommandError}: 501, or Tauri's "not found"); a proxy
 * in front of it may leave only the bare status.
 */
export function lacksContentSearch(error: unknown): boolean {
  if (isUnsupportedCommandError(error)) return true
  const appError = extractAppCommandError(error)
  return (
    appError?.code === "network_error" &&
    /^(?:Remote returned )?HTTP (?:404|501)\b/.test(appError.message)
  )
}

function rememberTitlesOnly(transport: Transport) {
  if (titlesOnly.has(transport)) return
  titlesOnly.add(transport)
  // The server it reaches after a break may have been updated in it.
  const unlisten = transport.onReconnect?.(() => {
    titlesOnly.delete(transport)
    unlisten?.()
  })
}

async function listByTitle(
  search: string | null,
  folderIds: number[] | null,
  agentType: AgentType | null
): Promise<SearchAnswer> {
  const rows = await listAllConversations({
    folder_ids: folderIds,
    search,
    agent_type: agentType,
  })
  return {
    hits: rows.slice(0, LISTED_MAX).map((conversation) => ({
      conversation,
      title_matched: search !== null,
      best: null,
      matches: 0,
    })),
    more: rows.length > LISTED_MAX,
    status: null,
  }
}

/** One search: over titles and contents, or titles alone with a server that
 *  has no more. Without words it lists the agent's conversations. */
export async function searchOnce(
  words: string,
  folderIds: number[] | null,
  agentType: AgentType | null
): Promise<SearchAnswer> {
  if (!words) return listByTitle(null, folderIds, agentType)
  const transport = getTransport()
  if (titlesOnly.has(transport)) {
    return listByTitle(words, folderIds, agentType)
  }
  try {
    return await searchConversations({
      query: words,
      folder_ids: folderIds,
      agent_types: agentType ? [agentType] : null,
    })
  } catch (error) {
    if (!lacksContentSearch(error)) throw error
  }
  const answer = await listByTitle(words, folderIds, agentType)
  // Only now: a gateway's 404 while the server is away is not its word.
  rememberTitlesOnly(transport)
  return answer
}
