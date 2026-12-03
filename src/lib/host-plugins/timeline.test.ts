import { describe, expect, it } from "vitest"
import {
  applyPluginTimelineChangeEvent,
  prepareTimelineTransformItem,
  resolvePluginTimelineRenderer,
  selectPluginTimelineRenderers,
  selectPluginTimelineTransformers,
  validateTimelineTransformResult,
  type InstalledPlugin,
  type PluginTimelineItem,
} from "./index"

function makeTimelinePlugin(
  overrides: Partial<InstalledPlugin["manifest"]> & { enabled?: boolean } = {}
): InstalledPlugin {
  const { enabled = true, ...manifestOverrides } = overrides
  return {
    enabled,
    manifest: {
      id: "codeg.timeline-demo",
      name: "Timeline Demo",
      version: "1.0.0",
      client: { entry: "card.html" },
      server: {
        entry: "server.mjs",
        methods: ["transform-tool", "transform-msg"],
      },
      contributes: {
        workspacePanels: [],
        commands: [],
        hooks: [],
        timelineRenderers: [
          {
            kind: "card",
            version: 1,
            title: "Result Card",
            titleTranslations: { "zh-CN": "结果卡片" },
          },
        ],
        timelineTransformers: [
          {
            id: "exact-and-prefix",
            itemType: "tool_call",
            toolNames: ["bash"],
            toolNamePrefixes: ["mcp__github__", "mcp__linear__"],
            rendererKind: "card",
            rendererVersion: 1,
            method: "transform-tool",
          },
          {
            id: "assistant-msg",
            itemType: "assistant_message",
            rendererKind: "card",
            rendererVersion: 1,
            method: "transform-msg",
          },
        ],
      },
      ...manifestOverrides,
    },
  }
}

function makeItem(
  overrides: Partial<PluginTimelineItem> = {}
): PluginTimelineItem {
  return {
    id: "item-1",
    pluginId: "codeg.timeline-demo",
    conversationId: 42,
    kind: "card",
    version: 1,
    data: { ok: true },
    updatedAt: "2026-12-03T10:00:00Z",
    ...overrides,
  }
}

describe("host-plugins timeline selectors & P0-9 toolNamePrefixes", () => {
  it("resolves timeline renderers and localizes titles", () => {
    const plugin = makeTimelinePlugin()
    expect(selectPluginTimelineRenderers([plugin], "zh-CN")).toEqual([
      {
        key: "codeg.timeline-demo:card@1",
        pluginId: "codeg.timeline-demo",
        pluginName: "Timeline Demo",
        kind: "card",
        version: 1,
        title: "结果卡片",
      },
    ])
    expect(
      resolvePluginTimelineRenderer(
        [plugin],
        "codeg.timeline-demo",
        "card",
        1,
        "en"
      )?.title
    ).toBe("Result Card")
    expect(
      resolvePluginTimelineRenderer(
        [plugin],
        "codeg.timeline-demo",
        "card",
        2,
        "en"
      )
    ).toBeNull()
  })

  it("matches tool_call transformers by exact toolNames OR toolNamePrefixes", () => {
    const plugin = makeTimelinePlugin()
    expect(
      selectPluginTimelineTransformers([plugin], "tool_call", "bash", "en")
    ).toHaveLength(1)
    expect(
      selectPluginTimelineTransformers(
        [plugin],
        "tool_call",
        "mcp__github__create_pr",
        "en"
      )
    ).toHaveLength(1)
    expect(
      selectPluginTimelineTransformers(
        [plugin],
        "tool_call",
        "mcp__slack__post_message",
        "en"
      )
    ).toHaveLength(0)

    // Rejects toolNamePrefixes on assistant_message
    const invalidPrefixOnAssistant = makeTimelinePlugin({
      contributes: {
        workspacePanels: [],
        commands: [],
        hooks: [],
        timelineRenderers: [{ kind: "card", version: 1, title: "Card" }],
        timelineTransformers: [
          {
            id: "bad-assistant",
            itemType: "assistant_message",
            toolNamePrefixes: ["mcp__"],
            rendererKind: "card",
            rendererVersion: 1,
            method: "transform-msg",
          } as unknown as NonNullable<
            InstalledPlugin["manifest"]["contributes"]["timelineTransformers"]
          >[number],
        ],
      },
    })
    expect(
      selectPluginTimelineTransformers(
        [invalidPrefixOnAssistant],
        "assistant_message",
        undefined,
        "en"
      )
    ).toHaveLength(0)
  })
})

describe("applyPluginTimelineChangeEvent (P1-6 incremental updates)", () => {
  it("merges upserted items and removes removedIds without triggering reload", () => {
    const initial = [
      makeItem({ id: "a", updatedAt: "2026-12-03T10:00:00Z" }),
      makeItem({ id: "b", updatedAt: "2026-12-03T10:01:00Z" }),
    ]

    const updatedB = makeItem({
      id: "b",
      data: { ok: "updated" },
      updatedAt: "2026-12-03T10:03:00Z",
    })
    const addedC = makeItem({ id: "c", updatedAt: "2026-12-03T10:02:00Z" })

    const res = applyPluginTimelineChangeEvent(
      initial,
      {
        conversationId: 42,
        upserted: [updatedB, addedC],
        removedIds: ["a"],
      },
      42
    )
    expect(res.action).toBe("update")
    if (res.action === "update") {
      expect(res.data.map((item) => item.id)).toEqual(["c", "b"])
      expect(res.data[1].data).toEqual({ ok: "updated" })
    }
  })

  it("reloads on fullReload, numeric compatibility payload, or null conversationId, and ignores other conversations", () => {
    const initial = [makeItem()]
    expect(
      applyPluginTimelineChangeEvent(
        initial,
        { conversationId: 42, fullReload: true },
        42
      )
    ).toEqual({ action: "reload" })
    expect(applyPluginTimelineChangeEvent(initial, 42, 42)).toEqual({
      action: "reload",
    })
    expect(applyPluginTimelineChangeEvent(initial, 99, 42)).toEqual({
      action: "ignore",
    })
    expect(
      applyPluginTimelineChangeEvent(
        initial,
        { conversationId: null, pluginId: "codeg.timeline-demo", item: null },
        42
      )
    ).toEqual({ action: "reload" })
    expect(
      applyPluginTimelineChangeEvent(
        undefined,
        { conversationId: 42, upserted: [makeItem()] },
        42
      )
    ).toEqual({ action: "reload" })
  })
})

describe("timeline transform validation and payload sizing", () => {
  it("normalizes null/undefined to keep, validates replace items, and truncates oversized rawOutput keeping tail", () => {
    expect(validateTimelineTransformResult(null, "card", 1)).toEqual({
      action: "keep",
    })
    expect(validateTimelineTransformResult(undefined, "card", 1)).toEqual({
      action: "keep",
    })
    expect(
      validateTimelineTransformResult({ action: "omit" }, "card", 1)
    ).toEqual({
      action: "omit",
    })
    expect(
      validateTimelineTransformResult(
        {
          action: "replace",
          items: [{ id: "summary", kind: "card", version: 1, data: { x: 1 } }],
        },
        "card",
        1
      )
    ).toEqual({
      action: "replace",
      items: [{ id: "summary", kind: "card", version: 1, data: { x: 1 } }],
    })
    expect(() =>
      validateTimelineTransformResult(
        {
          action: "replace",
          items: [{ kind: "wrong", version: 1, data: {} }],
        },
        "card",
        1
      )
    ).toThrow()

    const hugeOutput = `${"x".repeat(70_000)}\ntest result: ok. 7 passed; 0 failed;`
    const prepared = prepareTimelineTransformItem({
      id: "tc-1",
      toolName: "bash",
      rawOutput: hugeOutput,
    })
    expect(prepared).not.toBeNull()
    expect(String(prepared?.rawOutput)).toContain(
      "test result: ok. 7 passed; 0 failed;"
    )
  })
})
