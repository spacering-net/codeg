import { useEffect } from "react"
import { act, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
vi.mock("sonner", () => ({
  toast: Object.assign(vi.fn(), {
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
  }),
}))
const openHarness = vi.hoisted(() => vi.fn())
vi.mock("@/hooks/use-open-harness", () => ({
  useOpenHarness: () => ({ available: true, openHarness }),
}))

import { useHarnessView } from "@/contexts/harness-view-context"
import type { HarnessSlotStore } from "@/lib/harness-slots"
import type { HarnessItemDetail } from "@/lib/harness/types"
import { resetExtensionsEnabled } from "@/lib/extensions/experimental"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type { ExtensionListItem } from "@/lib/extensions/types.gen"
import { useExtensionsStore } from "@/stores/extensions-store"
import {
  ExtensionInstallActions,
  installedFromItem,
} from "./discover-extension-actions"
import { reloadExtensions } from "./extensions-state"
import { CONSENT, listItem, m, Providers, staged } from "./test-fixtures"

let backend: MockTransport

beforeEach(() => {
  localStorage.clear()
  resetExtensionsEnabled()
  useExtensionsStore.setState({ enabled: true })
  openHarness.mockReset()
  backend = createMockTransport({ mode: "remote" })
  backend.answer("get_experimental_settings", { extensions: true })
})

afterEach(() => {
  resetExtensionsEnabled()
  useExtensionsStore.setState(useExtensionsStore.getInitialState(), true)
})

function fromCatalog(
  spec: string,
  overrides: Partial<ExtensionListItem> = {}
): ExtensionListItem {
  return listItem({
    instance: "codeg.jira",
    title: { en: "Jira" },
    source: { kind: "srn", spec, resolved: "rev 1", official: true },
    ...overrides,
  })
}

let slots: HarnessSlotStore | null = null

function GrabSlots() {
  const view = useHarnessView()
  useEffect(() => {
    slots = view.slots
  }, [view.slots])
  return null
}

function renderActions(ref: string) {
  const item = { kind: "extension", ref } as unknown as HarnessItemDetail
  return render(
    <Providers>
      <GrabSlots />
      <ExtensionInstallActions item={item} installed={null} />
    </Providers>
  )
}

describe("installedFromItem", () => {
  it("matches the catalog item an install came from, pinned or not", () => {
    const latest = fromCatalog("srn:spacering-net/jira")
    const pinned = fromCatalog("srn:Spacering-Net/Jira@3", {
      instance: "codeg.jira2",
    })
    const npm = listItem()
    expect(installedFromItem([npm, latest], "spacering-net/jira")).toBe(latest)
    expect(installedFromItem([npm, pinned], "spacering-net/jira")).toBe(pinned)
    expect(installedFromItem([npm, latest], "spacering-net/sentry")).toBeNull()
    // Not from the catalog, even with a spec that reads like it.
    expect(
      installedFromItem(
        [
          listItem({
            source: {
              kind: "npm",
              spec: "srn:spacering-net/jira",
              resolved: "x",
              official: false,
            },
          }),
        ],
        "spacering-net/jira"
      )
    ).toBeNull()
    expect(installedFromItem(null, "spacering-net/jira")).toBeNull()
  })
})

describe("Discover extension actions", () => {
  it("offers Install while the item is not installed", async () => {
    backend.answer("extensions_list", [listItem()])
    renderActions("spacering-net/jira")

    expect(
      await screen.findByRole("button", { name: m.discover.install })
    ).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: m.discover.manage })).toBeNull()
  })

  it("offers Manage once installed, and Update when a newer version is out", async () => {
    backend.answer("extensions_list", [fromCatalog("srn:spacering-net/jira")])
    const first = renderActions("spacering-net/jira")

    const manage = await screen.findByRole("button", {
      name: m.discover.manage,
    })
    expect(
      screen.queryByRole("button", { name: m.discover.install })
    ).toBeNull()
    expect(screen.queryByRole("button", { name: m.discover.update })).toBeNull()
    const user = userEvent.setup()
    await user.click(manage)
    expect(openHarness).toHaveBeenCalledWith({
      section: "extensions",
      instance: "codeg.jira",
    })
    first.unmount()

    backend.answer("extensions_list", [
      fromCatalog("srn:spacering-net/jira", {
        update: {
          kind: "available",
          version: "0.2.0",
          resolved: { kind: "dir", path: "/x" },
        },
      }),
    ])
    // A new Harness view: its list is read afresh.
    renderActions("spacering-net/jira")
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: m.discover.update })
      ).toBeInTheDocument()
    )
    expect(
      screen.getByRole("button", { name: m.discover.manage })
    ).toBeInTheDocument()
  })

  it("keeps the consent dialog through a list that says installed before the install returns", async () => {
    backend.answer("extensions_list", [])
    backend.answer(
      "extensions_preview_install",
      staged({ id: "codeg.jira", title: { en: "Jira" } }, "p-jira")
    )
    const confirm = backend.defer("extensions_confirm_install")
    renderActions("spacering-net/jira")
    const user = userEvent.setup()

    await user.click(
      await screen.findByRole("button", { name: m.discover.install })
    )
    const install = await screen.findByRole("button", {
      name: m.preview.confirm.install,
    })
    await user.click(install)
    await waitFor(() => expect(confirm.called).toBe(true))

    // The backend's list already has it while the confirmation is pending.
    backend.answer("extensions_list", [fromCatalog("srn:spacering-net/jira")])
    await act(async () => {
      await reloadExtensions(slots!)
    })
    // Behind the open (modal) dialog, so hidden from the accessibility tree.
    expect(
      await screen.findByRole("button", {
        name: m.discover.manage,
        hidden: true,
      })
    ).toBeInTheDocument()
    // The same dialog, still busy with the same install.
    expect(
      screen.getByRole("button", { name: m.preview.confirm.install })
    ).toBeDisabled()

    confirm.resolve({
      id: "codeg.jira",
      version: "1.2.0",
      enabled: true,
      settingsNeedRepair: false,
    })
    await waitFor(() =>
      expect(
        screen.queryByRole("button", { name: m.preview.confirm.install })
      ).toBeNull()
    )
    expect(backend.callsTo("extensions_confirm_install")).toHaveLength(1)
    expect(confirm.call?.args).toEqual({
      previewId: "p-jira",
      consent: CONSENT,
    })
    expect(
      screen.getByRole("button", { name: m.discover.manage })
    ).toBeInTheDocument()
  })
})
