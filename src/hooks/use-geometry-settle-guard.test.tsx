import { describe, expect, it, vi } from "vitest"
import { act, render } from "@testing-library/react"
import { useLayoutEffect, useRef } from "react"
import {
  Panel,
  PanelGroup,
  PanelResizeHandle,
  type ImperativePanelGroupHandle,
} from "react-resizable-panels"

import { useGeometrySettleGuard } from "./use-geometry-settle-guard"

// Vitest resolves the package's `node` build, which leaves out the panels'
// registration (no layout at all on a server); the app runs the browser build,
// and the re-clamp under test only exists there.
vi.mock("react-resizable-panels", () => {
  const browserBuild = new URL(
    "../../node_modules/react-resizable-panels/dist/react-resizable-panels.browser.esm.js",
    import.meta.url
  ).pathname
  return import(/* @vite-ignore */ browserBuild)
})

type Report = { layout: number[]; settled: boolean }

/**
 * The workspace shell's shape: a px minimum turned into a percentage of the
 * geometry, the layout re-applied from the owner's layout effect, and an
 * onLayout that only persists once the geometry has settled. A new geometry
 * makes the Panel re-clamp from its own layout effect, through the onLayout of
 * the previous render — the report the guard has to catch.
 */
function Shell({
  geometry,
  reports,
  groupRef,
}: {
  geometry: number
  reports: Report[]
  groupRef: { current: ImperativePanelGroupHandle | null }
}) {
  const guard = useGeometrySettleGuard(geometry)
  const minPercent = (100 / geometry) * 100
  const innerRef = useRef<ImperativePanelGroupHandle | null>(null)

  useLayoutEffect(() => {
    groupRef.current = innerRef.current
    innerRef.current?.setLayout([minPercent, 100 - minPercent])
    guard.markApplied()
  }, [groupRef, guard, minPercent])

  return (
    <PanelGroup
      ref={innerRef}
      direction="horizontal"
      onLayout={(layout) =>
        reports.push({ layout: [...layout], settled: guard.isSettled() })
      }
    >
      <Panel
        id="side"
        order={1}
        minSize={minPercent}
        defaultSize={minPercent}
      />
      <PanelResizeHandle />
      <Panel id="center" order={2} />
    </PanelGroup>
  )
}

describe("useGeometrySettleGuard", () => {
  it("reports the re-clamp after a geometry change as unsettled", () => {
    const reports: Report[] = []
    const groupRef: { current: ImperativePanelGroupHandle | null } = {
      current: null,
    }
    const { rerender } = render(
      <Shell geometry={1000} reports={reports} groupRef={groupRef} />
    )

    reports.length = 0
    // The panels lose half their px: the side's 100px minimum goes from 10%
    // to 20%, and the Panel re-clamps the 10% it holds.
    rerender(<Shell geometry={500} reports={reports} groupRef={groupRef} />)

    expect(reports.length).toBeGreaterThan(0)
    expect(reports.every((report) => !report.settled)).toBe(true)

    // A resize after the owner re-applied the layout is the user's again.
    reports.length = 0
    act(() => {
      groupRef.current?.setLayout([40, 60])
    })
    expect(reports).toEqual([{ layout: [40, 60], settled: true }])
  })

  it("stays settled while the geometry is unchanged", () => {
    const reports: Report[] = []
    const groupRef: { current: ImperativePanelGroupHandle | null } = {
      current: null,
    }
    const { rerender } = render(
      <Shell geometry={1000} reports={reports} groupRef={groupRef} />
    )
    rerender(<Shell geometry={1000} reports={reports} groupRef={groupRef} />)

    reports.length = 0
    act(() => {
      groupRef.current?.setLayout([30, 70])
    })
    expect(reports).toEqual([{ layout: [30, 70], settled: true }])
  })
})
