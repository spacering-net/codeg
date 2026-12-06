import { describe, expect, it } from "vitest"

import { selectMountedTabIds } from "./tab-keep-alive"

const base = {
  activeTabId: "t1" as string | null,
  groupOfTab: () => "g1",
  groupSelection: { g1: "t1" } as Record<string, string | undefined>,
  canTileGroup: () => false,
  recentTabOrder: [] as string[],
  limit: 4,
}

const ALL = ["t1", "t2", "t3", "t4", "t5", "t6", "t7"]

describe("selectMountedTabIds", () => {
  it("keeps the active tab and fills the rest of the budget in tab order", () => {
    const mounted = selectMountedTabIds({
      ...base,
      tabIds: ALL,
      visibleTabIds: new Set(ALL),
    })
    expect([...mounted]).toEqual(["t1", "t2", "t3", "t4"])
  })

  it("prefers recently activated tabs over plain tab order", () => {
    const mounted = selectMountedTabIds({
      ...base,
      tabIds: ALL,
      visibleTabIds: new Set(ALL),
      recentTabOrder: ["t1", "t5", "t6"],
    })
    expect([...mounted].sort()).toEqual(["t1", "t2", "t5", "t6"])
  })

  it("keeps only the newest entries when history exceeds the budget", () => {
    // Three background slots and a history older-to-newer must be walked
    // newest-first; reversing the walk would keep t1/t2 instead of t5/t3, and
    // dropping the budget check would mount all of them.
    const mounted = selectMountedTabIds({
      ...base,
      tabIds: ALL,
      visibleTabIds: new Set(ALL),
      activeTabId: "t4",
      groupSelection: { g1: "t4" },
      recentTabOrder: ["t4", "t6", "t5", "t3", "t2", "t1"],
    })
    expect([...mounted].sort()).toEqual(["t3", "t4", "t5", "t6"])
  })

  it("never unmounts a tab that is visible on screen", () => {
    // Four split groups: t1..t4 are each their group's selected tab, t5 is the
    // second member of a tiled g4, and t6/t7 are background tabs. On-screen
    // tabs exceed the limit of four, so the limit must give way.
    const mounted = selectMountedTabIds({
      ...base,
      tabIds: ALL,
      visibleTabIds: new Set(ALL),
      groupOfTab: (id) => (id === "t5" ? "g4" : `g${id.slice(1)}`),
      groupSelection: { g1: "t1", g2: "t2", g3: "t3", g4: "t4" },
      canTileGroup: (groupId) => groupId === "g4",
      // A background tab in history must not be added, and the on-screen five
      // must not be truncated to the limit.
      recentTabOrder: ["t6"],
    })
    for (const id of ["t1", "t2", "t3", "t4", "t5"]) {
      expect(mounted.has(id)).toBe(true)
    }
    expect(mounted.size).toBe(5)
  })

  it("ignores tabs outside the visible view (another folder)", () => {
    // Tabs following a folder: only the folder's own tabs may be mounted.
    const mounted = selectMountedTabIds({
      ...base,
      tabIds: ALL,
      visibleTabIds: new Set(["t1", "t2"]),
      groupSelection: { g1: "t1", g2: "t2" },
      recentTabOrder: ["t6", "t1"],
      limit: 2,
    })
    expect([...mounted].sort()).toEqual(["t1", "t2"])
  })

  it("leaves the budget unused rather than filling it from another view", () => {
    // Same folder scope with spare slots: the fill loop must stay inside the
    // visible view, not pull t3..t7 in just because there is room.
    const mounted = selectMountedTabIds({
      ...base,
      tabIds: ALL,
      visibleTabIds: new Set(["t5", "t6"]),
      groupSelection: {},
      limit: 4,
    })
    expect([...mounted].sort()).toEqual(["t5", "t6"])
  })

  it("mounts nothing for an empty view", () => {
    // An empty folder still has background tabs open elsewhere; treating the
    // empty set as "no filter" would mount them all.
    const mounted = selectMountedTabIds({
      ...base,
      tabIds: ALL,
      visibleTabIds: new Set(),
      groupSelection: {},
      limit: 4,
    })
    expect(mounted.size).toBe(0)
  })

  it("ignores an active tab that no longer exists", () => {
    const mounted = selectMountedTabIds({
      ...base,
      activeTabId: "gone",
      tabIds: ["t2", "t3"],
      visibleTabIds: new Set(["t2", "t3"]),
      groupSelection: {},
      limit: 1,
    })
    expect([...mounted]).toEqual(["t2"])
  })

  it("never unmounts a pinned tab, even past the limit", () => {
    // A pinned tab holds state a remount cannot restore (a running turn, a
    // queued message), so it survives even when the limit is already met.
    const mounted = selectMountedTabIds({
      ...base,
      tabIds: ALL,
      visibleTabIds: new Set(ALL),
      pinnedTabIds: new Set(["t6"]),
      limit: 1,
    })
    expect(mounted.has("t1")).toBe(true)
    expect(mounted.has("t6")).toBe(true)
    expect(mounted.size).toBe(2)
  })

  it("keeps a pinned tab mounted even outside the visible view", () => {
    // Another pane / another folder: its shell still renders (hidden), so a pin
    // there must survive too — the running turn's state is in that view.
    const mounted = selectMountedTabIds({
      ...base,
      tabIds: ALL,
      visibleTabIds: new Set(["t1"]),
      pinnedTabIds: new Set(["t6"]),
      limit: 4,
    })
    expect([...mounted].sort()).toEqual(["t1", "t6"])
  })
})
