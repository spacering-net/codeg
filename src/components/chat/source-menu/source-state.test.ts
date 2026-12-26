import { beforeEach, describe, expect, it } from "vitest"

import {
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import type { SessionView } from "@/lib/agent-contract"
import type { DbConversationSummary } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  resetConversationRuntimeStore,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import {
  resetConversationSourcesForTest,
  useConversationSourceStore,
} from "@/stores/conversation-source-store"
import {
  resetDraftSourcesForTest,
  setDraftSource,
} from "@/stores/draft-sources-store"

import {
  connectionOnOtherSource,
  folderLimits,
  needsUser,
  sourceHoldOf,
  sourceOfTab,
} from "./source-state"

const CODEX = testSources("codex", [
  testSource("codex"),
  testSource("codex@work", "Work"),
  testSource("codex@off", "Off", { enabled: false }),
  testSource("codex@lost", "Lost", {
    source_type: "provider",
    no_address: true,
  }),
])

describe("sourceHoldOf", () => {
  it.each([
    ["codex", null],
    ["codex@work", null],
    ["codex@off", "turned_off"],
    ["codex@gone", "removed"],
    ["codex@lost", "other"],
  ])("%s: %s", (source, hold) => {
    expect(sourceHoldOf(CODEX, source)).toBe(hold)
  })

  it("takes a pick at its word until the sources are read", () => {
    expect(sourceHoldOf(null, "codex@gone")).toBeNull()
  })

  it("goes by what the folder may use", () => {
    expect(sourceHoldOf(CODEX, "codex", ["codex@work"])).toBe(
      "not_in_this_folder"
    )
    expect(sourceHoldOf(CODEX, "codex@work", ["codex@work"])).toBeNull()
  })

  it("knows the agent's own settings by the one that stands for them", () => {
    const shared = testSources("codex", [testSource("codex@work", "Work")], {
      own_as: "codex@work",
    })
    expect(sourceHoldOf(shared, "codex")).toBeNull()
    expect(sourceHoldOf(shared, "codex", ["codex@work"])).toBeNull()
    expect(sourceHoldOf(shared, "codex@work", ["codex"])).toBeNull()
  })
})

describe("folderLimits", () => {
  const folders = [
    { id: 1, parent_id: null, source_limits: { codex: ["codex@work"] } },
    { id: 2, parent_id: 1 },
    { id: 3, parent_id: null, source_limits: { codex: [] } },
  ]

  it("goes by the repository's in a worktree", () => {
    expect(folderLimits(folders, 1, "codex")).toEqual(["codex@work"])
    expect(folderLimits(folders, 2, "codex")).toEqual(["codex@work"])
  })

  it("is any without limits for the agent, or a folder", () => {
    expect(folderLimits(folders, 1, "claude_code")).toBeNull()
    expect(folderLimits(folders, 3, "codex")).toBeNull()
    expect(folderLimits(folders, null, "codex")).toBeNull()
  })
})

it("needs the user where nothing is picked by itself", () => {
  expect(needsUser({ type: "ask_user", candidates: ["codex"] })).toBe(true)
  expect(needsUser({ type: "no_source", why: { type: "all_off" } })).toBe(true)
  expect(
    needsUser({ type: "picked", instance: "codex", reason: { type: "only" } })
  ).toBe(false)
  // Not read yet, or newer than this page: the backend says when it starts.
  expect(needsUser(null)).toBe(false)
  expect(needsUser({ type: "unknown" })).toBe(false)
})

describe("connectionOnOtherSource", () => {
  const conn = { connectionId: "c", agentType: "codex" }

  it("is a live connection opened for another pick", () => {
    const work = { ...conn, agentInstance: "codex@work" }
    expect(connectionOnOtherSource(work, "codex@work")).toBe(false)
    expect(connectionOnOtherSource(work, "codex")).toBe(true)
    expect(connectionOnOtherSource(work, undefined)).toBe(true)
  })

  it("isn't one without a pick while the draft has none", () => {
    expect(connectionOnOtherSource(conn, undefined)).toBe(false)
    expect(connectionOnOtherSource(conn, "codex@work")).toBe(true)
  })

  it("isn't one that is closed", () => {
    const closed = { connectionId: null, agentType: null }
    expect(connectionOnOtherSource(closed, "codex@work")).toBe(false)
  })
})

describe("sourceOfTab", () => {
  const draft = { id: "tab-1", agentType: "codex", conversationId: null }
  const open = { ...draft, conversationId: 5 }

  const row = (agent_instance?: string) =>
    useAppWorkspaceStore.setState({
      conversations: [
        { id: 5, agent_instance },
      ] as unknown as DbConversationSummary[],
    })
  const says = (id: number, instance: string) =>
    useConversationRuntimeStore
      .getState()
      .actions.setTranscript(
        id,
        transcriptFromSnapshot(
          { seq: 1, session: { instance } as SessionView },
          "conn-1"
        )
      )

  beforeEach(() => {
    resetDraftSourcesForTest()
    resetConversationRuntimeStore()
    resetConversationSourcesForTest()
    useAppWorkspaceStore.setState({ conversations: [] })
  })

  it("is a draft's pick, else what its session says", () => {
    expect(sourceOfTab(draft)).toBeNull()
    says(-1, "codex")
    expect(sourceOfTab({ ...draft, runtimeConversationId: -1 })).toBe("codex")
    setDraftSource("tab-1", "codex@work")
    expect(sourceOfTab({ ...draft, runtimeConversationId: -1 })).toBe(
      "codex@work"
    )
  })

  it("passes over another agent's pick", () => {
    setDraftSource("tab-1", "claude_code@work")
    expect(sourceOfTab(draft)).toBeNull()
  })

  it("is what the backend says of a conversation, before the session and the row", () => {
    row()
    expect(sourceOfTab(open)).toBe("codex")
    says(5, "codex@home")
    expect(sourceOfTab(open)).toBe("codex@home")
    useConversationSourceStore.setState({
      sources: { 5: { conversation_id: 5, instance: "codex@work" } },
    })
    expect(sourceOfTab(open)).toBe("codex@work")
  })

  it("isn't a guess for a conversation nothing is read of", () => {
    expect(sourceOfTab(open)).toBeNull()
  })
})
