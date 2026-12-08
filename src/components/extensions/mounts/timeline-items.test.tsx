import { act, render, screen, waitFor, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

const h = vi.hoisted(() => ({
  frameCalls: null as
    | ((method: string, params: unknown) => Promise<unknown>)
    | null,
}))

// The renderers stand in: what they are handed is what is tested.
vi.mock("@/components/extensions/panel-host", async () => {
  const { useMountFrameCalls } =
    await import("@/components/extensions/mounts/frame-calls")
  return {
    ExtensionPanelHost: ({
      panelKey,
      placement,
      context,
    }: {
      panelKey: string
      placement: string
      context: unknown
    }) => {
      const calls = useMountFrameCalls()
      h.frameCalls = calls as typeof h.frameCalls
      return (
        <div
          data-testid={`frame-${panelKey}`}
          data-placement={placement}
          data-context={JSON.stringify(context)}
        />
      )
    },
  }
})
vi.mock("@/components/extensions/declarative-panel", () => ({
  ExtensionPanel: ({
    view,
    placement,
    context,
  }: {
    view: { key: string; spec: unknown; state: unknown }
    placement: string
    context: unknown
  }) => (
    <div
      data-testid={`spec-${view.key}`}
      data-placement={placement}
      data-spec={JSON.stringify(view.spec)}
      data-state={JSON.stringify(view.state)}
      data-context={JSON.stringify(context)}
    />
  ),
}))
vi.mock("@/components/extensions/panel-context", () => ({
  useExtensionPanelContext: () => ({ folderId: "7", conversationId: "3" }),
}))

import b2 from "@/i18n/extensions/B2.json"
import u3 from "@/i18n/extensions/U3.json"
import { TIMELINE_CHANGED_EVENT } from "@/lib/extensions/api"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  MountDeclarations,
  PanelSpec,
  TimelineItem,
} from "@/lib/extensions/types.gen"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import {
  ExtensionSurfaceVisibleProvider,
  ExtensionTimelineItems,
  timelineItemFrameCalls,
} from "./timeline-items"

const REPORT_SPEC: PanelSpec = {
  root: "card",
  elements: { card: { type: "Card", props: { title: "Tests" } } },
}

function extension(
  instance: string,
  title: string,
  mounts: MountDeclarations
): ExtensionContributions {
  const contributions: ExtensionContributions & { mounts: MountDeclarations } =
    {
      instance,
      activation: `${instance}-1`,
      revision: { kind: "installed", contentSha256: "0".repeat(64) },
      version: "1.0.0",
      title: { en: title },
      media: {},
      themes: [],
      terminalThemes: [],
      quickMessages: [],
      automationTemplates: [],
      commands: [],
      panels: [],
      statusBar: [],
      navBadges: [],
      mounts,
    }
  return contributions
}

const board = extension("acme.board", "Board", {
  timelineItems: [
    { id: "report", title: { en: "Test report" }, spec: "ui/report.json" },
    { id: "review", title: { en: "Review" }, panel: "reviewPanel" },
  ],
  timelineSpecs: { report: REPORT_SPEC },
})

function item(over: Partial<TimelineItem> = {}): TimelineItem {
  return {
    conversationId: "12",
    instance: "acme.board",
    kind: "report",
    id: "a",
    data: { passed: 1 },
    createdAt: 100,
    updatedAt: 100,
    ...over,
  }
}

function show(list: ExtensionContributions[], enabled = true) {
  useExtensionsStore.setState({
    enabled,
    phase: enabled ? "ready" : "off",
    extensions: new Map(list.map((entry) => [entry.instance, entry])),
  })
}

function Intl({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider
      locale="en"
      messages={{ extensions: { B2: b2.en, U3: u3.en } }}
    >
      {children}
    </NextIntlClientProvider>
  )
}

function renderItems(conversationId = 12) {
  return render(
    <Intl>
      <ExtensionTimelineItems conversationId={conversationId} />
    </Intl>
  )
}

function shownIds(container: HTMLElement): string[] {
  return [...container.querySelectorAll("[data-item-id]")].map(
    (element) => element.getAttribute("data-item-id") ?? ""
  )
}

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport()
  h.frameCalls = null
})

afterEach(() => {
  resetExtensionsStore()
})

describe("ExtensionTimelineItems", () => {
  it("reads the conversation's items and places them by creation time", async () => {
    show([board])
    backend.answer("extensions_timeline_items", [
      item({ id: "late", createdAt: 300 }),
      item({ id: "first", createdAt: 100 }),
      item({ id: "middle", createdAt: 200 }),
      // Same millisecond as `middle`: the backend's order (row id) holds.
      item({ id: "middle-2", createdAt: 200 }),
    ])
    const { container } = renderItems()

    await waitFor(() =>
      expect(shownIds(container)).toEqual([
        "first",
        "middle",
        "middle-2",
        "late",
      ])
    )
    expect(backend.callsTo("extensions_timeline_items")).toHaveLength(1)
    expect(backend.lastCall("extensions_timeline_items")?.args).toEqual({
      conversationId: "12",
    })
    expect(screen.getAllByText("Test report")).toHaveLength(4)
    expect(screen.getAllByText("Board")).toHaveLength(4)
  })

  it("reads them again on a timeline-changed event for this conversation only", async () => {
    show([board])
    backend.answerOnce("extensions_timeline_items", [item({ id: "a" })])
    const { container } = renderItems()
    await waitFor(() => expect(shownIds(container)).toEqual(["a"]))
    expect(backend.listenerCount(TIMELINE_CHANGED_EVENT)).toBe(1)

    backend.answer("extensions_timeline_items", [
      item({ id: "a" }),
      item({ id: "b", createdAt: 200 }),
    ])
    act(() => {
      backend.emit(TIMELINE_CHANGED_EVENT, { conversationId: "99" })
    })
    expect(backend.callsTo("extensions_timeline_items")).toHaveLength(1)

    act(() => {
      backend.emit(TIMELINE_CHANGED_EVENT, { conversationId: "12" })
    })
    await waitFor(() => expect(shownIds(container)).toEqual(["a", "b"]))
    expect(backend.callsTo("extensions_timeline_items")).toHaveLength(2)

    // A reconnect reads them again too.
    act(() => {
      backend.reconnect()
    })
    await waitFor(() =>
      expect(backend.callsTo("extensions_timeline_items")).toHaveLength(3)
    )
  })

  it("draws a spec item with its data as state and a frame item with the panel", async () => {
    show([board])
    const review = item({
      kind: "review",
      id: "r",
      data: "LGTM",
      createdAt: 200,
    })
    backend.answer("extensions_timeline_items", [
      item({ id: "a", data: { passed: 3, failed: 0 } }),
      review,
      item({ id: "n", data: 5, createdAt: 300 }),
    ])
    renderItems()

    const specs = await screen.findAllByTestId(
      "spec-ext:acme.board:timeline:report"
    )
    expect(specs).toHaveLength(2)
    expect(JSON.parse(specs[0].getAttribute("data-state") ?? "")).toEqual({
      passed: 3,
      failed: 0,
    })
    // Data that is not an object is the state's `value`.
    expect(JSON.parse(specs[1].getAttribute("data-state") ?? "")).toEqual({
      value: 5,
    })
    expect(JSON.parse(specs[0].getAttribute("data-spec") ?? "")).toEqual(
      REPORT_SPEC
    )
    expect(specs[0].getAttribute("data-placement")).toBe("page")
    expect(JSON.parse(specs[0].getAttribute("data-context") ?? "")).toEqual({
      folderId: "7",
      conversationId: "12",
    })

    const frame = screen.getByTestId("frame-ext:acme.board:reviewPanel")
    expect(frame.getAttribute("data-placement")).toBe("workspace")
    expect(JSON.parse(frame.getAttribute("data-context") ?? "")).toEqual({
      folderId: "7",
      conversationId: "12",
    })

    // The frame reads its item through the mount calls the item provides.
    expect(h.frameCalls).not.toBeNull()
    await expect(h.frameCalls!("timelineItem/read", {})).resolves.toEqual(
      review
    )
    await expect(h.frameCalls!("fileViewer/read", {})).rejects.toMatchObject({
      code: -32601,
    })
    // In a transcript that is not on screen, the spec runs no actions: it
    // is drawn as a panel whose tab is not the active one.
    const hidden = render(
      <Intl>
        <ExtensionSurfaceVisibleProvider visible={false}>
          <ExtensionTimelineItems conversationId={12} />
        </ExtensionSurfaceVisibleProvider>
      </Intl>
    )
    const hiddenSpecs = await within(hidden.container).findAllByTestId(
      "spec-ext:acme.board:timeline:report"
    )
    expect(hiddenSpecs[0].getAttribute("data-placement")).toBe("workspace")
  })

  it("shows a placeholder for an item whose extension is not active", async () => {
    show([board])
    backend.answer("extensions_timeline_items", [
      item({ instance: "acme.gone", id: "gone" }),
      // The extension is there, but this version no longer has the kind.
      item({ kind: "retired", id: "old", createdAt: 200 }),
      item({ id: "ok", createdAt: 300 }),
    ])
    const { container } = renderItems()

    expect(
      await screen.findByText(
        "This item comes from the extension acme.gone, which is not enabled now."
      )
    ).toBeTruthy()
    expect(
      screen.getByText("The extension Board cannot show this item now.")
    ).toBeTruthy()
    expect(shownIds(container)).toEqual(["gone", "old", "ok"])
    expect(
      screen.getAllByTestId("spec-ext:acme.board:timeline:report")
    ).toHaveLength(1)

    // The handler on its own: the item as it is when asked.
    let current = item({ id: "x", data: 1 })
    const calls = timelineItemFrameCalls(() => current)
    await expect(calls("timelineItem/read", {})).resolves.toEqual(current)
    current = item({ id: "x", data: 2 })
    await expect(calls("timelineItem/read", {})).resolves.toEqual(current)
  })

  it("renders nothing and reads nothing while extensions are off", async () => {
    show([board], false)
    backend.answer("extensions_timeline_items", [item()])
    const { container } = renderItems()

    await act(async () => {
      await Promise.resolve()
    })
    expect(container.innerHTML).toBe("")
    expect(backend.calls).toHaveLength(0)
    expect(backend.listenerCount(TIMELINE_CHANGED_EVENT)).toBe(0)
  })
})
