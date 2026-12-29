/**
 * The tab view's agent picker (in the composer's agent settings) is a draft's
 * until the tab has a conversation, and never locked because the agent is still
 * connecting: a draft can be switched while its first agent spawns, and
 * `connect()` replaces the abandoned attempt with the agent picked last. From
 * then on it picks the agent the next message goes to (`useAgentSwitch`), and
 * the connection stays the one of the agent the conversation is with.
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

  it("goes by the conversation alone, a draft's never locked", () => {
    expect(panel).toMatch(
      /const isWelcomeMode = !hasPersistedConversation && !hasSentMessage\n/
    )
    const picker = panel.match(
      /const agentPicker = useMemo<ComposerAgentPicker>\([\s\S]*?\n {2}\)/
    )?.[0]
    expect(picker).toMatch(
      /\.\.\.\(isWelcomeMode\s+\? \{ onSelect: handleAgentSelect, locked: false \}\s+: switchPicker\),/
    )
    // The source beside it, from the first send until the conversation is
    // there: then it can be changed again.
    const source = panel.match(/useComposerSource\(\{[\s\S]*?\n {2}\}\)/)?.[0]
    expect(source?.match(/\blocked: ([^,\n]*),/g)).toEqual([
      "locked: hasSentMessage,",
    ])
    // The welcome composer's and the docked one's.
    expect(panel.match(/\bagentPicker=\{agentPicker\}/g)).toHaveLength(2)
  })

  it("keeps the connection of the agent the conversation is with", () => {
    const lifecycle = panel.match(
      /useConnectionLifecycle\(\{[\s\S]*?\n {2}\}\)/
    )?.[0]
    expect(lifecycle).toContain("agentType: sessionAgent,")
    const settings = panel.match(
      /useComposerSettings\(\{[\s\S]*?\n {2}\}\)/
    )?.[0]
    expect(settings).toContain("agentType: composerAgent,")
    expect(settings).toContain(
      "connIsForOtherAgent: connIsForOtherAgent || nextAgent !== null,"
    )
  })

  it("holds queued messages while the agent picked asks for something", () => {
    const start = panel.indexOf("// Flush queued messages whenever the agent")
    const flush = panel.slice(start, panel.indexOf("\n  ])", start))
    expect(flush).toMatch(
      /if \(nextAgentBlocked\) return\s+if \(agentSwitch\.held\) \{/
    )
    expect(flush).toMatch(/\n {4}nextAgentBlocked,\n {4}agentSwitch\.held,/)
    // What they wait for is said in the settings.
    expect(flush).toContain(
      "if (agentSwitch.waitsInSettings && isActive) askForMode()"
    )
  })

  it("asks what a message was refused for before it stands unsent", () => {
    expect(panel).toMatch(
      /if \(onSwitchRefused\(error, \{ again, giveUp \}\)\) return[\s\S]*?if \(tellSourceRefusal\(/
    )
  })

  // That it goes ahead of the others there: `unsent-prompts.test.tsx`.
  it("sends a message again from the queue, or by itself where that waits for it", () => {
    const outcome = panel.slice(panel.indexOf("const sendOutcome = "))
    // Noted as it is sent, not as it is refused.
    expect(outcome).toMatch(
      /const onSwitchRefused = trackSwitch\(\)\s+return \{\s+showsSendFailure: true,/
    )
    const again = outcome.match(
      /const again = \(\) => \{[\s\S]*?\n {12}\}/
    )?.[0]
    expect(again).toMatch(/if \(!mountedRef\.current\) \{\s+giveUp\(\)/)
    // A stopped conversation's queue waits for this very message.
    expect(again).toMatch(/\} else if \(stopHolds\) \{[\s\S]*?setTimeout\(/)
    expect(again).toMatch(/\} else \{[^}]*requeue\(draft, promptHandle\)/)
  })

  // That it goes in whole, after what the composer holds: `message-input.test.tsx`.
  it("gives the message back when its conversation can't be created", () => {
    const start = panel.indexOf('"[ConversationTabView] create conversation:"')
    const failed = panel.slice(start, panel.indexOf("} finally {", start))
    expect(failed).toMatch(
      /if \(mountedRef\.current\) \{\s+waiting\.settled\(\)\s+handBackToComposer\(draft\.blocks\)/
    )
    // Its draft is open, but not on screen.
    expect(failed).toMatch(
      /rawTabs\.some\(\(tab\) => tab\.id === tabId\)\s+\) \{[^}]*waiting\.failed\(e\)/
    )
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
