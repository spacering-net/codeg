import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  addBuiltInSource,
  addFoundSource,
  addKeySource,
  addLoginSource,
  addProviderSource,
  cancelAddSource,
  changeTerminalSource,
  finishAddSource,
  getRemoveImpact,
  getSourceEnv,
  listBuiltInProviders,
  listSources,
  listUpgradeNotes,
  previewSource,
  removeSource,
  reorderSources,
  repairSourceSharing,
  saveSourceAsProvider,
  setSourcePolicy,
  signOutSource,
  updateSource,
  upgradeNoteSeen,
} from "./sources"

const { call } = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call }),
}))

const POLICY = {
  new_session: "in_order",
  when_out: "ask",
  once_back: "stay",
  background: { type: "as_new_sessions" },
} as const

describe("source calls", () => {
  beforeEach(() => call.mockReset().mockResolvedValue(undefined))

  it("lists every agent's, or one's, and reads an outcome it doesn't know", async () => {
    const codex = { kind: "codex", policy: POLICY, sources: [], add: {} }
    call.mockResolvedValueOnce([
      { ...codex, next: { type: "a_later_kind", instance: "codex" } },
    ])
    await expect(listSources()).resolves.toEqual([
      { ...codex, next: { type: "unknown" } },
    ])
    call.mockResolvedValueOnce([])
    await listSources("codex")
    expect(call.mock.calls).toEqual([
      ["sources_list", { kind: null }],
      ["sources_list", { kind: "codex" }],
    ])
  })

  it("previews with a folder or without", async () => {
    call.mockResolvedValueOnce({ type: "no_source", why: { type: "new" } })
    await expect(previewSource("codex", 7)).resolves.toEqual({
      type: "no_source",
      why: { type: "other" },
    })
    await previewSource("codex")
    expect(call.mock.calls).toEqual([
      ["source_preview", { kind: "codex", folderId: 7 }],
      ["source_preview", { kind: "codex", folderId: null }],
    ])
  })

  it("sends each way of adding one", async () => {
    await addFoundSource("codex", "login")
    await addLoginSource({ kind: "codex", name: "Work" })
    await finishAddSource("codex@work")
    await cancelAddSource("codex@work")
    await addKeySource({ kind: "grok", env: { XAI_API_KEY: "" } })
    const targets = [
      { kind: "codex", protocol: "openai_responses" as const, model: "glm" },
    ]
    await addProviderSource({ providerId: 3, targets })
    await listBuiltInProviders("pi")
    await addBuiltInSource({ kind: "pi", nativeProvider: "zai" })
    expect(call.mock.calls).toEqual([
      ["source_add_found", { kind: "codex", which: "login" }],
      ["source_add_login", { input: { kind: "codex", name: "Work" } }],
      ["source_add_finish", { id: "codex@work" }],
      ["source_add_cancel", { id: "codex@work" }],
      ["source_add_key", { input: { kind: "grok", env: { XAI_API_KEY: "" } } }],
      ["source_add_provider", { input: { providerId: 3, targets } }],
      ["source_built_in_providers", { kind: "pi" }, { timeoutMs: 100_000 }],
      ["source_add_built_in", { input: { kind: "pi", nativeProvider: "zai" } }],
    ])
  })

  it("changes, orders and removes by id", async () => {
    await updateSource("codex@work", { color: null, autoUse: false })
    await reorderSources("codex", ["codex@work", "codex"])
    await getRemoveImpact("codex@work")
    await removeSource("codex@work")
    await removeSource("codex@work", true)
    await getSourceEnv("codex@work")
    await repairSourceSharing("codex@work")
    await signOutSource("codex@work")
    await setSourcePolicy("codex", POLICY)
    await saveSourceAsProvider("codex")
    expect(call.mock.calls).toEqual([
      [
        "source_update",
        { id: "codex@work", patch: { color: null, autoUse: false } },
      ],
      ["sources_reorder", { kind: "codex", ids: ["codex@work", "codex"] }],
      ["source_remove_impact", { id: "codex@work" }],
      ["source_remove", { id: "codex@work", signOut: false }],
      ["source_remove", { id: "codex@work", signOut: true }],
      ["source_get_env", { id: "codex@work" }],
      ["source_repair_sharing", { id: "codex@work" }],
      ["agent_auth_sign_out", { instance: "codex@work" }],
      ["source_policy_set", { kind: "codex", policy: POLICY }],
      ["source_save_as_provider", { kind: "codex" }],
    ])
  })

  it("asks what the terminal's change would be, or makes it", async () => {
    await changeTerminalSource("codex@work", false)
    await changeTerminalSource("codex@work", true)
    expect(call.mock.calls).toEqual([
      ["source_use_in_terminal", { id: "codex@work", confirm: false }],
      ["source_use_in_terminal", { id: "codex@work", confirm: true }],
    ])
  })

  it("reads and settles the upgrade notes", async () => {
    await listUpgradeNotes()
    await upgradeNoteSeen("gemini")
    expect(call.mock.calls).toEqual([
      ["source_upgrade_notes"],
      ["source_upgrade_note_seen", { kind: "gemini" }],
    ])
  })
})
