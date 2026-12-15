import { useState } from "react"
import { act, render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const toasts = vi.hoisted(() => ({
  success: vi.fn(),
  error: vi.fn(),
  info: vi.fn(),
  warning: vi.fn(),
}))
vi.mock("sonner", () => ({ toast: Object.assign(vi.fn(), toasts) }))

import { useHarnessView } from "@/contexts/harness-view-context"
import type { HarnessSlotStore } from "@/lib/harness-slots"
import { resetExtensionsEnabled } from "@/lib/extensions/experimental"
import { useExtensionsStore } from "@/stores/extensions-store"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type { IndexListing, SourceSpec } from "@/lib/extensions/types.gen"
import { DiscoverSection } from "../discover/discover-section"
import { HarnessChromeActions } from "../harness-chrome-actions"
import { DiscoverIndexEntries } from "./discover-index-entries"
import {
  DiscoverSourceSwitch,
  type DiscoverSource,
} from "./discover-source-switch"
import { ExtensionDialogs } from "./extension-dialogs"
import {
  loadIndexEntries,
  reloadExtensions,
  shortIndexUrl,
  shownIndexUrl,
} from "./extensions-state"
import {
  fill,
  indexStatus,
  listItem,
  m,
  Providers,
  sourcesView,
  staged,
} from "./test-fixtures"

let backend: MockTransport

const ACME = "https://ext.acme.dev/codeg/index.json"
const TEST = "http://10.0.4.7:8080/index.json"

const LATEST: SourceSpec = {
  kind: "index",
  indexUrl: ACME,
  inner: {
    kind: "npm",
    package: "@acme/linear-board",
    selector: { kind: "exact", version: "1.2.0" },
  },
  expect: { id: "acme.linear-board", version: "1.2.0" },
}

const listing: IndexListing = {
  url: ACME,
  name: "ACME internal",
  entries: [
    {
      entry: {
        id: "acme.linear-board",
        title: { en: "Linear board" },
        description: { en: "Issues as a board." },
      },
      latest: LATEST,
    },
    {
      entry: { id: "acme.release", title: { en: "Release check" } },
      latest: null,
    },
  ],
}

beforeEach(() => {
  localStorage.clear()
  resetExtensionsEnabled()
  // The switch as the window's ExtensionsSync mirrors it.
  useExtensionsStore.setState({ enabled: true })
  backend = createMockTransport({ mode: "tauri" })
  backend.answer("get_experimental_settings", { extensions: true })
  backend.answer(
    "extensions_sources_get",
    sourcesView({
      indexes: [
        indexStatus(ACME, { indexName: "ACME internal" }),
        indexStatus(TEST, {
          subscription: { url: TEST, name: "Test env", addedAtMs: 2 },
        }),
      ],
    })
  )
})

afterEach(() => {
  resetExtensionsEnabled()
  useExtensionsStore.setState(useExtensionsStore.getInitialState(), true)
})

/** Hands the view's slot store out, to do what another page would. */
function Slots({ onSlots }: { onSlots: (slots: HarnessSlotStore) => void }) {
  onSlots(useHarnessView().slots)
  return null
}

function Switch({ onChange }: { onChange: (next: DiscoverSource) => void }) {
  const [value, setValue] = useState<DiscoverSource>("official")
  return (
    <DiscoverSourceSwitch
      value={value}
      onChange={(next) => {
        onChange(next)
        setValue(next)
      }}
    />
  )
}

describe("harness discover sources", () => {
  it("switches between official and each added index", async () => {
    const onChange = vi.fn()
    render(
      <Providers>
        <Switch onChange={onChange} />
      </Providers>
    )
    const user = userEvent.setup()

    const official = await screen.findByRole("radio", {
      name: m.discover.official,
    })
    expect(official).toBeChecked()
    // Named by the index's own name, or by the one the user gave it.
    const acme = screen.getByRole("radio", { name: "ACME internal" })
    const test = screen.getByRole("radio", { name: "Test env" })

    await user.click(acme)
    expect(onChange).toHaveBeenLastCalledWith({ index: ACME })
    await waitFor(() => expect(acme).toBeChecked())

    await user.click(test)
    expect(onChange).toHaveBeenLastCalledWith({ index: TEST })

    await user.click(official)
    expect(onChange).toHaveBeenLastCalledWith("official")
  })

  it("names an index the backend has not fetched yet by a short, credential-free address, then by its name once read", async () => {
    // After a restart the backend may not know an index's name yet: the
    // switch shows neither the whole address nor its token.
    const GITLAB =
      "https://gitlab.acme.dev/codeg/index-repo/-/raw/main/index.json?private_token=s3cret"
    backend.answer(
      "extensions_sources_get",
      sourcesView({ indexes: [indexStatus(GITLAB)] })
    )
    backend.answer("extensions_index_entries", {
      ...listing,
      url: GITLAB,
      name: "ACME internal",
    })
    let slots: HarnessSlotStore | null = null
    render(
      <Providers>
        <Slots onSlots={(store) => (slots = store)} />
        <Switch onChange={() => {}} />
      </Providers>
    )

    const short = await screen.findByRole("radio", {
      name: "gitlab.acme.dev/codeg/index-repo",
    })
    expect(short).toHaveAttribute(
      "title",
      "https://gitlab.acme.dev/codeg/index-repo/-/raw/main/index.json"
    )

    // Reading its entries fetched it: the switch takes the listing's name
    // without reading the sources again.
    await act(() => loadIndexEntries(slots!, GITLAB))
    expect(
      await screen.findByRole("radio", { name: "ACME internal" })
    ).toBeInTheDocument()
    expect(
      backend.commands().filter((c) => c === "extensions_sources_get")
    ).toHaveLength(1)
    expect(document.body).not.toHaveTextContent("s3cret")
  })

  it("lists an index with the catalog switched off, and says only the catalog is closed", async () => {
    // D39: `CODEG_HARNESS=off` closes the official center only; Discover
    // stays for the indexes (the page remembered it).
    localStorage.setItem("workspace:harness-section", "discover")
    backend.answer("extensions_index_entries", listing)
    // Asked on every visit (the only Harness command the page sends).
    backend.answer("harness_status", {
      enabled: false,
      origin: "https://spacering.net",
    })
    render(
      <Providers discoverEnabled={false}>
        <HarnessChromeActions buttonClassName="" iconClassName="" />
        <DiscoverSection />
      </Providers>
    )
    const user = userEvent.setup()

    const closed = await screen.findByRole("alert")
    expect(closed).toHaveTextContent(m.discover.catalogOff)
    // No catalog search box: there is no catalog to search.
    expect(screen.queryByRole("textbox")).toBeNull()
    // Refreshing the closed catalog reads nothing.
    await user.click(
      screen.getByRole("button", { name: "Load the catalog again" })
    )

    await user.click(
      await screen.findByRole("radio", { name: "ACME internal" })
    )
    expect(
      await screen.findByRole("list", {
        name: fill(m.discover.entries, { name: "ACME internal" }),
      })
    ).toBeInTheDocument()
    // Nothing was asked of the catalog.
    expect(
      backend
        .commands()
        .filter(
          (command) =>
            command.startsWith("harness_") && command !== "harness_status"
        )
    ).toEqual([])
  })

  it("lists an index's entries with the index name", async () => {
    backend.answer("extensions_index_entries", listing)
    render(
      <Providers>
        <DiscoverIndexEntries url={ACME} />
      </Providers>
    )

    const list = await screen.findByRole("list", {
      name: fill(m.discover.entries, { name: "ACME internal" }),
    })
    expect(backend.lastCall("extensions_index_entries")?.args).toEqual({
      url: ACME,
    })
    const card = within(list).getByRole("listitem", { name: "Linear board" })
    expect(card).toHaveTextContent(
      fill(m.discover.fromIndex, { name: "ACME internal" })
    )
    expect(card).toHaveTextContent(m.source.notReviewed)
    expect(card).toHaveTextContent("1.2.0")
    // An entry with nothing to install cannot be installed.
    const release = within(list).getByRole("listitem", {
      name: "Release check",
    })
    expect(
      within(release).getByRole("button", { name: m.discover.install })
    ).toBeDisabled()
  })

  it("installs an index entry through its latest source", async () => {
    backend.answer("extensions_index_entries", listing)
    backend.answer(
      "extensions_preview_install",
      staged({ id: "acme.linear-board", title: { en: "Linear board" } })
    )
    backend.answer("extensions_discard_preview", null)
    backend.answer("extensions_list", [])
    render(
      <Providers>
        <DiscoverIndexEntries url={ACME} />
        <ExtensionDialogs />
      </Providers>
    )
    const user = userEvent.setup()

    const card = await screen.findByRole("listitem", { name: "Linear board" })
    await user.click(
      within(card).getByRole("button", { name: m.discover.install })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_preview_install")?.args).toEqual({
        source: LATEST,
      })
    )
    // The same consent dialog as every other install.
    expect(
      await screen.findByText(
        fill(m.preview.title.install, { title: "Linear board" })
      )
    ).toBeInTheDocument()
  })

  it("follows installs and uninstalls made after the listing was read", async () => {
    // The listing was read while the entry was installed; it is not read
    // again (#1486).
    backend.answer("extensions_index_entries", {
      ...listing,
      entries: [{ ...listing.entries[0], installedVersion: "1.2.0" }],
    })
    const installed = listItem({
      instance: "acme.linear-board",
      version: "1.2.0",
      title: { en: "Linear board" },
    })
    backend.answer("extensions_list", [installed])
    let slots: HarnessSlotStore | null = null
    render(
      <Providers>
        <Slots onSlots={(store) => (slots = store)} />
        <DiscoverIndexEntries url={ACME} />
      </Providers>
    )

    const card = await screen.findByRole("listitem", { name: "Linear board" })
    await waitFor(() =>
      expect(card).toHaveTextContent(
        fill(m.discover.installed, { version: "1.2.0" })
      )
    )
    expect(
      within(card).getByRole("button", { name: m.rowActions.reinstall })
    ).toBeInTheDocument()
    // The page read the installed list itself (nobody had yet).
    expect(backend.commands()).toContain("extensions_list")

    // Uninstalled in the Extensions section: its list is read again.
    backend.answer("extensions_list", [])
    await reloadExtensions(slots!)
    await waitFor(() =>
      expect(
        within(card).getByRole("button", { name: m.discover.install })
      ).toBeInTheDocument()
    )
    expect(card).not.toHaveTextContent(
      fill(m.discover.installed, { version: "1.2.0" })
    )

    // Installed again (from this card or anywhere else).
    backend.answer("extensions_list", [installed])
    await reloadExtensions(slots!)
    await waitFor(() =>
      expect(
        within(card).getByRole("button", { name: m.rowActions.reinstall })
      ).toBeInTheDocument()
    )
    // The listing itself was read once.
    expect(
      backend.commands().filter((c) => c === "extensions_index_entries")
    ).toHaveLength(1)
  })
})

describe("index addresses", () => {
  it("shortens an address to its host and first folders", () => {
    expect(
      shortIndexUrl(
        "https://gitlab.acme.dev/codeg/index-repo/-/raw/main/index.json"
      )
    ).toBe("gitlab.acme.dev/codeg/index-repo")
    expect(
      shortIndexUrl(
        "https://raw.githubusercontent.com/acme/index/main/index.json"
      )
    ).toBe("raw.githubusercontent.com/acme/index")
    expect(shortIndexUrl("http://10.0.4.7:8080/index.json")).toBe(
      "10.0.4.7:8080"
    )
    expect(shortIndexUrl("https://ext.acme.dev/codeg/index.json")).toBe(
      "ext.acme.dev/codeg"
    )
  })

  it("never shows a user, password, query or fragment", () => {
    const url = "https://me:pw@ext.acme.dev/index.json?token=abc#top"
    expect(shortIndexUrl(url)).toBe("ext.acme.dev")
    expect(shownIndexUrl(url)).toBe("https://ext.acme.dev/index.json")
  })
})
