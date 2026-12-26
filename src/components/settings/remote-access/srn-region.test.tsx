import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { useState } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { srnRegion, srnRegionStatus } from "@/lib/remote-access/testing"
import type {
  RelayLinkStatus,
  RelaySrnRegionStatus,
  RelayStatus,
} from "@/lib/remote-access/types"

const relayApi = vi.hoisted(() => ({
  setRelaySrnEnabled: vi.fn<(enabled: boolean) => Promise<unknown>>(),
  setSrnRegion: vi.fn<(regionId: string) => Promise<unknown>>(),
  refreshSrnRegions: vi.fn<() => Promise<unknown>>(),
  measureSrnRegions: vi.fn<() => Promise<unknown>>(),
  getSrnAccountAutoApprove: vi.fn<() => Promise<boolean>>(),
  setSrnAccountAutoApprove: vi.fn<(enabled: boolean) => Promise<boolean>>(),
  addOwnRelay: vi.fn<(p: unknown) => Promise<unknown>>(),
  updateOwnRelay: vi.fn<(p: unknown) => Promise<unknown>>(),
  removeOwnRelay: vi.fn<(id: string) => Promise<void>>(),
  resetRelayIdentity: vi.fn<() => Promise<unknown>>(),
}))
vi.mock("@/lib/remote-access/api", () => relayApi)
vi.mock("@/lib/platform", () => ({
  openUrl: vi.fn(),
  subscribe: vi.fn(() => Promise.resolve(() => {})),
}))
vi.mock("@/lib/api", () => ({ getSrnInstanceAccount: vi.fn() }))
vi.mock("@/lib/srn-account/instance", () => ({
  startInstanceSignIn: vi.fn(),
  reopenInstanceSignIn: vi.fn(),
}))
vi.mock("next/navigation", () => ({ useRouter: () => ({ push: vi.fn() }) }))
const toast = vi.hoisted(() => ({ error: vi.fn(), success: vi.fn() }))
vi.mock("sonner", () => ({ toast }))

import { SrnRelayRow } from "./relay-access-card"
import { SrnRegionDialog } from "./srn-region"
import { useSrnSwitch } from "./use-srn-switch"
import enMessages from "@/i18n/messages/en.json"

const CN = srnRegion({ id: "cn", name: "Mainland China" })
const JP = srnRegion({ id: "jp", name: "Japan", names: {} })
const US = srnRegion({ id: "us", name: "United States", names: {} })
const EU = srnRegion({ id: "eu", name: "Europe", names: {}, retired: true })

/** Every region measured from this computer. */
const MEASURED = [
  { ...CN, rttMs: 35, reachable: true },
  { ...JP, rttMs: 82, reachable: true },
  { ...US, rttMs: null, reachable: false },
  // Fastest, but retiring: never suggested.
  { ...EU, rttMs: 10, reachable: true },
]

function srnLink(overrides: Partial<RelayLinkStatus> = {}): RelayLinkStatus {
  return {
    id: "srn",
    kind: "srn",
    name: "SpaceRing",
    url: "https://cn-2.relay.codeg.app",
    enabled: true,
    state: "online",
    error: null,
    limits: null,
    tier: null,
    region: null,
    shell: true,
    ...overrides,
  }
}

function relay(
  region: Partial<RelaySrnRegionStatus> = {},
  link: Partial<RelayLinkStatus> = {}
): RelayStatus {
  return {
    enabled: true,
    hostId: "abcdefghijklmnopqrstuvwxyz",
    srn: { signedIn: true, needsScope: false, displayName: "xggz" },
    links: [srnLink(link)],
    maxOwnRelays: 5,
    useProxy: true,
    clockSkewSecs: null,
    onlineDevices: 0,
    pairing: null,
    srnRegion: srnRegionStatus({
      selected: "cn",
      selectedState: "ok",
      node: "cn-2",
      regions: MEASURED,
      ...region,
    }),
  }
}

const refresh = vi.fn(async () => {})

/** The SpaceRing row as the page wires it, expanded: its switch, and the
 *  region dialog the page mounts when it is asked for. */
function Row({ status }: { status: RelayStatus }) {
  const srn = useSrnSwitch(status, refresh)
  const [open, setOpen] = useState(true)
  return (
    <>
      <SrnRelayRow
        status={status}
        refresh={refresh}
        srn={srn}
        open={open}
        onOpenChange={setOpen}
      />
      {srn.choosingRegion ? (
        <SrnRegionDialog
          status={status}
          onOpenChange={srn.setChoosingRegion}
          onDone={() => void refresh()}
        />
      ) : null}
    </>
  )
}

function card(status: RelayStatus) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <Row status={status} />
    </NextIntlClientProvider>
  )
}

function mount(status: RelayStatus) {
  return render(card(status))
}

function regionTrigger() {
  return screen.getByRole("combobox", { name: "SpaceRing region" })
}

function openRegionMenu() {
  fireEvent.keyDown(regionTrigger(), { key: "Enter" })
  return screen.getByRole("listbox")
}

function menuOptions(): string[] {
  const menu = openRegionMenu()
  return within(menu)
    .getAllByRole("option")
    .map((option) => option.textContent ?? "")
}

beforeEach(() => {
  vi.clearAllMocks()
  relayApi.setSrnRegion.mockResolvedValue(undefined)
  relayApi.setRelaySrnEnabled.mockResolvedValue(undefined)
  relayApi.refreshSrnRegions.mockResolvedValue(relay())
  relayApi.measureSrnRegions.mockResolvedValue(relay())
  relayApi.getSrnAccountAutoApprove.mockResolvedValue(false)
})

afterEach(() => {
  vi.useRealTimers()
})

describe("SpaceRing region picker", () => {
  it("shows the region in use with its latency, never the node", () => {
    mount(relay())
    expect(regionTrigger()).toHaveTextContent("Mainland China · 35 ms")
    expect(
      screen.getByText("Online · Mainland China · 35 ms")
    ).toBeInTheDocument()
    expect(
      screen.getByText(
        "Choose one close to you and your devices; paired devices follow when you change it"
      )
    ).toBeInTheDocument()
    expect(screen.queryByText(/cn-2/)).not.toBeInTheDocument()
    expect(screen.queryByRole("status")).not.toBeInTheDocument()
  })

  it("names regions in the app's language", () => {
    const named = { ...MEASURED[0], names: { en: "China (mainland)" } }
    mount(relay({ regions: [named, ...MEASURED.slice(1)] }))
    expect(regionTrigger()).toHaveTextContent("China (mainland) · 35 ms")
  })

  it("choosing a region asks the backend to switch to it", async () => {
    let finish: () => void = () => {}
    relayApi.setSrnRegion.mockReturnValue(
      new Promise<void>((resolve) => {
        finish = resolve
      })
    )
    mount(relay())

    fireEvent.click(
      within(openRegionMenu()).getByRole("option", { name: "Japan · 82 ms" })
    )
    expect(relayApi.setSrnRegion).toHaveBeenCalledWith("jp")
    expect(screen.getByRole("status")).toHaveTextContent("Switching to Japan…")

    await act(async () => finish())
    await waitFor(() => expect(refresh).toHaveBeenCalled())
  })

  it("offers retired regions only while they are the one in use", () => {
    const view = mount(relay())
    expect(menuOptions()).toEqual([
      "Mainland China · 35 ms",
      "Japan · 82 ms",
      "United States · Unreachable",
    ])
    view.unmount()

    mount(relay({ selected: "eu", selectedState: "retired" }))
    const options = menuOptions()
    expect(options).toHaveLength(4)
    expect(options[3]).toContain("Europe · 10 ms")
    expect(options[3]).toContain("Retiring soon")
  })

  it("measures latencies in the background as it shows and as the menu opens", async () => {
    let finish: () => void = () => {}
    relayApi.measureSrnRegions.mockReturnValue(
      new Promise((resolve) => {
        finish = () => resolve(relay())
      })
    )
    mount(relay())
    expect(relayApi.measureSrnRegions).toHaveBeenCalledTimes(1)
    // Nothing waits for it: the list is there and the refresh is not held.
    expect(screen.getByRole("button", { name: "Refresh" })).not.toBeDisabled()
    expect(menuOptions()).toEqual([
      "Mainland China · 35 ms",
      "Japan · 82 ms",
      "United States · Unreachable",
    ])
    expect(relayApi.measureSrnRegions).toHaveBeenCalledTimes(2)
    expect(relayApi.refreshSrnRegions).not.toHaveBeenCalled()
    await act(async () => finish())
  })

  it("keeps working when the latencies can't be measured", async () => {
    relayApi.measureSrnRegions.mockRejectedValue(new Error("refused"))
    mount(relay())
    await act(async () => {})
    expect(regionTrigger()).toHaveTextContent("Mainland China · 35 ms")
    expect(toast.error).not.toHaveBeenCalled()
  })

  it.each<[string, Partial<RelaySrnRegionStatus>, string]>([
    ["a switch under way", { switching: { to: "jp" } }, "Switching to Japan…"],
    [
      "a failed switch",
      { lastSwitch: { from: "cn", to: "jp", ok: false, at: 1_765_000_000 } },
      "Couldn't switch; still using Mainland China",
    ],
    [
      "the region retiring",
      { selected: "eu", selectedState: "retired" },
      "Europe will stop service soon. Choose another region.",
    ],
    [
      "the region gone",
      { selected: "xx", selectedState: "missing" },
      "The selected region is no longer in service. Choose another region.",
    ],
    [
      "a failed refresh",
      { refreshError: "timed out" },
      "Couldn't get the latest region list; using the saved one.",
    ],
  ])("says so in one line: %s", (_case, region, text) => {
    mount(relay(region))
    expect(screen.getAllByRole("status")).toHaveLength(1)
    expect(screen.getByRole("status")).toHaveTextContent(text)
    expect(screen.queryByText(/cn-2/)).not.toBeInTheDocument()
  })

  it("refreshes at most once every 10 seconds", async () => {
    vi.useFakeTimers()
    mount(relay())
    const button = screen.getByRole("button", { name: "Refresh" })

    fireEvent.click(button)
    fireEvent.click(button)
    expect(relayApi.refreshSrnRegions).toHaveBeenCalledTimes(1)
    await act(async () => {})
    expect(refresh).toHaveBeenCalledTimes(1)
    expect(button).toBeDisabled()

    act(() => {
      vi.advanceTimersByTime(9_999)
    })
    expect(button).toBeDisabled()
    act(() => {
      vi.advanceTimersByTime(1)
    })
    expect(button).not.toBeDisabled()

    fireEvent.click(button)
    expect(relayApi.refreshSrnRegions).toHaveBeenCalledTimes(2)
  })

  it("stays off while a refresh runs, however long", async () => {
    vi.useFakeTimers()
    let finish: () => void = () => {}
    relayApi.refreshSrnRegions.mockReturnValue(
      new Promise<void>((resolve) => {
        finish = resolve
      })
    )
    mount(relay())
    const button = screen.getByRole("button", { name: "Refresh" })

    fireEvent.click(button)
    act(() => {
      vi.advanceTimersByTime(30_000)
    })
    expect(button).toBeDisabled()
    await act(async () => finish())
    expect(button).not.toBeDisabled()
  })
})

/** Signed in, SpaceRing off, no region chosen and no list yet. */
function fresh(): RelayStatus {
  return relay(
    { selected: null, selectedState: "unset", node: null, regions: [] },
    { enabled: false, state: "off", url: null }
  )
}

describe("SpaceRing first turned on", () => {
  it("shows each latency as soon as it is in", async () => {
    relayApi.refreshSrnRegions.mockReturnValue(new Promise(() => {}))
    mount(
      relay(
        {
          selected: null,
          selectedState: "unset",
          node: null,
          regions: [{ ...CN, rttMs: 35, reachable: true }, JP],
        },
        { enabled: false, state: "off", url: null }
      )
    )

    fireEvent.click(screen.getByRole("switch", { name: "SpaceRing relay" }))
    const dialog = await screen.findByRole("dialog")
    expect(within(dialog).getByText("35 ms")).toBeInTheDocument()
    expect(within(dialog).getAllByLabelText("Measuring latency…")).toHaveLength(
      1
    )
  })

  it("asks for a region first, suggesting the fastest reachable one", async () => {
    mount(fresh())

    fireEvent.click(screen.getByRole("switch", { name: "SpaceRing relay" }))
    const dialog = await screen.findByRole("dialog")
    expect(within(dialog).getByText("Choose a region")).toBeInTheDocument()
    expect(
      within(dialog).getByText(
        "Choose a region close to you and your devices. You can change it at any time; paired devices follow automatically."
      )
    ).toBeInTheDocument()
    expect(relayApi.refreshSrnRegions).toHaveBeenCalledTimes(1)
    expect(relayApi.setRelaySrnEnabled).not.toHaveBeenCalled()

    const china = await within(dialog).findByRole("radio", {
      name: /Mainland China/,
    })
    await waitFor(() => expect(china).toBeChecked())
    expect(
      within(dialog).queryByRole("radio", { name: /Europe/ })
    ).not.toBeInTheDocument()
    expect(within(dialog).getByText("35 ms · Recommended")).toBeInTheDocument()

    fireEvent.click(within(dialog).getByRole("button", { name: "Turn on" }))
    await waitFor(() =>
      expect(relayApi.setRelaySrnEnabled).toHaveBeenCalledWith(true)
    )
    expect(relayApi.setSrnRegion).toHaveBeenCalledWith("cn")
    const [setRegionOrder] = relayApi.setSrnRegion.mock.invocationCallOrder
    const [enableOrder] = relayApi.setRelaySrnEnabled.mock.invocationCallOrder
    expect(setRegionOrder).toBeLessThan(enableOrder)
    await waitFor(() =>
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
    )
    expect(refresh).toHaveBeenCalled()
  })

  it("lets the user pick another region, reachable or not", async () => {
    mount(fresh())
    fireEvent.click(screen.getByRole("switch", { name: "SpaceRing relay" }))
    const dialog = await screen.findByRole("dialog")
    const china = await within(dialog).findByRole("radio", {
      name: /Mainland China/,
    })
    await waitFor(() => expect(china).toBeChecked())

    fireEvent.click(
      within(dialog).getByRole("radio", { name: /United States/ })
    )
    fireEvent.click(within(dialog).getByRole("button", { name: "Turn on" }))
    await waitFor(() =>
      expect(relayApi.setSrnRegion).toHaveBeenCalledWith("us")
    )
  })

  it("asks for a region when turning on finds none was chosen", async () => {
    relayApi.setRelaySrnEnabled.mockRejectedValue({
      code: "invalid_input",
      message: "no region",
      detail: "srn_region_unset",
    })
    mount(relay({}, { enabled: false, state: "off" }))

    fireEvent.click(screen.getByRole("switch", { name: "SpaceRing relay" }))
    await waitFor(() =>
      expect(relayApi.setRelaySrnEnabled).toHaveBeenCalledWith(true)
    )
    expect(await screen.findByRole("dialog")).toHaveTextContent(
      "Choose a region"
    )
    expect(toast.error).not.toHaveBeenCalled()
  })

  it("offers another region while off when the chosen one failed", async () => {
    const view = mount(fresh())
    expect(
      screen.queryByRole("combobox", { name: "SpaceRing region" })
    ).not.toBeInTheDocument()
    view.unmount()

    // Off with a region chosen and nothing wrong: only the switch.
    const quiet = mount(relay({}, { enabled: false, state: "off" }))
    expect(
      screen.queryByRole("combobox", { name: "SpaceRing region" })
    ).not.toBeInTheDocument()
    quiet.unmount()

    // Turning on failed in the chosen region: SpaceRing stays off, and
    // another region can be chosen before trying again.
    mount(
      relay(
        { lastSwitch: { from: "cn", to: "jp", ok: false, at: 1_765_000_000 } },
        { enabled: false, state: "off" }
      )
    )
    fireEvent.click(
      within(openRegionMenu()).getByRole("option", { name: "Japan · 82 ms" })
    )
    await waitFor(() =>
      expect(relayApi.setSrnRegion).toHaveBeenCalledWith("jp")
    )
  })

  it("keeps the dialog when the region could not be saved", async () => {
    relayApi.setSrnRegion.mockRejectedValue(new Error("boom"))
    mount(fresh())
    fireEvent.click(screen.getByRole("switch", { name: "SpaceRing relay" }))
    const dialog = await screen.findByRole("dialog")
    const china = await within(dialog).findByRole("radio", {
      name: /Mainland China/,
    })
    await waitFor(() => expect(china).toBeChecked())

    fireEvent.click(within(dialog).getByRole("button", { name: "Turn on" }))
    await waitFor(() => expect(toast.error).toHaveBeenCalled())
    expect(relayApi.setRelaySrnEnabled).not.toHaveBeenCalled()
    expect(screen.getByRole("dialog")).toBeInTheDocument()
  })
})
