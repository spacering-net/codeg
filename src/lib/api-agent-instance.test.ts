import { beforeEach, describe, expect, it, vi } from "vitest"
import {
  acpConnect,
  createAskConversation,
  createChatConversation,
  createConversation,
  gitGenerateCommitMessage,
  setDelegationSettings,
  setFolderSourceLimits,
} from "./api"

const { call } = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call }),
  isDesktop: () => false,
}))

describe("a source on the wire", () => {
  beforeEach(() => call.mockReset().mockResolvedValue(1))

  it("creates a conversation with the source its connection runs on", async () => {
    await createConversation(7, "codex", "Title", "codex@work")
    expect(call).toHaveBeenCalledExactlyOnceWith("create_conversation", {
      folderId: 7,
      agentType: "codex",
      title: "Title",
      agentInstance: "codex@work",
    })
  })

  it("sends null when none is given", async () => {
    await createConversation(7, "codex")
    expect(call).toHaveBeenCalledExactlyOnceWith("create_conversation", {
      folderId: 7,
      agentType: "codex",
      title: null,
      agentInstance: null,
    })
  })

  it("creates a chat and an ask with their source", async () => {
    await createChatConversation("codex", "Title", "/chat", "codex@work")
    expect(call).toHaveBeenLastCalledWith("create_chat_conversation", {
      agentType: "codex",
      title: "Title",
      existingDir: "/chat",
      agentInstance: "codex@work",
    })
    await createAskConversation(3, 7, "codex", "Title", "codex@work")
    expect(call).toHaveBeenLastCalledWith("create_ask_conversation", {
      parentConversationId: 3,
      folderId: 7,
      agentType: "codex",
      title: "Title",
      agentInstance: "codex@work",
    })
    await createAskConversation(3, 7, "codex")
    expect(call.mock.lastCall?.[1].agentInstance).toBeNull()
  })

  it("limits a folder to some of an agent's sources", async () => {
    await setFolderSourceLimits(7, "codex", ["codex", "codex@work"])
    expect(call).toHaveBeenCalledExactlyOnceWith("folder_set_source_limits", {
      folderId: 7,
      kind: "codex",
      ids: ["codex", "codex@work"],
    })
  })

  it("connects on the source it was given", async () => {
    call.mockResolvedValue({ connectionId: "c-1", started: true })
    await acpConnect(
      "codex",
      "/repo",
      undefined,
      null,
      null,
      null,
      "codex@work"
    )
    expect(call.mock.calls[0][0]).toBe("acp_open_connection")
    expect(call.mock.calls[0][1].agentInstance).toBe("codex@work")
  })

  it("saves the source a sub-agent runs on by default", async () => {
    const settings = {
      enabled: true,
      depth_limit: 1,
      completed_cache_max_mb: 0,
      agent_defaults: {
        codex: { agent_instance: "codex@work", config_values: {} },
      },
    }
    await setDelegationSettings(settings)
    expect(call).toHaveBeenCalledExactlyOnceWith("set_delegation_settings", {
      settings,
    })
  })

  it("names the source to fall back to for the commit message", async () => {
    await gitGenerateCommitMessage({
      requestId: "r",
      path: "/repo",
      folderId: 7,
      files: [],
      draft: null,
      fallbackAgent: "codex@work",
    })
    expect(call.mock.calls[0][0]).toBe("git_generate_commit_message")
    expect(call.mock.calls[0][1].fallbackAgent).toBe("codex@work")
  })
})
