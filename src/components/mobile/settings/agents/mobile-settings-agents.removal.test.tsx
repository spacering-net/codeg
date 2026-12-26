/**
 * An agent's details whose agent goes away (a custom agent removed): the
 * page's list takes the entry's place. A step back would leave the page when
 * the details were opened straight from a link (`openSettingsWindow`), with
 * no list entry under them.
 */
import { render } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"

import type { AgentType } from "@/lib/types"

import { MobileLayoutProvider } from "../../mobile-layout"
import MobileSettingsAgents from "./mobile-settings-agents"

const page = vi.hoisted(() => ({
  onSelectAgent: null as ((agentType: AgentType | null) => void) | null,
}))
vi.mock("@/components/settings/agents/page/agent-settings-page", () => ({
  AcpAgentSettings: (props: {
    onSelectAgent?: (agentType: AgentType | null) => void
  }) => {
    page.onSelectAgent = props.onSelectAgent ?? null
    return null
  },
}))

describe("MobileSettingsAgents", () => {
  it("shows the list in place when the agent shown is removed", () => {
    const openSub = vi.fn()
    const replaceSub = vi.fn()
    const back = vi.fn()
    render(
      <MobileLayoutProvider layout="compact">
        <MobileSettingsAgents
          sub="claude_code"
          openSub={openSub}
          replaceSub={replaceSub}
          back={back}
        />
      </MobileLayoutProvider>
    )
    page.onSelectAgent?.(null)
    expect(replaceSub).toHaveBeenCalledWith(null)
    expect(back).not.toHaveBeenCalled()
    expect(openSub).not.toHaveBeenCalled()
  })
})
