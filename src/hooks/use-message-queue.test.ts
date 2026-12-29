import { beforeEach, describe, it, expect, vi } from "vitest"
import { act, cleanup, renderHook, waitFor } from "@testing-library/react"
import {
  invalidateAgentSkillsCache,
  knownAgentSkills,
} from "./use-agent-skills"
import { useMessageQueue } from "./use-message-queue"
import type { ConversationSource } from "@/lib/agent-contract"
import { rememberAdvertisedCommands } from "@/lib/advertised-commands-store"
import { fitToAgent, useSkillsToFit } from "@/lib/prompt-agent"
import type {
  AgentType,
  DbConversationSummary,
  FolderDetail,
  PromptDraft,
} from "@/lib/types"
import { draftOwner, type PromptOwner } from "@/lib/waiting-prompts"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import {
  resetConversationSourcesForTest,
  useConversationSourceStore,
} from "@/stores/conversation-source-store"
import {
  openQueue,
  resetUnsentPrompts,
  selectUnsent,
  setQueueAside,
  useUnsentPromptsStore,
} from "@/stores/unsent-prompts-store"

/** The skills on disk, by agent. */
const disk = vi.hoisted(() => ({ skills: {} as Record<string, string[]> }))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  acpListAgentRuntimeSkills: async (of: { agentType: string }) => ({
    supported: true,
    message: null,
    locations: [],
    skills: (disk.skills[of.agentType] ?? []).map((id) => ({ id })),
  }),
}))
vi.mock("@/lib/skills/changes", () => ({
  listenSkillsChanged: () => () => {},
}))

function draft(text: string): PromptDraft {
  return { blocks: [{ type: "text", text }], displayText: text }
}

function texts(q: { draft: PromptDraft }[]): string[] {
  return q.map((item) => item.draft.displayText)
}

const unsent = () => selectUnsent(useUnsentPromptsStore.getState(), 5)

beforeEach(() => {
  resetUnsentPrompts()
  resetConversationSourcesForTest()
  resetAppWorkspaceStore()
  localStorage.clear()
})

describe("whose queue it is", () => {
  it("moving_a_tab_keeps_the_queue", () => {
    const before = renderHook(() => useMessageQueue(5))
    act(() => {
      before.result.current.enqueue(draft("A"), "plan")
      before.result.current.enqueue(draft("B"), null)
    })
    const { queue } = before.result.current
    expect(texts(queue)).toEqual(["A", "B"])
    act(() => before.result.current.startEditing(queue[0].id))

    // Another tile mounts the view anew.
    before.unmount()
    const after = renderHook(() => useMessageQueue(5))
    expect(after.result.current.queue).toEqual(queue)
    expect(after.result.current.editingItemId).toBe(queue[0].id)
    expect(after.result.current.getQueueLength()).toBe(2)

    const other = renderHook(() => useMessageQueue(6))
    expect(other.result.current.queue).toEqual([])
  })

  it("goes along when a draft becomes a conversation", () => {
    const { result, rerender } = renderHook(
      ({ owner }: { owner: PromptOwner }) => useMessageQueue(owner),
      { initialProps: { owner: draftOwner("new-1") } }
    )
    act(() => result.current.enqueue(draft("A"), null))
    // A send that is under way holds on to the callbacks it started with.
    const { requeueFront } = result.current
    rerender({ owner: 5 })
    expect(texts(result.current.queue)).toEqual(["A"])
    act(() => requeueFront(draft("bounced"), null))
    expect(texts(result.current.queue)).toEqual(["bounced", "A"])

    const left = renderHook(() => useMessageQueue(draftOwner("new-1")))
    expect(left.result.current.queue).toEqual([])
  })
})

describe("a message under way when its tab closes", () => {
  it("is not sent by itself when it comes back", () => {
    const { result, unmount } = renderHook(() => useMessageQueue(5))
    act(() => {
      result.current.enqueue(draft("A"), "plan")
      result.current.dequeue()
    })
    act(() => setQueueAside(5))
    unmount()
    act(() => result.current.requeueFront(draft("A"), "plan"))
    expect(unsent()).toMatchObject([
      { draft: draft("A"), modeId: "plan", delivery: "not_sent" },
    ])

    // Reopened, the conversation has a queue again.
    act(() => openQueue(5))
    const reopened = renderHook(() => useMessageQueue(5))
    expect(reopened.result.current.queue).toEqual([])
    act(() => reopened.result.current.enqueue(draft("B"), null))
    expect(texts(reopened.result.current.queue)).toEqual(["B"])
    expect(unsent()).toHaveLength(1)
  })

  it("is off the list once the running turn has it", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => {
      result.current.enqueue(draft("A"), null)
      result.current.enqueue(draft("B"), null)
    })
    const { id, draft: draftA } = result.current.queue[0]
    act(() => {
      result.current.setSteering(id, true)
      setQueueAside(5)
    })
    expect(unsent().map((prompt) => prompt.delivery)).toEqual([
      "unconfirmed",
      "not_sent",
    ])
    act(() => {
      result.current.remove(id, draftA)
      result.current.setSteering(id, false)
    })
    expect(unsent().map((prompt) => prompt.draft)).toEqual([draft("B")])
  })

  it("keeps an edit made while the running turn took it", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => {
      result.current.enqueue(draft("A"), null)
      result.current.enqueue(draft("B"), null)
    })
    const [a, b] = result.current.queue
    act(() => {
      result.current.setSteering(a.id, true)
      result.current.updateItem(a.id, draft("edited A"))
      result.current.remove(a.id, a.draft)
    })
    expect(texts(result.current.queue)).toEqual(["edited A", "B"])

    // The same once the tab closed. The edit itself went nowhere.
    act(() => {
      result.current.setSteering(b.id, true)
      result.current.updateItem(b.id, draft("edited B"))
      setQueueAside(5)
      result.current.remove(b.id, b.draft)
    })
    expect(unsent()).toMatchObject([
      { draft: draft("edited A"), delivery: "not_sent" },
      { draft: draft("edited B"), delivery: "not_sent" },
    ])
  })

  it("is an ordinary row again when the turn didn't take it", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft("A"), null))
    const before = result.current.queue
    act(() => result.current.setSteering(before[0].id, true))
    expect(result.current.queue[0].steering).toBe(true)
    // It may have arrived already: it doesn't go out as a message of its own.
    act(() => expect(result.current.dequeue()).toBeUndefined())
    expect(result.current.queue).toHaveLength(1)
    act(() => result.current.setSteering(before[0].id, false))
    expect(result.current.queue).toEqual(before)
  })
})

describe("a message that came back from its way", () => {
  const sent = { opId: "op-1", sentAt: Date.now() }

  it("goes again at the front, under the same id", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => {
      result.current.enqueue(draft("B"), null)
      result.current.requeueFront(draft("A"), "plan", { sent })
    })
    expect(texts(result.current.queue)).toEqual(["A", "B"])
    act(() => expect(result.current.dequeue()).toMatchObject({ sent }))
  })

  it("is another message once it was edited", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.requeueFront(draft("A"), null, { sent }))
    act(() =>
      result.current.updateItem(result.current.queue[0].id, draft("edited"))
    )
    expect(result.current.queue[0].sent).toBeUndefined()
  })

  it("is asked about by its id when its tab closes", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.requeueFront(draft("A"), null, { sent }))
    act(() => setQueueAside(5))
    expect(unsent()).toMatchObject([
      { ...sent, delivery: "unconfirmed", asking: true },
    ])
  })
})

describe("a message written for the agent before", () => {
  const isAt = (instance: string, more: Partial<ConversationSource> = {}) =>
    act(() =>
      useConversationSourceStore.setState({
        sources: { 5: { conversation_id: 5, instance, ...more } },
      })
    )

  /** The composer has read which skills the agent picked has. */
  const skillsRead = (agent: AgentType) =>
    waitFor(() =>
      expect(knownAgentSkills(agent, "/repo").map(({ id }) => id)).toEqual(
        disk.skills[agent]
      )
    )

  beforeEach(() => {
    cleanup()
    invalidateAgentSkillsCache()
    disk.skills = { claude_code: ["deploy"] }
    useAppWorkspaceStore.setState({
      conversations: [{ id: 5, folder_id: 1 } as DbConversationSummary],
      allFolders: [{ id: 1, path: "/repo" } as FolderDetail],
    })
    rememberAdvertisedCommands("claude_code", "/repo", [
      { name: "deploy" },
      { name: "review" },
      { name: "logout" },
    ])
    rememberAdvertisedCommands("codex", "/repo", [
      { name: "$deploy" },
      { name: "$review" },
      { name: "init" },
    ])
    isAt("codex")
  })

  it("goes out in the mode in force, calling its skill as the one picked does", async () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft("$deploy to $HOME"), "full"))
    isAt("codex", { next: { instance: "claude_code" } })
    await skillsRead("claude_code")
    act(() =>
      expect(result.current.dequeue()).toMatchObject({
        draft: draft("/deploy to $HOME"),
        modeId: null,
      })
    )
  })

  it.each([
    ["a word that called nothing", "$logout is a variable"],
    ["a skill that is a command of that one's own", "$review this"],
  ])("leaves %s as it was typed", async (_, text) => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft(text), null))
    isAt("codex", { next: { instance: "claude_code" } })
    await skillsRead("claude_code")
    act(() => expect(result.current.dequeue()?.draft).toEqual(draft(text)))
  })

  it("leaves a word alone that the agent before knew nothing of", () => {
    rememberAdvertisedCommands("claude_code", "/repo", [{ name: "compact" }])
    isAt("claude_code")
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft("see /deploy"), null))
    isAt("codex")
    act(() =>
      expect(result.current.dequeue()?.draft).toEqual(draft("see /deploy"))
    )
  })

  it("does so the other way round, and leaves alone what both have", () => {
    isAt("claude_code@work")
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft("/deploy and /init"), "plan"))
    isAt("codex")
    act(() =>
      expect(result.current.dequeue()?.draft).toEqual(
        draft("$deploy and /init")
      )
    )
  })

  it.each<[string, AgentType, AgentType, string]>([
    // Pi's own `/export` is something else.
    ["$export it", "codex", "pi", "/skill:export it"],
    ["/deploy", "claude_code", "pi", "/skill:deploy"],
    ["/skill:deploy", "pi", "claude_code", "/deploy"],
    ["/skill:deploy", "pi", "codex", "$deploy"],
    ["/export it", "pi", "codex", "/export it"],
    // It has that one, but never said how it is called.
    ["$notes", "codex", "pi", "$notes"],
  ])("sends %s from %s to %s as %s", async (written, from, to, sent) => {
    disk.skills.pi = ["deploy", "export", "notes"]
    disk.skills.codex = []
    rememberAdvertisedCommands("pi", "/repo", [
      { name: "export" },
      { name: "skill:deploy" },
      { name: "skill:export" },
    ])
    rememberAdvertisedCommands("codex", "/repo", [
      { name: "$deploy" },
      { name: "$export" },
      { name: "$notes" },
    ])
    isAt(from)
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft(written), null))
    isAt(to)
    await skillsRead(to)
    act(() => expect(result.current.dequeue()?.draft).toEqual(draft(sent)))
  })

  it("goes out as it is where the agent stays", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft("$deploy"), "full"))
    const [queued] = result.current.queue
    isAt("codex@work")
    act(() => expect(result.current.dequeue()).toBe(queued))
  })

  it("is written for the agent it is edited for", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft("$deploy"), "full"))
    isAt("claude_code")
    act(() =>
      result.current.updateItem(result.current.queue[0].id, draft("/deploy"))
    )
    expect(result.current.queue[0]).toMatchObject({
      agent: "claude_code",
      modeId: null,
      draft: draft("/deploy"),
    })
  })

  it("still is once it only waits as not sent, and through a reload", async () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft("$deploy"), "full"))
    act(() => setQueueAside(5))
    const key = Object.keys(localStorage).find((name) =>
      name.startsWith("codeg:queue:")
    )
    const stored = JSON.parse(localStorage.getItem(key ?? "") ?? "{}")
    expect(stored.rows).toMatchObject([{ agent: "codex" }])
    isAt("claude_code")
    renderHook(() => useSkillsToFit(5, unsent()))
    await skillsRead("claude_code")
    const [waiting] = unsent()
    expect(fitToAgent(5, waiting)).toMatchObject({
      draft: draft("/deploy"),
      modeId: null,
    })
  })

  it("isn't sent before the user has said whether the one before it arrived", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft("next"), null))
    isAt("codex", { unsettled: "claude_code" })
    act(() => expect(result.current.dequeue()).toBeUndefined())
    expect(texts(result.current.queue)).toEqual(["next"])
    isAt("claude_code")
    act(() => expect(result.current.dequeue()?.draft).toEqual(draft("next")))
  })
})

describe("useMessageQueue bounce FIFO ordering", () => {
  it("prioritizes a clicked item using its latest draft and mode without dropping new items", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => {
      result.current.enqueue(draft("A"), null)
      result.current.enqueue(draft("B"), "plan", { adoptSendTimeMode: true })
    })
    const target = result.current.queue[1]
    act(() => {
      result.current.updateItem(target.id, draft("edited B"))
      result.current.enqueue(draft("C"), "agent")
      result.current.moveToFront(target.id)
    })
    expect(texts(result.current.queue)).toEqual(["edited B", "A", "C"])
    expect(result.current.queue[0]).toMatchObject({
      id: target.id,
      modeId: "plan",
      adoptSendTimeMode: true,
    })
    let sent: ReturnType<typeof result.current.dequeue>
    act(() => {
      sent = result.current.dequeue()
    })
    expect(sent).toEqual({
      ...target,
      draft: draft("edited B"),
    })
  })

  it("keeps the edit of an item that was sent before it was saved", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => {
      result.current.enqueue(draft("A"), "plan")
      result.current.enqueue(draft("B"), null)
    })
    const { id } = result.current.queue[0]
    act(() => {
      result.current.startEditing(id)
      result.current.dequeue()
      result.current.updateItem(id, draft("edited A"))
    })
    expect(texts(result.current.queue)).toEqual(["B", "edited A"])
    expect(result.current.queue[1].modeId).toBe("plan")
  })

  it("does not resurrect a removed item when an insertion reply arrives late", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => {
      result.current.enqueue(draft("A"), null)
      result.current.enqueue(draft("B"), null)
    })
    const target = result.current.queue[1]
    act(() => {
      result.current.remove(target.id)
      result.current.moveToFront(target.id)
    })
    expect(texts(result.current.queue)).toEqual(["A"])
  })

  it("requeueFront keeps a bounced head ahead of items behind it", () => {
    const { result } = renderHook(() => useMessageQueue(5))

    // Queue [A, B].
    act(() => result.current.enqueue(draft("A"), null))
    act(() => result.current.enqueue(draft("B"), null))
    expect(texts(result.current.queue)).toEqual(["A", "B"])

    // The auto-flush dequeues the head (A) and sends it.
    let dequeued: ReturnType<typeof result.current.dequeue>
    act(() => {
      dequeued = result.current.dequeue()
    })
    expect(dequeued?.draft.displayText).toBe("A")
    expect(texts(result.current.queue)).toEqual(["B"])

    // A bounces (TurnBusyError) → re-queued at the FRONT, NOT the tail, so it
    // retries before B. (Re-enqueuing at the tail here would yield [B, A] and
    // send B before A — the FIFO regression this guards against.)
    act(() => result.current.requeueFront(draft("A"), null))
    expect(texts(result.current.queue)).toEqual(["A", "B"])

    // The next flush therefore dequeues A again, not B.
    act(() => {
      dequeued = result.current.dequeue()
    })
    expect(dequeued?.draft.displayText).toBe("A")
  })

  it("enqueue still appends to the tail (front vs tail are distinct)", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft("A"), null))
    act(() => result.current.enqueue(draft("tail"), null))
    act(() => result.current.requeueFront(draft("front"), null))
    expect(texts(result.current.queue)).toEqual(["front", "A", "tail"])
  })

  it("getQueueLength reflects mutations SYNCHRONOUSLY (same tick, before re-render)", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    // Multiple mutations within a single act() — getQueueLength must observe
    // each one immediately, without waiting for a React commit. This is what
    // the direct-send routing relies on: a draft re-queued by a same-tick
    // bounce must be visible before the next send decides whether to tail-route.
    act(() => {
      expect(result.current.getQueueLength()).toBe(0)
      result.current.enqueue(draft("A"), null)
      expect(result.current.getQueueLength()).toBe(1)
      result.current.requeueFront(draft("B"), null)
      expect(result.current.getQueueLength()).toBe(2)
      result.current.dequeue()
      expect(result.current.getQueueLength()).toBe(1)
    })
    // After commit the rendered queue matches the authoritative ref.
    expect(texts(result.current.queue)).toEqual(["A"])
    expect(result.current.getQueueLength()).toBe(1)
  })

  it("applies a valid reorder (a permutation of the live queue)", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft("A"), null))
    act(() => result.current.enqueue(draft("B"), null))
    const [a, b] = result.current.queue
    act(() => result.current.reorder([b, a]))
    expect(texts(result.current.queue)).toEqual(["B", "A"])
  })

  it("ignores a STALE reorder whose id set no longer matches (no resurrect/drop)", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft("A"), null))
    act(() => result.current.enqueue(draft("B"), null))
    const stale = [...result.current.queue].reverse() // snapshot of [A, B] → [B, A]
    // The queue changes (A dequeued) AFTER the drag snapshot was taken.
    act(() => result.current.dequeue())
    expect(texts(result.current.queue)).toEqual(["B"])
    // Applying the stale [B, A] order would resurrect A — it must be ignored.
    act(() => result.current.reorder(stale))
    expect(texts(result.current.queue)).toEqual(["B"])
  })

  it("ignores a reorder containing a duplicate id (would drop another item)", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft("A"), null))
    act(() => result.current.enqueue(draft("B"), null))
    const [a] = result.current.queue
    // [A, A] matches length + membership but is NOT a permutation — applying it
    // would duplicate A and drop B. Must be ignored.
    act(() => result.current.reorder([a, a]))
    expect(texts(result.current.queue)).toEqual(["A", "B"])
  })

  it("reorders the AUTHORITATIVE items, not the caller's stale objects", () => {
    const { result } = renderHook(() => useMessageQueue(5))
    act(() => result.current.enqueue(draft("A"), null))
    act(() => result.current.enqueue(draft("B"), null))
    const [a, b] = result.current.queue
    // A is edited AFTER the drag snapshot [a, b] was captured.
    act(() => result.current.updateItem(a.id, draft("A-edited")))
    // The stale reorder carries the OLD `a` object (draft "A"); the commit must
    // use the authoritative edited A (by id), only applying the requested order.
    act(() => result.current.reorder([b, a]))
    expect(texts(result.current.queue)).toEqual(["B", "A-edited"])
  })
})
