import { describe, expect, it } from "vitest"

import { selectMountedTabIds } from "./tab-keep-alive"

const base = {
  activeTabId: "t1" as string | null,
  groupOfTab: () => "g1",
  groupSelection: { g1: "t1" } as Record<string, string | undefined>,
  tileByGroup: {} as Record<string, boolean | undefined>,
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
      tileByGroup: { g4: true },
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
})
