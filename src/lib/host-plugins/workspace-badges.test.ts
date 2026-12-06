// @vitest-environment jsdom
import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import React from "react"
import { act, cleanup, render } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import type { Transport } from "@/lib/transport"
import {
  MAX_PLUGIN_WORKSPACE_ROW_BADGES,
  MAX_WORKSPACE_ROW_BADGE_INPUT_BYTES,
  MAX_WORKSPACE_ROW_BADGE_LABEL_CHARS,
  WORKSPACE_ROW_BADGE_BATCH_SIZE,
  WORKSPACE_ROW_BADGE_DEBOUNCE_MS,
  WORKSPACE_ROW_BADGE_MAX_CONCURRENCY,
  WORKSPACE_ROW_BADGE_TONES,
  __resetHostScopeForTests,
  buildWorkspaceRowBadgeInputs,
  chunkWorkspaceRowBadgeInputs,
  parseWorkspaceRowBadgeResults,
  parseWorkspaceRowBadgeTone,
  pluginWorkspaceRowBadgeKey,
  sanitizeWorkspaceRowBadgeLabel,
  selectPluginWorkspaceRowBadges,
  useWorkspaceRowBadges,
  type InstalledPlugin,
  type ResolvedWorkspaceRowBadge,
  type WorkspaceRowBadgeInputItem,
} from "./index"

const transportCtl = vi.hoisted(() => {
  const listeners = new Set<() => void>()
  return {
    current: null as Transport | null,
    listeners,
    emitChange() {
      for (const fn of [...listeners]) fn()
    },
  }
})

vi.mock("@/lib/transport", () => ({
  getActiveRemoteConnectionId: () => null,
  subscribeTransportChange: (listener: () => void) => {
    transportCtl.listeners.add(listener)
    return () => {
      transportCtl.listeners.delete(listener)
    }
  },
  getTransport: () => {
    if (!transportCtl.current) throw new Error("mock transport not configured")
    return transportCtl.current
  },
}))

describe("workspace row badges manifest selection, validation, and batching", () => {
  it("loads and localizes examples/plugins/workspace-row-badges", () => {
    const manifestPath = resolve(
      process.cwd(),
      "examples/plugins/workspace-row-badges/codeg-plugin.json"
    )
    const manifest = JSON.parse(
      readFileSync(manifestPath, "utf8")
    ) as InstalledPlugin["manifest"]
    const plugin: InstalledPlugin = { enabled: true, manifest }

    expect(selectPluginWorkspaceRowBadges([plugin], "en")).toEqual([
      {
        key: pluginWorkspaceRowBadgeKey(
          "codeg.workspace-row-badges",
          "worktree"
        ),
        pluginId: "codeg.workspace-row-badges",
        pluginName: "Workspace Row Badges",
        id: "worktree",
        title: "Git worktree",
        method: "worktree-badges",
      },
    ])
    expect(selectPluginWorkspaceRowBadges([plugin], "es")[0]?.title).toBe(
      "Árbol de trabajo de Git"
    )
  })

  it("selects enabled badges only for declared server methods and caps at 16 per plugin", () => {
    expect(MAX_PLUGIN_WORKSPACE_ROW_BADGES).toBe(16)
    expect(MAX_WORKSPACE_ROW_BADGE_LABEL_CHARS).toBe(32)
    expect(WORKSPACE_ROW_BADGE_BATCH_SIZE).toBe(64)
    expect(MAX_WORKSPACE_ROW_BADGE_INPUT_BYTES).toBe(64 * 1024)
    expect(WORKSPACE_ROW_BADGE_MAX_CONCURRENCY).toBe(2)
    expect(WORKSPACE_ROW_BADGE_DEBOUNCE_MS).toBe(150)
    expect(WORKSPACE_ROW_BADGE_TONES).toEqual([
      "muted",
      "success",
      "warning",
      "danger",
      "info",
    ])

    const plugin: InstalledPlugin = {
      enabled: true,
      manifest: {
        id: "acme.badges",
        name: "Acme Badges",
        version: "1.0.0",
        server: { entry: "badges.mjs", methods: ["ok"] },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
          workspaceBadges: [
            { id: "undeclared", title: "Bad", method: "missing" },
            ...Array.from({ length: 20 }, (_, i) => ({
              id: `b-${i + 1}`,
              title: `Badge ${i + 1}`,
              method: "ok",
            })),
          ],
        },
      },
    }

    const selected = selectPluginWorkspaceRowBadges([plugin], "en")
    expect(selected).toHaveLength(16)
    expect(selected[0]?.id).toBe("b-1")

    // Legacy alias workspaceRowBadges remains supported as fallback, while canonical
    // workspaceBadges takes precedence when both are present.
    const legacyFallback: InstalledPlugin = {
      enabled: true,
      manifest: {
        id: "acme.legacy-badges",
        name: "Legacy",
        version: "1.0.0",
        server: { entry: "badges.mjs", methods: ["ok"] },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
          workspaceRowBadges: [{ id: "legacy", title: "Legacy", method: "ok" }],
        },
      },
    }
    expect(
      selectPluginWorkspaceRowBadges([legacyFallback], "en").map((b) => b.id)
    ).toEqual(["legacy"])
  })

  it("sanitizes labels, parses tones, filters results, builds inputs, and chunks by count and UTF-8 bytes", () => {
    expect(sanitizeWorkspaceRowBadgeLabel("Git")).toBe("Git")
    expect(sanitizeWorkspaceRowBadgeLabel("")).toBeNull()
    expect(sanitizeWorkspaceRowBadgeLabel(" padded")).toBeNull()
    expect(sanitizeWorkspaceRowBadgeLabel("line\nbreak")).toBeNull()
    expect(sanitizeWorkspaceRowBadgeLabel("bidi\u202Etext")).toBeNull()
    expect(sanitizeWorkspaceRowBadgeLabel("a".repeat(33))).toBeNull()

    expect(parseWorkspaceRowBadgeTone(undefined)).toBe("muted")
    expect(parseWorkspaceRowBadgeTone("info")).toBe("info")
    expect(parseWorkspaceRowBadgeTone("invalid")).toBeNull()

    const parsed = parseWorkspaceRowBadgeResults(
      [
        { folderId: 1, label: "Git", tone: "info" },
        { folderId: 1, label: "Dup", tone: "warning" },
        { folderId: 2, label: "Unrequested", tone: "info" },
        { folderId: 3, label: "Bad\u0000Label" },
        { folderId: 4, label: "OK" },
      ],
      new Set([1, 3, 4])
    )
    expect(parsed.get(1)).toEqual({ label: "Git", tone: "info" })
    expect(parsed.has(2)).toBe(false)
    expect(parsed.has(3)).toBe(false)
    expect(parsed.get(4)).toEqual({ label: "OK", tone: "muted" })

    const inputs = buildWorkspaceRowBadgeInputs(
      [
        { id: 1, parent_id: null, git_branch: "old" },
        { id: 2, parent_id: 1, git_branch: "feat" },
        { id: 3, kind: "chat" },
      ],
      new Map([[1, "main"]])
    )
    expect(inputs).toEqual([
      { folderId: 1, parentFolderId: null, branch: "main" },
      { folderId: 2, parentFolderId: 1, branch: "feat" },
    ])

    const oversized: WorkspaceRowBadgeInputItem = {
      folderId: 9,
      parentFolderId: null,
      branch: "b".repeat(70_000),
    }
    const chunks = chunkWorkspaceRowBadgeInputs([oversized], { locale: "en" })
    expect(chunks).toEqual([
      [{ folderId: 9, parentFolderId: null, branch: null }],
    ])
  })
})

describe("useWorkspaceRowBadges P2-4 debounce & reference reuse", () => {
  beforeEach(() => {
    vi.useFakeTimers()
    __resetHostScopeForTests()
    transportCtl.current = null
    transportCtl.listeners.clear()
  })

  afterEach(() => {
    cleanup()
    vi.useRealTimers()
    __resetHostScopeForTests()
    transportCtl.current = null
    transportCtl.listeners.clear()
  })

  it("debounces rapid workspaceSignature changes within 150ms into a single batched RPC and reuses unchanged per-folder badge references", async () => {
    const plugin: InstalledPlugin = {
      enabled: true,
      manifest: {
        id: "codeg.badges",
        name: "Badges",
        version: "1.0.0",
        server: { entry: "badges.mjs", methods: ["get-badges"] },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
          workspaceBadges: [
            { id: "status", title: "Status", method: "get-badges" },
          ],
        },
      },
    }

    let badgeCallCount = 0
    let folder2Label = "Init"
    const callMock = vi.fn(async (method: string, params?: unknown) => {
      if (method === "host_plugins_list") return [plugin]
      if (method === "host_plugins_call") {
        badgeCallCount += 1
        const input = (
          params as { input: { workspaces: WorkspaceRowBadgeInputItem[] } }
        ).input
        return input.workspaces.map((ws) => ({
          folderId: ws.folderId,
          label:
            ws.folderId === 1
              ? "Stable"
              : `${folder2Label}:${ws.branch ?? "none"}`,
          tone: "info",
        }))
      }
      return null
    })

    transportCtl.current = {
      isDesktop: () => false,
      call: callMock as Transport["call"],
      subscribe: async () => () => {},
      onReconnect: () => () => {},
    }

    const snapshots: ReadonlyMap<
      number,
      readonly ResolvedWorkspaceRowBadge[]
    >[] = []

    function Harness({
      workspaces,
    }: {
      workspaces: WorkspaceRowBadgeInputItem[]
    }) {
      const badges = useWorkspaceRowBadges(workspaces, "en")
      snapshots.push(badges)
      return null
    }

    // Cold-start sequence: folders mount with null branches, then Git HEAD
    // resolves for repo 1 and repo 2 within 50ms (< 150ms debounce window).
    const { rerender } = render(
      React.createElement(Harness, {
        workspaces: [
          { folderId: 1, parentFolderId: null, branch: null },
          { folderId: 2, parentFolderId: 1, branch: null },
        ],
      })
    )

    await act(async () => {
      await Promise.resolve()
    })
    expect(badgeCallCount).toBe(0)

    await act(async () => {
      vi.advanceTimersByTime(40)
    })
    rerender(
      React.createElement(Harness, {
        workspaces: [
          { folderId: 1, parentFolderId: null, branch: "main" },
          { folderId: 2, parentFolderId: 1, branch: null },
        ],
      })
    )

    await act(async () => {
      vi.advanceTimersByTime(40)
    })
    rerender(
      React.createElement(Harness, {
        workspaces: [
          { folderId: 1, parentFolderId: null, branch: "main" },
          { folderId: 2, parentFolderId: 1, branch: "feat/a" },
        ],
      })
    )

    // Still inside debounce window -> zero badge RPCs fired yet.
    expect(badgeCallCount).toBe(0)

    await act(async () => {
      vi.advanceTimersByTime(WORKSPACE_ROW_BADGE_DEBOUNCE_MS)
      await Promise.resolve()
      await Promise.resolve()
    })

    // All three cold-start updates coalesced into a SINGLE batched RPC.
    expect(badgeCallCount).toBe(1)
    const firstMap = snapshots[snapshots.length - 1]
    const folder1BadgesBefore = firstMap.get(1)
    const folder2BadgesBefore = firstMap.get(2)
    expect(folder1BadgesBefore?.[0]?.label).toBe("Stable")
    expect(folder2BadgesBefore?.[0]?.label).toBe("Init:feat/a")

    // Now folder 2's branch changes while folder 1's badge stays identical.
    folder2Label = "Updated"
    rerender(
      React.createElement(Harness, {
        workspaces: [
          { folderId: 1, parentFolderId: null, branch: "main" },
          { folderId: 2, parentFolderId: 1, branch: "feat/b" },
        ],
      })
    )

    await act(async () => {
      vi.advanceTimersByTime(WORKSPACE_ROW_BADGE_DEBOUNCE_MS)
      await Promise.resolve()
      await Promise.resolve()
    })

    expect(badgeCallCount).toBe(2)
    const secondMap = snapshots[snapshots.length - 1]
    expect(secondMap.get(2)?.[0]?.label).toBe("Updated:feat/b")
    // Unchanged folder 1 preserves exact array and badge object references!
    expect(secondMap.get(1)).toBe(folder1BadgesBefore)
    expect(secondMap.get(1)?.[0]).toBe(folder1BadgesBefore?.[0])
  })
})
