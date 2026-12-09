import { render, screen, waitFor } from "@testing-library/react"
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
import { listItem, m, Providers } from "./test-fixtures"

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

function renderActions(ref: string) {
  const item = { kind: "extension", ref } as unknown as HarnessItemDetail
  return render(
    <Providers>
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
})
