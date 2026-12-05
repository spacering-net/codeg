"use client"

import type { RosterEntry } from "@/lib/types"
import {
  usePersonalAgentRoster,
  useRosterHold,
} from "@/stores/personal-agent-roster-store"
import { usePersonalAgentUi } from "@/stores/personal-agent-ui-store"

/**
 * The assistants' badge on the sidebar (1.13): how many assistants have
 * something the owner has not seen — not the hidden or muted ones, nor the
 * one the page is showing them right now — and whether any (not hidden)
 * waits on them. Until the roster is read, the primary's own. The web's
 * page title counts them too (10.10).
 */
export function useAssistantsBadge(
  primaryId: number | null,
  primaryUnseen: number,
  primaryNeeds: boolean
): { unreadBots: number; needsOwner: boolean } {
  useRosterHold()
  const watching = usePersonalAgentUi((s) => s.watching)
  const viewBot = usePersonalAgentUi((s) => s.viewBot)
  const watched = watching ? (viewBot ?? primaryId) : null
  // Read as the two numbers it comes to: an assistant's state that changes
  // neither (a reply's next step) redraws nothing here.
  const counted = usePersonalAgentRoster((s) =>
    s.entries ? countBadge(s.entries, watched) : null
  )
  if (counted == null) {
    const seen = watching && viewBot == null
    return {
      unreadBots: primaryUnseen > 0 && !seen ? 1 : 0,
      needsOwner: primaryNeeds,
    }
  }
  return { unreadBots: Math.floor(counted / 2), needsOwner: counted % 2 === 1 }
}

/** The badge as one number: twice the assistants with something unseen,
 *  plus one when any waits on the owner. */
function countBadge(
  roster: readonly RosterEntry[],
  watched: number | null
): number {
  let unreadBots = 0
  let needsOwner = false
  for (const e of roster) {
    if (e.roster.hidden) continue
    if (e.live.attention === "needs_you") needsOwner = true
    if (e.roster.muted || e.id === watched) continue
    if (
      e.live.unread > 0 ||
      e.roster.unread_mark ||
      e.live.attention === "unread"
    ) {
      unreadBots += 1
    }
  }
  return unreadBots * 2 + (needsOwner ? 1 : 0)
}
