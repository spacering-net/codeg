import { act, renderHook, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

import {
  getExtensionsEnabled,
  primeExtensionsEnabled,
  resetExtensionsEnabled,
} from "@/lib/extensions/experimental"
import {
  createDeltaSequencer,
  createMockTransport,
  extensionsDisabledError,
  unsupportedCommandError,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  ActivationId,
  ContributionDelta,
  ContributionDeltas,
  ContributionSnapshot,
  DeltaChange,
  ExtensionContributions,
  InstanceId,
  NavBadge,
  PanelView,
  Revision,
  StatusBarItem,
} from "@/lib/extensions/types.gen"
import { useEnabledExtensions } from "@/components/extensions/use-extension-ui"
import { resetBackendScopedStores } from "@/stores/backend-scoped-store-reset"

import {
  resetExtensionsStore,
  selectAutomationTemplates,
  selectCommands,
  selectExtensionList,
  selectLiveExtension,
  selectMediaUrl,
  selectNavEntries,
  selectPanel,
  selectPanelsFor,
  selectQuickMessages,
  selectStatusBarItems,
  selectTerminalThemes,
  selectThemes,
  useExtensionsStore,
  useExtensionsSync,
} from "./extensions-store"

const GEN = "g1"
const CHANGED = "extensions://changed"
const DELTA = "extensions://delta"
const SNAPSHOT_COMMAND = "extensions_contributions"
const DELTAS_COMMAND = "extensions_contribution_deltas"
const SWITCH_EVENT = "experimental-settings://changed"

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const INSTALLED: Revision = {
  kind: "installed",
  contentSha256: "ab".repeat(32),
}

function panel(
  instance: InstanceId,
  id: string,
  extra: Partial<PanelView["panel"]> = {},
  view: Partial<PanelView> = {}
): PanelView {
  return {
    key: `ext:${instance}:${id}`,
    panel: {
      id,
      title: { en: id },
      placements: ["workspace"],
      ui: "declarative",
      ...extra,
    },
    ...view,
  }
}

function declaredItem(id: string): StatusBarItem {
  return { id, alignment: "right", text: "", tone: "neutral", hidden: true }
}

function ext(
  instance: InstanceId,
  activation: ActivationId,
  extra: Partial<ExtensionContributions> = {}
): ExtensionContributions {
  return {
    instance,
    activation,
    revision: INSTALLED,
    version: "1.0.0",
    title: { en: instance },
    media: {},
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [],
    panels: [
      panel(instance, "board", { placements: ["page"], nav: { badge: true } }),
    ],
    statusBar: [declaredItem("count")],
    navBadges: [],
    ...extra,
  }
}

function snapshot(
  seq: number,
  extensions: ExtensionContributions[],
  generation = GEN
): ContributionSnapshot {
  return {
    generation,
    seq,
    etag: `etag-${seq}`,
    activations: extensions.map((extension) => ({
      instance: extension.instance,
      activation: extension.activation,
      revision: extension.revision,
    })),
    extensions,
  }
}

function batch(
  deltas: ContributionDelta[],
  complete = true,
  generation = GEN
): ContributionDeltas {
  return { generation, deltas, complete }
}

function statusChange(activation: ActivationId, text: string): DeltaChange {
  return {
    kind: "statusBar",
    activation,
    revision: INSTALLED,
    item: { ...declaredItem("count"), text, hidden: false },
  }
}

function badgeChange(activation: ActivationId, count: number): DeltaChange {
  return {
    kind: "navBadge",
    activation,
    revision: INSTALLED,
    badge: { panel: "board", count, tone: "attention" },
  }
}

function postChange(
  activation: ActivationId,
  state: Record<string, unknown>
): DeltaChange {
  return {
    kind: "panelPost",
    activation,
    revision: INSTALLED,
    panel: "board",
    state,
  }
}

function activationChange(
  change: "enabled" | "reloaded" | "invalidated",
  activation?: ActivationId
): DeltaChange {
  return activation
    ? { kind: "activation", change, activation, revision: INSTALLED }
    : { kind: "activation", change, reason: "disabled" }
}

function delta(
  seq: number,
  instance: InstanceId,
  change: DeltaChange,
  generation = GEN
): ContributionDelta {
  return { generation, seq, instance, change }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

let backend: MockTransport

const store = () => useExtensionsStore.getState()

/** Let pending promise chains run. */
async function settle(): Promise<void> {
  for (let i = 0; i < 6; i += 1) {
    await act(async () => {
      await Promise.resolve()
    })
  }
}

/** Switch on in the store and apply `snap` (with an empty catch-up). */
async function ready(snap: ContributionSnapshot): Promise<void> {
  store().setEnabled(true)
  backend.answer(SNAPSHOT_COMMAND, snap)
  backend.answer(DELTAS_COMMAND, batch([], true, snap.generation))
  await store().fetchSnapshot()
}

/** The extension as it is now, its live parts folded in. */
function live(instance: InstanceId): ExtensionContributions | undefined {
  return selectLiveExtension(store(), instance)
}

/** Every extension as it is now. */
function liveAll(): Map<InstanceId, ExtensionContributions | undefined> {
  return new Map(
    [...store().extensions.keys()].map((instance) => [instance, live(instance)])
  )
}

function statusText(instance: InstanceId): string | undefined {
  return live(instance)?.statusBar.find((item) => item.id === "count")?.text
}

function extensionCommands(): string[] {
  return backend
    .commands()
    .filter((command) => command.startsWith("extensions_"))
}

beforeEach(() => {
  backend = createMockTransport({ mode: "web" })
  resetExtensionsEnabled()
  resetExtensionsStore()
  backend.answer("get_experimental_settings", { extensions: true })
})

afterEach(() => {
  resetExtensionsEnabled()
  resetExtensionsStore()
  vi.restoreAllMocks()
})

// ---------------------------------------------------------------------------

describe("extensions store: switch", () => {
  it("sends nothing and holds nothing while the switch is off", async () => {
    backend.answer("get_experimental_settings", { extensions: false })
    renderHook(() => useExtensionsSync())
    await waitFor(() =>
      expect(backend.callsTo("get_experimental_settings")).toHaveLength(1)
    )
    await settle()
    await store().fetchSnapshot()
    await store().catchUp()

    expect(extensionCommands()).toEqual([])
    expect(backend.listenerCount(CHANGED)).toBe(0)
    expect(backend.listenerCount(DELTA)).toBe(0)
    expect(store().enabled).toBe(false)
    expect(store().phase).toBe("off")
    expect(store().extensions.size).toBe(0)
    expect(store().request).toBe(0)
  })

  it("starts reading when the switch turns on and clears everything when it turns off", async () => {
    backend.answer("get_experimental_settings", { extensions: false })
    backend.answer(SNAPSHOT_COMMAND, snapshot(2, [ext("acme.a", "a1")]))
    backend.answer(DELTAS_COMMAND, batch([]))
    renderHook(() => useExtensionsSync())
    await waitFor(() =>
      expect(backend.callsTo("get_experimental_settings")).toHaveLength(1)
    )
    await settle()
    expect(extensionCommands()).toEqual([])

    act(() => backend.emit(SWITCH_EVENT, { extensions: true }))
    await waitFor(() => expect(store().phase).toBe("ready"))
    expect(store().enabled).toBe(true)
    expect([...store().extensions.keys()]).toEqual(["acme.a"])
    expect(backend.listenerCount(CHANGED)).toBe(1)
    expect(backend.listenerCount(DELTA)).toBe(1)
    store().openPage("ext:acme.a:board")

    act(() => backend.emit(SWITCH_EVENT, { extensions: false }))
    await settle()
    expect(store().enabled).toBe(false)
    expect(store().phase).toBe("off")
    expect(store().generation).toBeNull()
    expect(store().seq).toBe(0)
    expect(store().extensions.size).toBe(0)
    expect(store().activations.size).toBe(0)
    expect(store().pageTarget).toBeNull()
    expect(backend.listenerCount(CHANGED)).toBe(0)
    expect(backend.listenerCount(DELTA)).toBe(0)
  })

  it("voids a snapshot answer that lands after the switch turned off", async () => {
    const pending = backend.defer(SNAPSHOT_COMMAND)
    backend.answer(DELTAS_COMMAND, batch([]))
    act(() => primeExtensionsEnabled(true))
    renderHook(() => useExtensionsSync())
    await waitFor(() => expect(pending.called).toBe(true))

    act(() => primeExtensionsEnabled(false))
    pending.resolve(snapshot(4, [ext("acme.a", "a1")]))
    await settle()

    expect(store().phase).toBe("off")
    expect(store().extensions.size).toBe(0)
    expect(store().generation).toBeNull()
    expect(backend.callsTo(DELTAS_COMMAND)).toHaveLength(0)
  })
})

describe("extensions store: sync order", () => {
  it("subscribes to changed and delta before reading the snapshot", async () => {
    backend.holdSubscriptions()
    let listenersAtRead: [number, number] | null = null
    backend.answer(SNAPSHOT_COMMAND, () => {
      listenersAtRead = [
        backend.listenerCount(CHANGED),
        backend.listenerCount(DELTA),
      ]
      return snapshot(1, [])
    })
    backend.answer(DELTAS_COMMAND, batch([]))
    act(() => primeExtensionsEnabled(true))
    renderHook(() => useExtensionsSync())
    await settle()
    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(0)

    act(() => backend.releaseSubscriptions())
    await waitFor(() =>
      expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(1)
    )
    expect(listenersAtRead).toEqual([1, 1])
  })

  it("does not read the snapshot after unmount", async () => {
    backend.holdSubscriptions()
    backend.answer(SNAPSHOT_COMMAND, snapshot(1, []))
    act(() => primeExtensionsEnabled(true))
    const { unmount } = renderHook(() => useExtensionsSync())
    await settle()
    unmount()
    act(() => backend.releaseSubscriptions())
    await settle()

    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(0)
    // The subscriptions that resolved after unmount were dropped at once.
    expect(backend.listenerCount(CHANGED)).toBe(0)
    expect(backend.listenerCount(DELTA)).toBe(0)
  })

  it("reads the snapshot again on reconnect", async () => {
    backend.answer(SNAPSHOT_COMMAND, snapshot(1, []))
    backend.answer(DELTAS_COMMAND, batch([]))
    act(() => primeExtensionsEnabled(true))
    renderHook(() => useExtensionsSync())
    await waitFor(() =>
      expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(1)
    )
    await settle()

    act(() => backend.reconnect())
    await waitFor(() =>
      expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(2)
    )
  })

  it("unsubscribes both events on unmount", async () => {
    backend.answer(SNAPSHOT_COMMAND, snapshot(1, []))
    backend.answer(DELTAS_COMMAND, batch([]))
    act(() => primeExtensionsEnabled(true))
    const { unmount } = renderHook(() => useExtensionsSync())
    await waitFor(() => {
      expect(backend.listenerCount(CHANGED)).toBe(1)
      expect(backend.listenerCount(DELTA)).toBe(1)
    })
    unmount()
    expect(backend.listenerCount(CHANGED)).toBe(0)
    expect(backend.listenerCount(DELTA)).toBe(0)
  })

  it("marks an older backend without extension commands as unsupported, not an error", async () => {
    const logged = vi.spyOn(console, "error").mockImplementation(() => {})
    backend.fail(
      SNAPSHOT_COMMAND,
      unsupportedCommandError(SNAPSHOT_COMMAND, "web")
    )
    act(() => primeExtensionsEnabled(true))
    renderHook(() => useExtensionsSync())
    await waitFor(() => expect(store().phase).toBe("unsupported"))
    await settle()
    expect(store().loadError).toBeNull()
    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(1)
    expect(backend.callsTo(DELTAS_COMMAND)).toHaveLength(0)

    // The desktop transport says it as a string.
    backend.fail(
      SNAPSHOT_COMMAND,
      unsupportedCommandError(SNAPSHOT_COMMAND, "tauri")
    )
    await store().fetchSnapshot()
    expect(store().phase).toBe("unsupported")
    expect(store().loadError).toBeNull()
    expect(logged).not.toHaveBeenCalled()
  })
})

describe("extensions store: snapshot", () => {
  it("applies a snapshot with its generation, seq and activation table", async () => {
    const a = ext("acme.a", "a1")
    const b = ext("dev:acme.b", "b7")
    await ready(snapshot(4, [a, b]))

    const state = store()
    expect(state.phase).toBe("ready")
    expect(state.generation).toBe(GEN)
    expect(state.seq).toBe(4)
    expect(state.loadError).toBeNull()
    expect(state.request).toBe(0)
    expect([...state.activations.entries()]).toEqual([
      ["acme.a", "a1"],
      ["dev:acme.b", "b7"],
    ])
    expect(state.extensions.get("acme.a")).toEqual(a)
    expect(state.extensions.get("dev:acme.b")).toEqual(b)
    expect(backend.lastCall(DELTAS_COMMAND)?.args).toEqual({
      generation: GEN,
      after: 4,
    })
  })

  it("drops a snapshot answer whose request number is no longer current", async () => {
    store().setEnabled(true)
    backend.answer(DELTAS_COMMAND, batch([]))
    const first = backend.defer(SNAPSHOT_COMMAND)
    const second = backend.defer(SNAPSHOT_COMMAND)
    const firstRead = store().fetchSnapshot()
    const secondRead = store().fetchSnapshot()

    second.resolve(snapshot(7, [ext("acme.new", "n1")]))
    await secondRead
    first.resolve(snapshot(3, [ext("acme.old", "o1")]))
    await firstRead

    expect(store().seq).toBe(7)
    expect([...store().extensions.keys()]).toEqual(["acme.new"])

    // The same the other way round: a newer read voids an older one still
    // in flight, even when the older one answers first.
    const third = backend.defer(SNAPSHOT_COMMAND)
    const fourth = backend.defer(SNAPSHOT_COMMAND)
    const thirdRead = store().fetchSnapshot()
    const fourthRead = store().fetchSnapshot()
    third.resolve(snapshot(9, [ext("acme.stale", "s1")]))
    await thirdRead
    expect(store().seq).toBe(7)
    expect(store().phase).toBe("loading")
    fourth.resolve(snapshot(10, [ext("acme.fresh", "f1")]))
    await fourthRead
    expect(store().seq).toBe(10)
    expect([...store().extensions.keys()]).toEqual(["acme.fresh"])
  })

  it("keeps the previous snapshot while a new read is in flight and when it fails", async () => {
    const logged = vi.spyOn(console, "error").mockImplementation(() => {})
    const a = ext("acme.a", "a1")
    await ready(snapshot(2, [a]))

    const pending = backend.defer(SNAPSHOT_COMMAND)
    const read = store().fetchSnapshot()
    expect(store().phase).toBe("loading")
    expect(store().extensions.get("acme.a")).toEqual(a)
    expect(store().seq).toBe(2)

    pending.reject({ code: "network_error", message: "offline" })
    await read
    expect(store().phase).toBe("error")
    expect(store().loadError).toBe("offline")
    expect(store().extensions.get("acme.a")).toEqual(a)
    expect(store().generation).toBe(GEN)
    expect(store().seq).toBe(2)
    expect(logged).toHaveBeenCalled()

    // The next success clears the failure.
    backend.answer(SNAPSHOT_COMMAND, snapshot(3, [a]))
    await store().fetchSnapshot()
    expect(store().phase).toBe("ready")
    expect(store().loadError).toBeNull()
  })

  it("replays buffered deltas after the snapshot's seq", async () => {
    store().setEnabled(true)
    backend.answer(SNAPSHOT_COMMAND, snapshot(3, [ext("acme.a", "a1")]))
    backend.answer(
      DELTAS_COMMAND,
      batch([
        delta(3, "acme.a", statusChange("a1", "old")),
        delta(5, "acme.a", badgeChange("a1", 4)),
        delta(4, "acme.a", statusChange("a1", "new")),
      ])
    )
    await store().fetchSnapshot()

    expect(backend.lastCall(DELTAS_COMMAND)?.args).toEqual({
      generation: GEN,
      after: 3,
    })
    expect(store().seq).toBe(5)
    expect(statusText("acme.a")).toBe("new")
    expect(live("acme.a")?.navBadges).toEqual([
      { panel: "board", count: 4, tone: "attention" },
    ])
  })

  it("refetches the snapshot when the delta buffer is incomplete", async () => {
    store().setEnabled(true)
    backend.answerOnce(SNAPSHOT_COMMAND, snapshot(3, [ext("acme.a", "a1")]))
    backend.answerOnce(DELTAS_COMMAND, batch([], false))
    backend.answer(
      SNAPSHOT_COMMAND,
      snapshot(900, [ext("acme.a", "a1"), ext("acme.b", "b1")])
    )
    backend.answer(DELTAS_COMMAND, batch([]))
    await store().fetchSnapshot()

    await waitFor(() => expect(store().seq).toBe(900))
    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(2)
    expect([...store().extensions.keys()]).toEqual(["acme.a", "acme.b"])
  })
})

describe("extensions store: deltas", () => {
  it("moves only the live collections on a panel-post, status-bar or nav-badge delta", async () => {
    await ready(snapshot(2, [ext("acme.a", "a1"), ext("acme.b", "b1")]))
    const before = store()
    const stream = createDeltaSequencer(GEN, 2)

    store().applyDelta(stream.next("acme.a", statusChange("a1", "3 open")))
    expect(store().extensions).toBe(before.extensions)
    expect(store().activations).toBe(before.activations)
    expect(store().panelStates).toBe(before.panelStates)
    expect(store().navBadges).toBe(before.navBadges)
    expect(store().statusBars).not.toBe(before.statusBars)
    expect(store().statusBars.get("acme.b")).toBe(
      before.statusBars.get("acme.b")
    )

    store().applyDelta(stream.next("acme.a", postChange("a1", { count: 1 })))
    expect(store().extensions).toBe(before.extensions)
    expect(store().panelStates.get("ext:acme.a:board")?.state).toEqual({
      count: 1,
    })
    expect(store().panelStates.get("ext:acme.b:board")).toBe(
      before.panelStates.get("ext:acme.b:board")
    )

    store().applyDelta(stream.next("acme.a", badgeChange("a1", 2)))
    expect(store().extensions).toBe(before.extensions)
    expect(store().seq).toBe(5)
    expect(live("acme.a")?.navBadges[0]?.count).toBe(2)
  })

  it("does not re-render a useEnabledExtensions subscriber on a live delta", async () => {
    await ready(snapshot(2, [ext("acme.a", "a1")]))
    let renders = 0
    const { result } = renderHook(() => {
      renders += 1
      return useEnabledExtensions()
    })
    const shown = result.current
    const rendered = renders
    const stream = createDeltaSequencer(GEN, 2)

    act(() => {
      store().applyDelta(stream.next("acme.a", statusChange("a1", "busy")))
      store().applyDelta(stream.next("acme.a", postChange("a1", { n: 1 })))
      store().applyDelta(stream.next("acme.a", badgeChange("a1", 3)))
    })

    expect(store().seq).toBe(5)
    expect(statusText("acme.a")).toBe("busy")
    expect(renders).toBe(rendered)
    expect(result.current).toBe(shown)
  })

  it("applies a panel-post, status-bar and nav-badge delta in seq order", async () => {
    await ready(snapshot(2, [ext("acme.a", "a1")]))
    const stream = createDeltaSequencer(GEN, 2)

    store().applyDelta(stream.next("acme.a", postChange("a1", { count: 1 })))
    store().applyDelta(stream.next("acme.a", statusChange("a1", "3 open")))
    store().applyDelta(stream.next("acme.a", badgeChange("a1", 2)))

    const extension = live("acme.a")
    expect(store().seq).toBe(5)
    expect(extension?.panels[0].state).toEqual({ count: 1 })
    expect(extension?.statusBar).toEqual([
      { ...declaredItem("count"), text: "3 open", hidden: false },
    ])
    expect(extension?.navBadges).toEqual([
      { panel: "board", count: 2, tone: "attention" },
    ])
    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(1)
  })

  it("takes up the user's choice to keep an extension's pages alive", async () => {
    await ready(snapshot(2, [ext("acme.a", "a1"), ext("acme.b", "b1")]))
    const other = store().extensions.get("acme.b")
    const stream = createDeltaSequencer(GEN, 2)
    const keep = (activation: ActivationId, keepPagesAlive: boolean) =>
      store().applyDelta(
        stream.next("acme.a", {
          kind: "keepPagesAlive",
          activation,
          revision: INSTALLED,
          keepPagesAlive,
        })
      )

    keep("a1", true)
    expect(store().extensions.get("acme.a")?.keepPagesAlive).toBe(true)
    expect(store().extensions.get("acme.b")).toBe(other)
    keep("a1", false)
    expect(store().extensions.get("acme.a")?.keepPagesAlive).toBe(false)
    // Another activation's: numbered, not applied.
    keep("a0", true)
    expect(store().extensions.get("acme.a")?.keepPagesAlive).toBe(false)
    expect(store().seq).toBe(5)
    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(1)
  })

  it("drops a delta at or below the applied seq", async () => {
    await ready(snapshot(5, [ext("acme.a", "a1")]))
    const before = store().extensions

    store().applyDelta(delta(5, "acme.a", statusChange("a1", "again")))
    store().applyDelta(delta(3, "acme.a", statusChange("a1", "older")))
    store().applyDeltas(
      batch([delta(4, "acme.a", statusChange("a1", "batched"))])
    )

    expect(store().seq).toBe(5)
    expect(store().extensions).toBe(before)
    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(1)
  })

  it("drops the batch and refetches on a seq gap", async () => {
    await ready(snapshot(5, [ext("acme.a", "a1")]))

    store().applyDeltas(
      batch([
        delta(6, "acme.a", statusChange("a1", "six")),
        delta(8, "acme.a", statusChange("a1", "eight")),
      ])
    )
    expect(statusText("acme.a")).toBe("")
    await waitFor(() =>
      expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(2)
    )
    await settle()

    // One event over a gap does the same.
    store().applyDelta(delta(7, "acme.a", statusChange("a1", "seven")))
    expect(statusText("acme.a")).toBe("")
    expect(store().seq).toBe(5)
    await waitFor(() =>
      expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(3)
    )
  })

  it("refetches when a delta comes from another generation", async () => {
    await ready(snapshot(5, [ext("acme.a", "a1")]))
    backend.answer(SNAPSHOT_COMMAND, snapshot(1, [ext("acme.a", "a9")], "g2"))
    backend.answer(DELTAS_COMMAND, batch([], true, "g2"))

    store().applyDelta(delta(1, "acme.a", statusChange("a9", "x"), "g2"))
    expect(statusText("acme.a")).toBe("")
    await waitFor(() => expect(store().generation).toBe("g2"))
    expect(store().seq).toBe(1)
    expect(store().activations.get("acme.a")).toBe("a9")
  })

  it("moves the activation table with activation deltas in seq order", async () => {
    await ready(snapshot(5, [ext("acme.a", "a1")]))

    store().applyDelta(delta(6, "acme.a", activationChange("reloaded", "a2")))
    expect(store().activations.get("acme.a")).toBe("a2")
    expect(store().extensions.get("acme.a")?.activation).toBe("a2")

    store().applyDelta(delta(7, "acme.a", activationChange("invalidated")))
    expect(store().activations.get("acme.a") ?? null).toBeNull()

    store().applyDeltas(
      batch([
        delta(8, "acme.b", activationChange("enabled", "b1")),
        delta(9, "acme.a", activationChange("enabled", "a3")),
      ])
    )
    expect(store().seq).toBe(9)
    expect([...store().activations.entries()].sort()).toEqual([
      ["acme.a", "a3"],
      ["acme.b", "b1"],
    ])
  })

  it("drops a delta whose activation does not match the table at its seq", async () => {
    await ready(snapshot(5, [ext("acme.a", "a1")]))

    // From an activation the table never had: numbered, not applied.
    store().applyDelta(delta(6, "acme.a", statusChange("a0", "stale")))
    expect(store().seq).toBe(6)
    expect(statusText("acme.a")).toBe("")

    // In one batch: after the reload at 7, a1's post at 8 is late.
    store().applyDeltas(
      batch([
        delta(7, "acme.a", activationChange("reloaded", "a2")),
        delta(8, "acme.a", statusChange("a1", "late")),
      ])
    )
    expect(store().seq).toBe(8)
    expect(statusText("acme.a")).toBe("")
  })

  it("keeps a new activation's own deltas after a reload", async () => {
    await ready(snapshot(5, [ext("acme.a", "a1")]))

    store().applyDelta(delta(6, "acme.a", activationChange("reloaded", "a2")))
    store().applyDelta(delta(7, "acme.a", statusChange("a2", "fresh")))
    store().applyDelta(delta(8, "acme.a", badgeChange("a2", 5)))

    expect(store().seq).toBe(8)
    expect(statusText("acme.a")).toBe("fresh")
    expect(live("acme.a")?.navBadges[0]?.count).toBe(5)
  })

  it("removes an invalidated extension's contributions", async () => {
    await ready(snapshot(5, [ext("acme.a", "a1"), ext("acme.b", "b1")]))

    store().applyDelta(delta(6, "acme.a", activationChange("invalidated")))
    expect([...store().extensions.keys()]).toEqual(["acme.b"])

    // A late post of the stopped activation does not bring it back.
    store().applyDelta(delta(7, "acme.a", statusChange("a1", "late")))
    expect([...store().extensions.keys()]).toEqual(["acme.b"])
    expect(store().seq).toBe(7)
  })

  it("treats extensions://changed only as a refetch signal", async () => {
    await ready(snapshot(5, [ext("acme.a", "a1")]))

    // The activation delta itself carries no contributions: it asks for
    // them, as its changed signal does.
    const pending = backend.defer(SNAPSHOT_COMMAND)
    store().applyDelta(delta(6, "acme.b", activationChange("enabled", "b1")))
    expect(store().activations.get("acme.b")).toBe("b1")
    expect(store().extensions.has("acme.b")).toBe(false)
    const before = store().extensions
    await waitFor(() => expect(pending.called).toBe(true))

    // The signal for the same seq, while that read is in flight, changes
    // nothing and does not start another.
    store().handleChanged({ generation: GEN, seq: 6 })
    store().handleChanged({ generation: GEN, seq: 6 })
    expect(store().seq).toBe(6)
    expect(store().extensions).toBe(before)
    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(2)

    pending.resolve(snapshot(6, [ext("acme.a", "a1"), ext("acme.b", "b1")]))
    await waitFor(() => expect(store().extensions.has("acme.b")).toBe(true))
    expect(store().seq).toBe(6)
    await settle()
    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(2)

    // Alone, a newer signal reads again and changes nothing until then.
    const next = backend.defer(SNAPSHOT_COMMAND)
    const shown = store().extensions
    store().handleChanged({ generation: GEN, seq: 7 })
    await waitFor(() => expect(next.called).toBe(true))
    expect(store().seq).toBe(6)
    expect(store().extensions).toBe(shown)
    next.resolve(snapshot(7, [ext("acme.a", "a1"), ext("acme.b", "b1")]))
    await waitFor(() => expect(store().seq).toBe(7))
  })

  it("does not refetch for a changed signal it is already past", async () => {
    await ready(snapshot(5, [ext("acme.a", "a1")]))

    store().handleChanged({ generation: GEN, seq: 5 })
    store().handleChanged({ generation: GEN, seq: 2 })
    await settle()

    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(1)
    expect(store().phase).toBe("ready")
  })
})

describe("extensions store: snapshot reuse", () => {
  it("keeps the objects a snapshot read again did not change", async () => {
    await ready(snapshot(5, [ext("acme.a", "a1"), ext("acme.b", "b1")]))
    const before = store()

    // The same contributions again (a reconnect), b's status bar moved.
    backend.answer(
      SNAPSHOT_COMMAND,
      snapshot(6, [
        ext("acme.a", "a1"),
        ext("acme.b", "b1", {
          statusBar: [
            { ...declaredItem("count"), text: "busy", hidden: false },
          ],
        }),
      ])
    )
    await store().fetchSnapshot()
    expect(store().seq).toBe(6)
    expect(store().extensions).toBe(before.extensions)
    expect(store().activations).toBe(before.activations)
    expect(store().panelStates).toBe(before.panelStates)
    expect(store().navBadges).toBe(before.navBadges)
    expect(store().statusBars).not.toBe(before.statusBars)
    expect(store().statusBars.get("acme.a")).toBe(
      before.statusBars.get("acme.a")
    )
    expect(statusText("acme.b")).toBe("busy")

    // New declarations: a new object for that extension only.
    backend.answer(
      SNAPSHOT_COMMAND,
      snapshot(7, [
        ext("acme.a", "a1", {
          commands: [{ id: "export", title: { en: "Export" } }],
        }),
        ext("acme.b", "b1"),
      ])
    )
    await store().fetchSnapshot()
    expect(store().seq).toBe(7)
    expect(store().extensions).not.toBe(before.extensions)
    expect(store().extensions.get("acme.b")).toBe(
      before.extensions.get("acme.b")
    )
    expect(store().extensions.get("acme.a")?.commands).toHaveLength(1)
  })
})

describe("extensions store: recovery", () => {
  it("does not undo a live delta with a snapshot taken before it", async () => {
    await ready(snapshot(10, [ext("acme.a", "a1"), ext("acme.b", "b1")]))

    const pending = backend.defer(SNAPSHOT_COMMAND)
    const read = store().fetchSnapshot()
    // Heard while the read is in flight; the backend took the snapshot
    // just before it.
    store().applyDelta(delta(11, "acme.a", activationChange("invalidated")))
    expect([...store().extensions.keys()]).toEqual(["acme.b"])

    pending.resolve(snapshot(10, [ext("acme.a", "a1"), ext("acme.b", "b1")]))
    await read

    expect(store().seq).toBe(11)
    expect([...store().extensions.keys()]).toEqual(["acme.b"])
    expect(store().activations.has("acme.a")).toBe(false)
    expect(backend.lastCall(DELTAS_COMMAND)?.args).toEqual({
      generation: GEN,
      after: 11,
    })
  })

  it("reads the snapshot again when replayed deltas replace an instance", async () => {
    store().setEnabled(true)
    backend.answerOnce(SNAPSHOT_COMMAND, snapshot(5, [ext("acme.a", "a1")]))
    // The changed signal for the reload was never heard; the catch-up
    // brings the reload itself.
    backend.answerOnce(
      DELTAS_COMMAND,
      batch([delta(6, "acme.a", activationChange("reloaded", "a2"))])
    )
    const fresh = ext("acme.a", "a2", {
      commands: [{ id: "export", title: { en: "Export" } }],
    })
    backend.answer(SNAPSHOT_COMMAND, snapshot(6, [fresh]))
    backend.answer(DELTAS_COMMAND, batch([]))
    await store().fetchSnapshot()

    await waitFor(() => expect(store().extensions.get("acme.a")).toEqual(fresh))
    expect(store().seq).toBe(6)
    await settle()
    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(2)
  })

  it("spaces out snapshot reads while the delta buffer keeps rolling over", async () => {
    vi.useFakeTimers()
    try {
      store().setEnabled(true)
      backend.answer(SNAPSHOT_COMMAND, snapshot(3, [ext("acme.a", "a1")]))
      backend.answer(DELTAS_COMMAND, batch([], false))
      await store().fetchSnapshot()
      await vi.advanceTimersByTimeAsync(0)

      // The first rollover reads again at once; then 1 s, then 2 s.
      expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(2)
      await vi.advanceTimersByTimeAsync(999)
      expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(2)
      await vi.advanceTimersByTimeAsync(1)
      expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(3)
      await vi.advanceTimersByTimeAsync(1999)
      expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(3)
      await vi.advanceTimersByTimeAsync(1)
      expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(4)

      // A gap meanwhile waits for the spaced-out read too.
      store().applyDelta(delta(9, "acme.a", statusChange("a1", "nine")))
      expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(4)

      // A complete catch-up ends the streak.
      backend.answer(DELTAS_COMMAND, batch([]))
      await vi.advanceTimersByTimeAsync(4000)
      expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(5)
      backend.answerOnce(DELTAS_COMMAND, batch([], false))
      store().applyDelta(delta(9, "acme.a", statusChange("a1", "nine")))
      await vi.advanceTimersByTimeAsync(0)
      expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(7)
    } finally {
      vi.useRealTimers()
    }
  })

  it("asks again from its seq when the live stream overtook an incomplete catch-up", async () => {
    store().setEnabled(true)
    backend.answer(SNAPSHOT_COMMAND, snapshot(3, [ext("acme.a", "a1")]))
    backend.answer(
      DELTAS_COMMAND,
      batch([delta(5, "acme.a", statusChange("a1", "five"))])
    )
    const pending = backend.defer(DELTAS_COMMAND)
    const read = store().fetchSnapshot()
    await waitFor(() => expect(pending.called).toBe(true))

    store().applyDelta(delta(4, "acme.a", statusChange("a1", "four")))
    pending.resolve(batch([], false))
    await read
    await settle()

    // No snapshot read: the stretch up to 4 came live, the rest by asking
    // again from there.
    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(1)
    expect(backend.lastCall(DELTAS_COMMAND)?.args).toEqual({
      generation: GEN,
      after: 4,
    })
    expect(store().seq).toBe(5)
    expect(statusText("acme.a")).toBe("five")
  })

  it("clears everything and turns the switch off when the backend says extensions are off", async () => {
    backend.answer(SNAPSHOT_COMMAND, snapshot(2, [ext("acme.a", "a1")]))
    backend.answer(DELTAS_COMMAND, batch([]))
    act(() => primeExtensionsEnabled(true))
    renderHook(() => useExtensionsSync())
    await waitFor(() => expect(store().phase).toBe("ready"))
    await settle()

    // The broadcast turning it off was missed; the next read hears it.
    backend.fail(SNAPSHOT_COMMAND, extensionsDisabledError())
    await act(async () => {
      await store().fetchSnapshot()
    })
    await waitFor(() => expect(store().phase).toBe("off"))
    await settle()

    expect(store().enabled).toBe(false)
    expect(store().generation).toBeNull()
    expect(store().extensions.size).toBe(0)
    expect(store().activations.size).toBe(0)
    expect(getExtensionsEnabled()).toBe(false)
    expect(backend.listenerCount(CHANGED)).toBe(0)
    expect(backend.listenerCount(DELTA)).toBe(0)

    // Nothing more goes out, not even on a reconnect.
    backend.answer("get_experimental_settings", { extensions: false })
    const sent = extensionCommands().length
    act(() => backend.reconnect())
    await settle()
    expect(extensionCommands()).toHaveLength(sent)
  })

  it("reads again instead of turning off when the switch came back on during the read", async () => {
    backend.answer(SNAPSHOT_COMMAND, snapshot(2, [ext("acme.a", "a1")]))
    backend.answer(DELTAS_COMMAND, batch([]))
    act(() => primeExtensionsEnabled(true))
    renderHook(() => useExtensionsSync())
    await waitFor(() => expect(store().phase).toBe("ready"))
    await settle()

    const pending = backend.defer(SNAPSHOT_COMMAND)
    const read = store().fetchSnapshot()
    // Off and on again: only the "on" broadcast is heard, and before the
    // answer from while it was off.
    act(() => backend.emit(SWITCH_EVENT, { extensions: true }))
    backend.answer(SNAPSHOT_COMMAND, snapshot(3, [ext("acme.a", "a1")]))
    pending.reject(extensionsDisabledError())
    await act(async () => {
      await read
    })

    await waitFor(() => expect(store().seq).toBe(3))
    expect(store().enabled).toBe(true)
    expect(getExtensionsEnabled()).toBe(true)
    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(3)
  })
})

describe("extensions store: interrupted reads", () => {
  it("catches up from its seq when a failed snapshot read displaced a catch-up", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {})
    await ready(snapshot(5, [ext("acme.a", "a1"), ext("acme.b", "b1")]))
    const displaced = backend.defer(DELTAS_COMMAND)
    const catching = store().catchUp()
    await waitFor(() => expect(displaced.called).toBe(true))

    const pending = backend.defer(SNAPSHOT_COMMAND)
    const read = store().fetchSnapshot()
    backend.answer(
      DELTAS_COMMAND,
      batch([delta(6, "acme.a", activationChange("invalidated"))])
    )
    pending.reject({ code: "network_error", message: "offline" })
    await read
    // The displaced catch-up's answer is void.
    displaced.resolve(batch([]))
    await catching
    await settle()

    expect(store().phase).toBe("error")
    expect(store().seq).toBe(6)
    expect([...store().extensions.keys()]).toEqual(["acme.b"])
    expect(backend.callsTo(DELTAS_COMMAND)).toHaveLength(3)
    expect(backend.lastCall(DELTAS_COMMAND)?.args).toEqual({
      generation: GEN,
      after: 5,
    })
  })

  it("still owes a displaced catch-up after a superseding snapshot read fails", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {})
    await ready(snapshot(5, [ext("acme.a", "a1"), ext("acme.b", "b1")]))
    const displaced = backend.defer(DELTAS_COMMAND)
    const catching = store().catchUp()
    await waitFor(() => expect(displaced.called).toBe(true))

    // A read voids the catch-up; a reconnect's read supersedes that one.
    const first = backend.defer(SNAPSHOT_COMMAND)
    const second = backend.defer(SNAPSHOT_COMMAND)
    const firstRead = store().fetchSnapshot()
    const secondRead = store().fetchSnapshot()
    backend.answer(
      DELTAS_COMMAND,
      batch([delta(6, "acme.a", activationChange("invalidated"))])
    )
    second.reject({ code: "network_error", message: "offline" })
    await secondRead
    first.reject({ code: "network_error", message: "offline" })
    await firstRead
    displaced.resolve(batch([]))
    await catching
    await settle()

    expect(store().seq).toBe(6)
    expect([...store().extensions.keys()]).toEqual(["acme.b"])
    expect(backend.callsTo(DELTAS_COMMAND)).toHaveLength(3)
  })

  it("voids reads still in flight on unmount", async () => {
    backend.answer(DELTAS_COMMAND, batch([]))
    const pending = backend.defer(SNAPSHOT_COMMAND)
    act(() => primeExtensionsEnabled(true))
    const { unmount } = renderHook(() => useExtensionsSync())
    await waitFor(() => expect(pending.called).toBe(true))

    unmount()
    expect(store().request).toBe(0)
    // A "not enabled" answer from before a broadcast nobody heard any more:
    // dropped, the switch untouched.
    pending.reject(extensionsDisabledError())
    await settle()

    expect(getExtensionsEnabled()).toBe(true)
    expect(store().phase).toBe("idle")
    expect(backend.callsTo(SNAPSHOT_COMMAND)).toHaveLength(1)
  })
})

describe("extensions store: backend switch", () => {
  it("voids requests in flight when the backend changes", async () => {
    store().setEnabled(true)
    const pending = backend.defer(SNAPSHOT_COMMAND)
    backend.answer(DELTAS_COMMAND, batch([]))
    const read = store().fetchSnapshot()
    expect(store().request).not.toBe(0)

    resetBackendScopedStores()
    expect(store().request).toBe(0)
    store().setEnabled(true)
    pending.resolve(snapshot(4, [ext("acme.a", "a1")]))
    await read

    expect(store().generation).toBeNull()
    expect(store().extensions.size).toBe(0)
    expect(store().phase).toBe("idle")
    expect(backend.callsTo(DELTAS_COMMAND)).toHaveLength(0)
  })

  it("keeps the request counter running across resets", async () => {
    store().setEnabled(true)
    backend.answer(DELTAS_COMMAND, batch([]))
    const first = backend.defer(SNAPSHOT_COMMAND)
    const firstRead = store().fetchSnapshot()
    const firstNumber = store().request

    resetExtensionsStore()
    store().setEnabled(true)
    const second = backend.defer(SNAPSHOT_COMMAND)
    const secondRead = store().fetchSnapshot()
    const secondNumber = store().request
    expect(secondNumber).toBeGreaterThan(firstNumber)

    // The read from before the reset answers first: not taken for the
    // current one.
    first.resolve(snapshot(3, [ext("acme.old", "o1")]))
    await firstRead
    expect(store().request).toBe(secondNumber)
    expect(store().extensions.size).toBe(0)

    second.resolve(snapshot(8, [ext("acme.new", "n1")]))
    await secondRead
    expect(store().seq).toBe(8)
    expect([...store().extensions.keys()]).toEqual(["acme.new"])
  })
})

describe("extensions store: page target", () => {
  it("remembers the extension page to show and forgets it", () => {
    expect(store().pageTarget).toBeNull()
    store().openPage("ext:acme.a:board")
    expect(store().pageTarget).toBe("ext:acme.a:board")
    store().openPage("ext:dev:acme.a:board")
    expect(store().pageTarget).toBe("ext:dev:acme.a:board")
    store().closePage()
    expect(store().pageTarget).toBeNull()
  })
})

describe("extensions store: selectors", () => {
  function mapOf(
    ...extensions: ExtensionContributions[]
  ): ReadonlyMap<InstanceId, ExtensionContributions> {
    return new Map(
      extensions.map((extension) => [extension.instance, extension])
    )
  }

  it("orders extensions by instance id with the installed copy before its dev link", () => {
    const extensions = mapOf(
      ext("acme.b", "b1"),
      ext("dev:acme.a", "d1"),
      ext("acme.ab", "x1"),
      ext("acme.a", "a1")
    )
    expect(
      selectExtensionList(extensions).map((extension) => extension.instance)
    ).toEqual(["acme.a", "dev:acme.a", "acme.ab", "acme.b"])
    // Within an extension, declaration order.
    const commands = mapOf(
      ext("acme.a", "a1", {
        commands: [
          { id: "zeta", title: { en: "Zeta" } },
          { id: "alpha", title: { en: "Alpha" } },
        ],
      })
    )
    expect(selectCommands(commands).map((entry) => entry.command.id)).toEqual([
      "zeta",
      "alpha",
    ])
  })

  it("finds a panel by key and nothing once it is gone", () => {
    const a = ext("acme.a", "a1")
    const dev = ext("dev:acme.a", "d1")
    const found = selectPanel(mapOf(a, dev), "ext:dev:acme.a:board")
    expect(found?.extension).toBe(dev)
    expect(found?.view.key).toBe("ext:dev:acme.a:board")
    expect(selectPanel(mapOf(a, dev), "ext:acme.a:board")?.extension).toBe(a)

    expect(selectPanel(mapOf(a), "ext:dev:acme.a:board")).toBeNull()
    expect(selectPanel(mapOf(a, dev), "ext:acme.a:nope")).toBeNull()
    expect(selectPanel(mapOf(a), "not-a-key")).toBeNull()
    expect(selectPanel(new Map(), "ext:acme.a:board")).toBeNull()
  })

  it("lists panels by placement", () => {
    const a = ext("acme.a", "a1", {
      panels: [
        panel("acme.a", "board", { placements: ["page"] }),
        panel("acme.a", "side", { placements: ["workspace"] }),
        panel("acme.a", "both", { placements: ["workspace", "page"] }),
      ],
    })
    const b = ext("acme.b", "b1", {
      panels: [
        panel("acme.b", "web", { placements: ["workspace"], ui: "frame" }),
      ],
    })
    const extensions = mapOf(b, a)
    expect(
      selectPanelsFor(extensions, "workspace").map((entry) => entry.view.key)
    ).toEqual(["ext:acme.a:side", "ext:acme.a:both", "ext:acme.b:web"])
    expect(
      selectPanelsFor(extensions, "page").map((entry) => entry.view.key)
    ).toEqual(["ext:acme.a:board", "ext:acme.a:both"])
  })

  it("lists one nav row per extension with its badge above zero", () => {
    const withBadge = ext("acme.a", "a1", {
      panels: [
        panel("acme.a", "side"),
        panel("acme.a", "board", {
          placements: ["page"],
          nav: { badge: true },
        }),
      ],
      navBadges: [{ panel: "board", count: 3, tone: "error" }],
    })
    const zero = ext("acme.b", "b1", {
      navBadges: [{ panel: "board", count: 0, tone: "attention" }],
    })
    const plain = ext("acme.c", "c1", {
      panels: [panel("acme.c", "home", { placements: ["page"], nav: {} })],
    })
    const none = ext("acme.d", "d1", { panels: [panel("acme.d", "side")] })

    const rows = selectNavEntries(mapOf(none, plain, zero, withBadge))
    expect(rows.map((row) => row.view.key)).toEqual([
      "ext:acme.a:board",
      "ext:acme.b:board",
      "ext:acme.c:home",
    ])
    expect(rows[0].badge).toEqual({ panel: "board", count: 3, tone: "error" })
    expect(rows[1].badge).toBeNull()
    expect(rows[2].badge).toBeNull()
  })

  it("leaves hidden status bar items out", () => {
    const a = ext("acme.a", "a1", {
      statusBar: [
        { ...declaredItem("one"), text: "1", hidden: false },
        declaredItem("two"),
        { ...declaredItem("three"), text: "3", hidden: false },
      ],
    })
    const b = ext("acme.b", "b1")
    expect(
      selectStatusBarItems(mapOf(b, a)).map(
        (entry) => `${entry.extension.instance}/${entry.item.id}`
      )
    ).toEqual(["acme.a/one", "acme.a/three"])
  })

  it("reads status bar items and nav badges as they are now when given", () => {
    const extensions = mapOf(ext("acme.a", "a1"))
    expect(
      selectStatusBarItems(
        extensions,
        new Map<InstanceId, StatusBarItem[]>([
          ["acme.a", [{ ...declaredItem("count"), text: "9", hidden: false }]],
        ])
      ).map((entry) => entry.item.text)
    ).toEqual(["9"])
    expect(
      selectNavEntries(
        extensions,
        new Map<InstanceId, NavBadge[]>([
          ["acme.a", [{ panel: "board", count: 2, tone: "error" }]],
        ])
      )[0].badge
    ).toEqual({ panel: "board", count: 2, tone: "error" })
  })

  it("keys themes, terminal themes, quick messages and templates as ext:<instance>:<id>", () => {
    const a = ext("dev:acme.a", "a1", {
      themes: [{ id: "night", title: { en: "Night" } }],
      terminalThemes: [{ id: "amber", title: { en: "Amber" } }],
      quickMessages: [
        { id: "review", title: { en: "Review" }, content: "Please review" },
      ],
      automationTemplates: [
        {
          id: "daily",
          title: { en: "Daily" },
          prompt: "Summarize",
          trigger: "manual",
        },
      ],
    })
    const extensions = mapOf(a)
    expect(selectThemes(extensions).map((entry) => entry.key)).toEqual([
      "ext:dev:acme.a:night",
    ])
    expect(selectTerminalThemes(extensions).map((entry) => entry.key)).toEqual([
      "ext:dev:acme.a:amber",
    ])
    const quick = selectQuickMessages(extensions)
    expect(quick.map((entry) => entry.key)).toEqual(["ext:dev:acme.a:review"])
    expect(quick[0].contribution.content).toBe("Please review")
    expect(quick[0].extension).toBe(a)
    expect(
      selectAutomationTemplates(extensions).map((entry) => entry.key)
    ).toEqual(["ext:dev:acme.a:daily"])
  })

  it("resolves media paths to data URLs", () => {
    const a = ext("acme.a", "a1", {
      icon: "media/icon.png",
      media: { "media/icon.png": "data:image/png;base64,AAAA" },
    })
    expect(selectMediaUrl(a, "media/icon.png")).toBe(
      "data:image/png;base64,AAAA"
    )
    expect(selectMediaUrl(a, "kanban")).toBeNull()
    expect(selectMediaUrl(a, "media/other.png")).toBeNull()
    expect(selectMediaUrl(a, null)).toBeNull()
    expect(selectMediaUrl(a, undefined)).toBeNull()
    expect(selectMediaUrl(a, "constructor")).toBeNull()
    expect(selectMediaUrl(a, "__proto__")).toBeNull()
  })
})

describe("extensions store: several clients and reconnects (plan §11.10)", () => {
  it("gives two clients the same extensions from the same delta stream", async () => {
    const stream = [
      delta(3, "acme.a", statusChange("a1", "three")),
      delta(4, "acme.a", postChange("a1", { count: 4 })),
      delta(5, "acme.a", badgeChange("a1", 5)),
      delta(6, "acme.a", statusChange("a1", "six")),
    ]

    // A client that has been here since seq 2.
    await ready(snapshot(2, [ext("acme.a", "a1")]))
    for (const next of stream) store().applyDelta(next)
    const early = liveAll()
    expect(store().seq).toBe(6)

    // Another one that joined at seq 4: its snapshot already holds 3 and 4,
    // and it hears the same stream (3 and 4 again).
    resetExtensionsStore()
    const atFour = ext("acme.a", "a1", {
      panels: [
        panel(
          "acme.a",
          "board",
          { placements: ["page"], nav: { badge: true } },
          { state: { count: 4 } }
        ),
      ],
      statusBar: [{ ...declaredItem("count"), text: "three", hidden: false }],
    })
    await ready(snapshot(4, [atFour]))
    for (const next of stream) store().applyDelta(next)

    expect(store().seq).toBe(6)
    expect(liveAll()).toEqual(early)
  })

  it("catches up on the deltas sent while it was disconnected", async () => {
    backend.answer(SNAPSHOT_COMMAND, snapshot(2, [ext("acme.a", "a1")]))
    backend.answer(DELTAS_COMMAND, batch([]))
    act(() => primeExtensionsEnabled(true))
    renderHook(() => useExtensionsSync())
    await waitFor(() => expect(store().phase).toBe("ready"))
    await settle()

    // Sent while the socket was down: never heard.
    const missed = [
      delta(3, "acme.a", statusChange("a1", "while away")),
      delta(4, "acme.a", badgeChange("a1", 1)),
    ]
    backend.answer(DELTAS_COMMAND, (args: Record<string, unknown>) =>
      batch(missed.filter((d) => d.seq > Number(args.after)))
    )

    act(() => backend.reconnect())
    await waitFor(() => expect(store().seq).toBe(4))
    expect(statusText("acme.a")).toBe("while away")
    expect(live("acme.a")?.navBadges[0]?.count).toBe(1)

    // Live again: the next delta follows on.
    act(() => backend.emitDelta(delta(5, "acme.a", statusChange("a1", "live"))))
    expect(store().seq).toBe(5)
    expect(statusText("acme.a")).toBe("live")
  })
})
