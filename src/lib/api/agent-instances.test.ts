import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  AGENT_INSTANCES_CHANGED_EVENT,
  createAgentInstance,
  deleteAgentInstance,
  getAgentAccountModes,
  getAgentInstanceEnv,
  getAutoSwitchOnLimit,
  listAgentInstances,
  repairAgentInstanceSharing,
  setAgentBackupOrder,
  setAutoSwitchOnLimit,
  updateAgentInstance,
} from "./agent-instances"

const { call } = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call }),
}))

describe("agent instance calls", () => {
  beforeEach(() => call.mockReset().mockResolvedValue(undefined))

  it("lists live accounts unless asked for deleted ones", async () => {
    call.mockResolvedValueOnce([{ id: "codex", name: "Codex CLI" }])
    await expect(listAgentInstances()).resolves.toEqual([
      { id: "codex", name: "Codex CLI" },
    ])
    await listAgentInstances({ includeRemoved: true })
    expect(call.mock.calls).toEqual([
      ["agent_instances_list", { includeRemoved: false }],
      ["agent_instances_list", { includeRemoved: true }],
    ])
  })

  it("sends create and update inputs whole", async () => {
    await createAgentInstance({
      kind: "codex",
      slug: "work",
      name: "Work",
      accountMode: "share_history",
      shareWith: "codex",
    })
    await updateAgentInstance("codex@work", { color: null, useAsBackup: false })
    expect(call.mock.calls).toEqual([
      [
        "agent_instances_create",
        {
          input: {
            kind: "codex",
            slug: "work",
            name: "Work",
            accountMode: "share_history",
            shareWith: "codex",
          },
        },
      ],
      [
        "agent_instances_update",
        { id: "codex@work", patch: { color: null, useAsBackup: false } },
      ],
    ])
  })

  it("orders and deletes by id", async () => {
    await setAgentBackupOrder("codex", ["codex@work", "codex"])
    await deleteAgentInstance("codex@work")
    expect(call.mock.calls).toEqual([
      [
        "agent_instances_set_backup_order",
        { kind: "codex", ids: ["codex@work", "codex"] },
      ],
      ["agent_instances_delete", { id: "codex@work" }],
    ])
  })

  it("repairs a shared folder by id", async () => {
    await expect(repairAgentInstanceSharing("codex@work")).resolves.toBe(
      undefined
    )
    expect(call.mock.calls).toEqual([
      ["agent_instances_repair_sharing", { id: "codex@work" }],
    ])
  })

  it("names the backend's instances-changed event", () => {
    expect(AGENT_INSTANCES_CHANGED_EVENT).toBe("agent-instances-changed")
  })

  it("reads an account's env by id", async () => {
    call.mockResolvedValueOnce({ OPENAI_API_KEY: "sk-work" })
    await expect(getAgentInstanceEnv("codex@work")).resolves.toEqual({
      OPENAI_API_KEY: "sk-work",
    })
    expect(call.mock.calls).toEqual([
      ["agent_instances_get_env", { id: "codex@work" }],
    ])
  })

  it("reads a kind's account modes", async () => {
    call.mockResolvedValueOnce(["separate_folder", "preset"])
    await expect(getAgentAccountModes("claude_code")).resolves.toEqual([
      "separate_folder",
      "preset",
    ])
    expect(call.mock.calls).toEqual([
      ["agent_instances_account_modes", { kind: "claude_code" }],
    ])
  })

  it("reads and sets the auto-switch setting", async () => {
    call.mockResolvedValueOnce(true)
    await expect(getAutoSwitchOnLimit()).resolves.toBe(true)
    await setAutoSwitchOnLimit(false)
    expect(call.mock.calls).toEqual([
      ["agent_instances_get_auto_switch"],
      ["agent_instances_set_auto_switch", { on: false }],
    ])
  })
})
