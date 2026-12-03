import { describe, expect, it } from "vitest"
import {
  applyPluginTimelineChangeEvent,
  createTimelineSeqState,
  mergeTimelineListSnapshot,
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

  it("ignores stale out-of-order upserts with a lower monotonic seq (P1-7)", () => {
    const newer = makeItem({
      id: "review-1",
      data: { summary: "latest", status: "passed" },
      updatedAt: "2026-12-03T10:05:00Z",
      seq: 10,
    })

    // Out-of-order item with lower item-level seq must NOT overwrite newer data.
    const staleItemRes = applyPluginTimelineChangeEvent(
      [newer],
      {
        conversationId: 42,
        upserted: [
          makeItem({
            id: "review-1",
            data: { summary: "stale", status: "needs-changes" },
            updatedAt: "2026-12-03T10:04:00Z",
            seq: 8,
          }),
        ],
      },
      42
    )
    expect(staleItemRes.action).toBe("update")
    if (staleItemRes.action === "update") {
      expect(staleItemRes.data[0]?.data).toEqual({
        summary: "latest",
        status: "passed",
      })
      expect(staleItemRes.data[0]?.seq).toBe(10)
    }

    // Out-of-order batch with lower event-level seq must also be ignored.
    const staleEventRes = applyPluginTimelineChangeEvent(
      [newer],
      {
        conversationId: 42,
        seq: 9,
        upserted: [
          makeItem({
            id: "review-1",
            data: { summary: "stale-event" },
            updatedAt: "2026-12-03T10:04:30Z",
          }),
        ],
      },
      42
    )
    expect(staleEventRes.action).toBe("update")
    if (staleEventRes.action === "update") {
      expect(staleEventRes.data[0]?.data).toEqual({
        summary: "latest",
        status: "passed",
      })
    }

    // Higher seq advances normally.
    const nextRes = applyPluginTimelineChangeEvent(
      [newer],
      {
        conversationId: 42,
        seq: 11,
        upserted: [
          makeItem({
            id: "review-1",
            data: { summary: "v11", status: "passed" },
            updatedAt: "2026-12-03T10:06:00Z",
          }),
        ],
      },
      42
    )
    expect(nextRes.action).toBe("update")
    if (nextRes.action === "update") {
      expect(nextRes.data[0]?.data).toEqual({
        summary: "v11",
        status: "passed",
      })
      expect(nextRes.data[0]?.seq).toBe(11)
    }
  })

  it("raises minValidSeq barrier on fullReload: true so older out-of-order upserts cannot resurrect removed items (P1-7)", () => {
    const seqState = createTimelineSeqState()
    const reloadRes = applyPluginTimelineChangeEvent(
      [makeItem({ id: "removed-1", seq: 8 })],
      { conversationId: 42, fullReload: true, seq: 10 },
      42,
      seqState
    )
    expect(reloadRes).toEqual({ action: "reload" })
    expect(seqState.minValidSeq).toBe(10)

    // Out-of-order upsert with seq <= 10 MUST be dropped.
    const staleUpsert = applyPluginTimelineChangeEvent(
      [],
      {
        conversationId: 42,
        seq: 10,
        upserted: [
          makeItem({ id: "removed-1", seq: 9, data: { summary: "zombie" } }),
          makeItem({
            id: "boundary-1",
            seq: 10,
            data: { summary: "at-barrier" },
          }),
        ],
      },
      42,
      seqState
    )
    expect(staleUpsert).toEqual({ action: "update", data: [] })

    // Newer upsert with seq > 10 is accepted.
    const freshUpsert = applyPluginTimelineChangeEvent(
      [],
      {
        conversationId: 42,
        seq: 11,
        upserted: [
          makeItem({ id: "fresh-1", seq: 11, data: { summary: "fresh" } }),
        ],
      },
      42,
      seqState
    )
    expect(freshUpsert.action).toBe("update")
    if (freshUpsert.action === "update") {
      expect(freshUpsert.data).toHaveLength(1)
      expect(freshUpsert.data[0]?.id).toBe("fresh-1")
    }
  })

  it("preserves higher-seq upserts when a stale in-flight host_plugins_timeline_list snapshot resolves later (P1-7)", () => {
    const seqState = createTimelineSeqState()
    const initial = [
      makeItem({ id: "card-1", seq: 15, data: { summary: "v15" } }),
    ]

    // While a list snapshot (at seq 15) is in-flight, a newer seq 20 upsert arrives.
    const updated = applyPluginTimelineChangeEvent(
      initial,
      {
        conversationId: 42,
        seq: 20,
        upserted: [
          makeItem({ id: "card-1", seq: 20, data: { summary: "v20" } }),
          makeItem({ id: "card-2", seq: 20, data: { summary: "brand-new" } }),
        ],
      },
      42,
      seqState
    )
    expect(updated.action).toBe("update")
    const cachedAfterEvent = updated.action === "update" ? updated.data : []

    // Now the older in-flight list snapshot resolves with stale v15 for card-1 (and without card-2).
    const merged = mergeTimelineListSnapshot(
      cachedAfterEvent,
      [makeItem({ id: "card-1", seq: 15, data: { summary: "v15-stale" } })],
      42,
      seqState
    )

    expect(merged.map((item) => [item.id, item.seq, item.data])).toEqual([
      ["card-1", 20, { summary: "v20" }],
      ["card-2", 20, { summary: "brand-new" }],
    ])
  })

  it("clears older upserts on authoritative empty snapshot { items: [], seq: 8 } and discards stale snapshots with lower seq (P1-7)", () => {
    const seqState = createTimelineSeqState()

    // Before leaving the conversation, an incremental upsert at seq=5 was cached.
    const upserted = applyPluginTimelineChangeEvent(
      [],
      {
        conversationId: 42,
        seq: 5,
        upserted: [
          makeItem({ id: "orphan-card", seq: 5, data: { summary: "old" } }),
        ],
      },
      42,
      seqState
    )
    expect(upserted.action).toBe("update")
    const cached = upserted.action === "update" ? upserted.data : []
    expect(cached).toHaveLength(1)

    // Plugin is removed while away; returning yields authoritative empty snapshot { items: [], seq: 8 }.
    const afterEmptySnapshot = mergeTimelineListSnapshot(
      cached,
      { items: [], seq: 8 },
      42,
      seqState
    )
    expect(afterEmptySnapshot).toEqual([])
    expect(seqState.lastSnapshotSeq).toBe(8)
    expect(seqState.minValidSeq).toBe(8)

    // A delayed stale snapshot { items: [...], seq: 4 } arriving AFTER seq=8 MUST be discarded.
    const afterStaleSnapshot = mergeTimelineListSnapshot(
      afterEmptySnapshot,
      {
        items: [
          makeItem({ id: "stale-zombie", seq: 4, data: { summary: "zombie" } }),
        ],
        seq: 4,
      },
      42,
      seqState
    )
    expect(afterStaleSnapshot).toEqual([])
    expect(seqState.lastSnapshotSeq).toBe(8)
  })

  it("discards a delayed in-flight list snapshot whose seq is below fullReload minValidSeq (P1-7)", () => {
    const seqState = createTimelineSeqState()

    // Initial authoritative snapshot at seq=5.
    const initial = mergeTimelineListSnapshot(
      undefined,
      {
        items: [makeItem({ id: "card-5", seq: 5, data: { summary: "v5" } })],
        seq: 5,
      },
      42,
      seqState
    )
    expect(initial).toHaveLength(1)
    expect(seqState.lastSnapshotSeq).toBe(5)

    // fullReload(seq=8) advances minValidSeq=8 (e.g. plugin removed / reset at seq=8).
    const reloadRes = applyPluginTimelineChangeEvent(
      initial,
      { conversationId: 42, fullReload: true, seq: 8 },
      42,
      seqState
    )
    expect(reloadRes).toEqual({ action: "reload" })
    expect(seqState.minValidSeq).toBe(8)

    // A delayed in-flight list(seq=7) arrives after fullReload(seq=8):
    // 7 >= lastSnapshotSeq(5) BUT 7 < minValidSeq(8) -> MUST be discarded!
    const afterDelayedOldList = mergeTimelineListSnapshot(
      initial,
      {
        items: [
          makeItem({ id: "stale-row-7", seq: 7, data: { summary: "stale-7" } }),
        ],
        seq: 7,
      },
      42,
      seqState
    )
    expect(afterDelayedOldList).toEqual(initial)
    expect(afterDelayedOldList.some((i) => i.id === "stale-row-7")).toBe(false)
    expect(seqState.lastSnapshotSeq).toBe(5)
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
