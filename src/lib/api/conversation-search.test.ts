import { readFileSync } from "node:fs"
import { join } from "node:path"
import { render } from "@testing-library/react"
import { createElement } from "react"
import { describe, expect, it } from "vitest"
import { MarkedText } from "@/components/conversations/search/marked-text"
import { useConversationJumpStore } from "@/stores/conversation-jump-store"
import type { ConversationSearchResults } from "./conversation-search"

/** The samples `codeg-core/src/models/conversation_search.rs` reads too. */
function sample<T>(name: string): T {
  const dir =
    "src-tauri/crates/codeg-protocol/tests/fixtures/conversation-search"
  return JSON.parse(readFileSync(join(process.cwd(), dir, name), "utf8")) as T
}

describe("conversation search", () => {
  it("marks the match of an excerpt and drops the marks", () => {
    const [hit] = sample<ConversationSearchResults>("results.json").hits
    const { container } = render(
      createElement(MarkedText, { text: hit.best!.excerpt })
    )
    expect(container.textContent).toBe("…The loader is wrong.…")
    expect(container.querySelector("mark")?.textContent).toBe("loader")
  })

  it("lets a new jump replace one, and the old one settle nothing", () => {
    const { request, settle } = useConversationJumpStore.getState()
    request(7, { matchId: 1 })
    const first = useConversationJumpStore.getState().jump!
    request(8, { matchId: 2 })
    settle(first.token)
    const second = useConversationJumpStore.getState().jump!
    expect(second.conversationId).toBe(8)
    settle(second.token)
    expect(useConversationJumpStore.getState().jump).toBeNull()
  })
})
