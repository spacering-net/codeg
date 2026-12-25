/**
 * The tab view's agent picker (in the composer's agent settings) locks once the
 * tab has a conversation — it keeps the agent it was started with — and never
 * because the agent is still connecting: a draft can be switched while its
 * first agent spawns, and `connect()` replaces the abandoned attempt with the
 * agent picked last.
 *
 * `ConversationTabView` is too heavy to render here (see
 * tab-first-show-auto-connect.test.tsx), so this pins the wiring in its source.
 * The canvas card's picker is covered by a render test of its own
 * (canvas-conversation-surface.test.tsx).
 */
import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import { describe, expect, it } from "vitest"

describe("ConversationTabView agent picker", () => {
  const panel = readFileSync(
    resolve(
      process.cwd(),
      "src/components/conversations/conversation-detail-panel.tsx"
    ),
    "utf8"
  )

  it("locks the picker on the conversation alone", () => {
    expect(panel).toMatch(
      /const isWelcomeMode = !hasPersistedConversation && !hasSentMessage\n/
    )
    const picker = panel.match(
      /const agentPicker = useMemo<ComposerAgentPicker>\([\s\S]*?\n {2}\)/
    )?.[0]
    expect(picker?.match(/\blocked: ([^,\n]*),/g)).toEqual([
      "locked: !isWelcomeMode,",
    ])
    // The account beside it, from the first send on (a bound conversation's
    // is locked by its `conversationId`).
    const account = panel.match(/useComposerAccount\(\{[\s\S]*?\n {2}\}\)/)?.[0]
    expect(account?.match(/\blocked: ([^,\n]*),/g)).toEqual([
      "locked: hasSentMessage,",
    ])
    // The welcome composer's and the docked one's.
    expect(panel.match(/\bagentPicker=\{agentPicker\}/g)).toHaveLength(2)
  })

  it("ignores a pick once the tab is bound, whatever the picker shows", () => {
    expect(panel).toMatch(
      /const handleAgentSelect = useCallback\(\s+\(nextAgentType: AgentType\) => \{\s+if \(dbConvIdRef\.current\) return\s+if \(nextAgentType === selectedAgentRef\.current\) \{/
    )
  })

  it("records a click on the agent already shown as a pick", () => {
    expect(panel).toMatch(
      /if \(nextAgentType === selectedAgentRef\.current\) \{(?:\s*\/\/[^\n]*)*\s+confirmDraftAgent\(tabId, nextAgentType\)\s+return\s+\}/
    )
  })
})
