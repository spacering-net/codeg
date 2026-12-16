import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type {
  DirectDevice,
  DirectDevicesRemoved,
  RelayDevice,
} from "@/lib/remote-access/types"

const api = vi.hoisted(() => ({
  removeDirectDevice: vi.fn<(id: number) => Promise<void>>(),
  removeAllDirectDevices: vi.fn<() => Promise<DirectDevicesRemoved>>(),
  removeRelayDevice: vi.fn<(id: number) => Promise<void>>(),
  renameRelayDevice: vi.fn<(id: number, name: string) => Promise<unknown>>(),
}))
vi.mock("@/lib/remote-access/api", () => api)
const toast = vi.hoisted(() => ({ error: vi.fn(), success: vi.fn() }))
vi.mock("sonner", () => ({ toast }))
const auth = vi.hoisted(() => ({ refusedFull: false }))
vi.mock("@/lib/transport/web-auth", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport/web-auth")>()),
  deviceRegistrationRefusedFull: () => auth.refusedFull,
}))

import { DevicesSection } from "./devices-section"
import enMessages from "@/i18n/messages/en.json"

const HOUR = 3_600_000

function direct(overrides: Partial<DirectDevice> = {}): DirectDevice {
  return {
    id: 1,
    name: "MacBook Air · Chrome",
    userAgent: "Mozilla/5.0 (Macintosh) Chrome/140",
    createdAt: Date.UTC(2026, 10, 1),
    lastSeenAt: Date.now(),
    online: true,
    current: false,
    ...overrides,
  }
}

function paired(overrides: Partial<RelayDevice> = {}): RelayDevice {
  return {
    id: 7,
    name: "iPhone · Safari",
    userAgent: "Mozilla/5.0 (iPhone)",
    pairedAt: Date.UTC(2026, 11, 15),
    lastSeenAt: Date.now(),
    online: false,
    viaRelayId: null,
    lastRelayId: null,
    excludedFrom: [],
    push: false,
    ...overrides,
  }
}

const refreshDevices = vi.fn(async () => {})
const refreshDirect = vi.fn(async () => {})

function mount(
  props: {
    devices?: RelayDevice[]
    directDevices?: DirectDevice[] | null
    directOn?: boolean
    served?: boolean
  } = {}
) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <DevicesSection
        relayStatus={undefined}
        devices={props.devices ?? []}
        refreshDevices={refreshDevices}
        directOn={props.directOn ?? true}
        directDevices={props.directDevices}
        refreshDirectDevices={refreshDirect}
        served={props.served ?? false}
      />
    </NextIntlClientProvider>
  )
}

const IPAD = direct({
  id: 3,
  name: "iPad · Safari",
  userAgent: "Mozilla/5.0 (iPad)",
})

const OFFICE = direct({
  id: 2,
  name: "Office PC · Edge",
  userAgent: "Mozilla/5.0 (Windows NT 10.0) Edg/140",
  online: false,
  lastSeenAt: Date.now() - 5 * 24 * HOUR,
})

beforeEach(() => {
  vi.clearAllMocks()
  auth.refusedFull = false
  api.removeDirectDevice.mockResolvedValue(undefined)
  api.removeAllDirectDevices.mockResolvedValue({ removedSelf: false })
})

describe("DevicesSection", () => {
  it("marks a relay device that has push turned on", () => {
    mount({
      devices: [
        paired(),
        paired({ id: 8, name: "Pixel 8 · Chrome", push: true }),
      ],
    })
    expect(screen.getAllByText("Push")).toHaveLength(1)
    const pixel = screen.getByText("Pixel 8 · Chrome").parentElement
    expect(pixel).toHaveTextContent("Push")
  })

  it("lists direct-access devices one by one, and the rules", () => {
    mount({ directDevices: [direct({ current: true }), OFFICE, IPAD] })

    expect(screen.getByText("MacBook Air · Chrome")).toBeInTheDocument()
    expect(screen.getByText("Office PC · Edge")).toBeInTheDocument()
    expect(screen.getByText("This device")).toBeInTheDocument()
    expect(screen.getByText(/Last used 5 days ago/)).toBeInTheDocument()
    expect(screen.getAllByRole("button", { name: "Remove" })).toHaveLength(3)
    expect(
      screen.getByText(
        "The access token is only for adding devices. If you think it has leaked, regenerate it and remove any device you don't recognize."
      )
    ).toBeInTheDocument()
    expect(
      screen.getByText(
        "Devices unused for 90 days are removed automatically (only the time this computer is on counts)."
      )
    ).toBeInTheDocument()
  })

  it("keeps devices listed while direct access is off, so they can go", () => {
    const view = mount({ directOn: false, directDevices: [OFFICE] })
    expect(screen.getByText("Office PC · Edge")).toBeInTheDocument()
    view.unmount()

    mount({ directOn: false, directDevices: [] })
    expect(
      screen.queryByText("Browsers on direct access")
    ).not.toBeInTheDocument()
  })

  it("says when there are none, and when they could not be read", () => {
    const view = mount({ directDevices: [] })
    expect(
      screen.getByText("No browsers added through direct access yet.")
    ).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Remove all" })).toBeDisabled()
    view.unmount()

    mount({ directDevices: null })
    expect(
      screen.getByText("Couldn't read the direct-access devices.")
    ).toBeInTheDocument()
  })

  it("removes one device after asking", async () => {
    mount({ directDevices: [direct(), OFFICE] })

    fireEvent.click(screen.getAllByRole("button", { name: "Remove" })[1])
    const dialog = await screen.findByRole("alertdialog")
    expect(dialog).toHaveTextContent("Remove “Office PC · Edge”?")
    expect(api.removeDirectDevice).not.toHaveBeenCalled()

    fireEvent.click(within(dialog).getByRole("button", { name: "Remove" }))
    await waitFor(() => expect(api.removeDirectDevice).toHaveBeenCalledWith(2))
    await waitFor(() => expect(refreshDirect).toHaveBeenCalled())
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
  })

  it("removes them all after asking", async () => {
    mount({ directDevices: [direct(), OFFICE] })

    fireEvent.click(screen.getByRole("button", { name: "Remove all" }))
    const dialog = await screen.findByRole("alertdialog")
    expect(dialog).toHaveTextContent("Remove all direct-access devices?")
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }))
    expect(api.removeAllDirectDevices).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole("button", { name: "Remove all" }))
    const again = await screen.findByRole("alertdialog")
    fireEvent.click(within(again).getByRole("button", { name: "Remove all" }))
    await waitFor(() => expect(api.removeAllDirectDevices).toHaveBeenCalled())
    await waitFor(() => expect(refreshDirect).toHaveBeenCalled())
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
  })

  it("says this browser must enter the token again when it removed itself", async () => {
    api.removeAllDirectDevices.mockResolvedValue({ removedSelf: true })
    mount({ directDevices: [direct({ current: true })] })

    fireEvent.click(screen.getByRole("button", { name: "Remove all" }))
    const dialog = await screen.findByRole("alertdialog")
    await act(async () => {
      fireEvent.click(
        within(dialog).getByRole("button", { name: "Remove all" })
      )
    })
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "This browser was removed too. Enter the access token again to keep using it."
    )
  })

  it("warns when the list is full, and tells a browser turned away why", () => {
    const many = Array.from({ length: 64 }, (_, i) => direct({ id: i + 1 }))
    const { unmount } = mount({ directDevices: many })
    expect(screen.getByRole("alert")).toHaveTextContent(
      "The list is full (64 browsers)."
    )
    unmount()

    // Room left: no word of it.
    const second = mount({ directDevices: many.slice(1) })
    expect(screen.queryByRole("alert")).toBeNull()
    second.unmount()

    // This browser was refused when it signed in (served through direct
    // access only).
    auth.refusedFull = true
    const third = mount({ served: true, directDevices: many })
    expect(screen.getByRole("alert")).toHaveTextContent(
      "This browser couldn't be added: at most 64 browsers can be. Remove some below, then reload this page."
    )
    third.unmount()
    // Room again: a reload is all it takes.
    const fourth = mount({ served: true, directDevices: many.slice(1) })
    expect(screen.getByRole("alert")).toHaveTextContent(
      "There's room now. Reload this page to add this browser."
    )
    fourth.unmount()
    mount({ served: false, directDevices: many.slice(1) })
    expect(screen.queryByRole("alert")).toBeNull()
  })

  it("served, points at the computer for a leaked token", () => {
    mount({ served: true, directDevices: [] })
    expect(
      screen.getByText(
        "The access token is only for adding devices. If you think it has leaked, replace it on the computer and remove any device you don't recognize."
      )
    ).toBeInTheDocument()
  })
})
