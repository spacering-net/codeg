/**
 * Which conversation tabs keep their content mounted.
 *
 * Background tabs stay in the DOM and are only `visibility: hidden`, so every
 * mounted panel still takes part in whole-page style recalculation and
 * compositing on each switch — the cost grows with the mounted node count
 * (measured: 5 mounted tabs ≈ 71 ms first frame per switch, 2 ≈ 16 ms). The
 * tabs actually on screen must stay mounted; the remaining budget goes to the
 * most recently activated background tabs so the common back-and-forth stays
 * instant. Everything else is unmounted and re-mounts on return (the session
 * itself is kept alive elsewhere; drafts live in localStorage).
 */
export interface MountedTabInput {
  /** Every open tab id, in render order. */
  tabIds: readonly string[]
  /** Tabs belonging to the view on screen (folder scope when tabs follow the
   *  folder). Broader than "visible": only the selected / tiled ones show. */
  visibleTabIds: ReadonlySet<string>
  activeTabId: string | null
  groupOfTab: (tabId: string) => string
  groupSelection: Record<string, string | undefined>
  /** Whether the group is really tiled right now. Must match the renderer's
   *  own `canTile`: a group can hold a tiling preference while tiling is
   *  disabled (mobile, focused island, single-tab group), and then only its
   *  selected tab is on screen. */
  canTileGroup: (groupId: string) => boolean
  /** Most recently activated tab ids, newest first. */
  recentTabOrder: readonly string[]
  /** Tabs with activity that lives only in their mounted view (a running turn,
   *  a queued message, an in-flight upload, an unsaved message edit). They are
   *  mounted regardless of the limit — unmounting them loses that state. */
  pinnedTabIds?: ReadonlySet<string>
  /** How many tabs may stay mounted. On-screen tabs can exceed this. */
  limit: number
}

export function selectMountedTabIds(input: MountedTabInput): Set<string> {
  const {
    tabIds,
    visibleTabIds,
    activeTabId,
    groupOfTab,
    groupSelection,
    canTileGroup,
    recentTabOrder,
    pinnedTabIds,
    limit,
  } = input
  const mounted = new Set<string>()
  // Only tabs of the view on screen are candidates — with tabs following a
  // folder, another folder's tabs live in hidden shells. A pinned tab is the
  // exception: its shell is still rendered (just hidden), and unmounting it
  // loses state a remount cannot restore, so it stays a candidate even off-view.
  const live = new Set(
    tabIds.filter((id) => visibleTabIds.has(id) || pinnedTabIds?.has(id))
  )
  // Pins are never dropped, and unlike the budget they are not capped.
  if (pinnedTabIds) {
    for (const id of pinnedTabIds) {
      if (live.has(id)) mounted.add(id)
    }
  }
  // On-screen: every member of a tiled group, the selected tab of a normal
  // one. The active tab is always included even if a selection write lags.
  if (activeTabId && live.has(activeTabId)) mounted.add(activeTabId)
  for (const id of live) {
    const groupId = groupOfTab(id)
    if (canTileGroup(groupId) || groupSelection[groupId] === id) {
      mounted.add(id)
    }
  }
  // A tiled group can be larger than the limit; never unmount what is shown.
  const budget = Math.max(limit, mounted.size)
  if (mounted.size >= budget) return mounted
  for (const id of recentTabOrder) {
    if (mounted.size >= budget) break
    if (live.has(id)) mounted.add(id)
  }
  // First paint has no switch history yet — fill the rest in tab order.
  for (const id of tabIds) {
    if (mounted.size >= budget) break
    if (live.has(id)) mounted.add(id)
  }
  return mounted
}
