import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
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
const onAdd = vi.fn()

function mount(
  props: {
    devices?: RelayDevice[] | null
    directDevices?: DirectDevice[] | null
    served?: boolean
    canAdd?: boolean
  } = {}
) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <DevicesSection
        relayStatus={undefined}
        devices={"devices" in props ? props.devices : []}
        refreshDevices={refreshDevices}
        directDevices={props.directDevices}
        refreshDirectDevices={refreshDirect}
        served={props.served ?? false}
        canAdd={props.canAdd ?? true}
        onAdd={onAdd}
      />
    </NextIntlClientProvider>
  )
}

/** Opens a row's ⋯ menu and picks `item`. */
async function pick(name: string, item: string) {
  await userEvent.click(
    screen.getByRole("button", { name: `More for ${name}` })
  )
  await userEvent.click(screen.getByRole("menuitem", { name: item }))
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
  api.removeRelayDevice.mockResolvedValue(undefined)
})

describe("DevicesSection", () => {
  it("lists paired devices and direct-access browsers in one list", () => {
    mount({
      devices: [
        paired({ online: true }),
        paired({ id: 8, name: "Pixel 8 · Chrome", push: true }),
      ],
      directDevices: [direct({ current: true }), OFFICE, IPAD],
    })

    expect(screen.getByText("5 · 3 online")).toBeInTheDocument()
    expect(screen.getAllByText("QR paired")).toHaveLength(2)
    expect(screen.getAllByText("Direct access")).toHaveLength(3)
    expect(screen.getAllByText("Notifications")).toHaveLength(1)
    const pixel = screen.getByText("Pixel 8 · Chrome").parentElement
    expect(pixel).toHaveTextContent("Notifications")
    expect(screen.getByText("This device")).toBeInTheDocument()
    expect(screen.getByText(/Last used 5 days ago/)).toBeInTheDocument()
    expect(
      screen.getByText(
        "Devices unused for 90 days are removed automatically (only the time this computer is on counts)."
      )
    ).toBeInTheDocument()
  })

  it("offers only removal for a direct-access browser, and renaming for a paired one", async () => {
    mount({ devices: [paired()], directDevices: [OFFICE] })

    await userEvent.click(
      screen.getByRole("button", { name: "More for Office PC · Edge" })
    )
    expect(
      screen.getAllByRole("menuitem").map((item) => item.textContent)
    ).toEqual(["Remove"])
    await userEvent.keyboard("{Escape}")

    await pick("iPhone · Safari", "Rename")
    expect(await screen.findByRole("dialog")).toHaveTextContent("Rename device")
  })

  it("says when there are none, with a way to add one", () => {
    const view = mount({ directDevices: [] })
    expect(screen.getByText("No devices yet")).toBeInTheDocument()
    expect(
      screen.queryByRole("button", {
        name: "Remove all direct-access browsers",
      })
    ).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "Add device" }))
    expect(onAdd).toHaveBeenCalled()
    view.unmount()

    mount({ directDevices: [], canAdd: false })
    expect(
      screen.getByText("Turn on a connection method above first.")
    ).toBeInTheDocument()
    expect(
      screen.queryByRole("button", { name: "Add device" })
    ).not.toBeInTheDocument()
  })

  it("says when the direct-access browsers could not be read", () => {
    mount({ directDevices: null })
    expect(
      screen.getByText("Couldn't read the direct-access devices.")
    ).toBeInTheDocument()
    // Not "none": the list is not known.
    expect(screen.queryByText("No devices yet")).not.toBeInTheDocument()
  })

  it("says when the paired devices could not be read", () => {
    mount({ devices: null, directDevices: [] })
    expect(
      screen.getByText("Couldn't read the devices paired by QR code.")
    ).toBeInTheDocument()
    expect(screen.queryByText("No devices yet")).not.toBeInTheDocument()
  })

  it("does not say there are none while the lists are being read", () => {
    const view = mount({ devices: undefined, directDevices: [] })
    expect(screen.getByRole("status")).toHaveTextContent("Loading devices…")
    expect(screen.queryByText("No devices yet")).not.toBeInTheDocument()
    view.unmount()

    mount({ devices: [] })
    expect(screen.getByRole("status")).toHaveTextContent("Loading devices…")
    expect(screen.queryByText("No devices yet")).not.toBeInTheDocument()
  })

  it("removes one browser after asking", async () => {
    mount({ directDevices: [direct(), OFFICE] })

    await pick("Office PC · Edge", "Remove")
    const dialog = await screen.findByRole("alertdialog")
    expect(dialog).toHaveTextContent("Remove “Office PC · Edge”?")
    expect(api.removeDirectDevice).not.toHaveBeenCalled()

    fireEvent.click(within(dialog).getByRole("button", { name: "Remove" }))
    await waitFor(() => expect(api.removeDirectDevice).toHaveBeenCalledWith(2))
    await waitFor(() => expect(refreshDirect).toHaveBeenCalled())
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
  })

  it("removes a paired device after asking", async () => {
    mount({ devices: [paired()] })

    await pick("iPhone · Safari", "Remove")
    const dialog = await screen.findByRole("alertdialog")
    expect(dialog).toHaveTextContent("Remove “iPhone · Safari”?")
    fireEvent.click(within(dialog).getByRole("button", { name: "Remove" }))
    await waitFor(() => expect(api.removeRelayDevice).toHaveBeenCalledWith(7))
    await waitFor(() => expect(refreshDevices).toHaveBeenCalled())
  })

  it("shows a phone with both routes as one row and removes both", async () => {
    mount({
      devices: [paired({ group: "g1", online: true })],
      directDevices: [
        direct({ id: 4, name: "iPhone direct", group: "g1" }),
        OFFICE,
      ],
    })

    expect(screen.getByText("2 · 1 online")).toBeInTheDocument()
    expect(screen.queryByText("iPhone direct")).not.toBeInTheDocument()
    const row = screen.getByText("iPhone · Safari").parentElement
    expect(row).toHaveTextContent("QR paired")
    expect(row).toHaveTextContent("Direct access")

    await pick("iPhone · Safari", "Remove")
    const dialog = await screen.findByRole("alertdialog")
    expect(dialog).toHaveTextContent(
      enMessages.RemoteAccessSettings.dialogs.removeDevice.descriptionBoth
    )
    fireEvent.click(within(dialog).getByRole("button", { name: "Remove" }))
    await waitFor(() => expect(api.removeRelayDevice).toHaveBeenCalledWith(7))
    // The computer removed the direct-access half too; both lists reload.
    await waitFor(() => expect(refreshDevices).toHaveBeenCalled())
    await waitFor(() => expect(refreshDirect).toHaveBeenCalled())
    expect(api.removeDirectDevice).not.toHaveBeenCalled()
  })

  it("removes all browsers after asking", async () => {
    mount({ directDevices: [direct(), OFFICE] })
    const removeAll = () =>
      screen.getByRole("button", { name: "Remove all direct-access browsers" })

    fireEvent.click(removeAll())
    const dialog = await screen.findByRole("alertdialog")
    expect(dialog).toHaveTextContent("Remove all direct-access devices?")
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }))
    expect(api.removeAllDirectDevices).not.toHaveBeenCalled()

    fireEvent.click(removeAll())
    const again = await screen.findByRole("alertdialog")
    fireEvent.click(within(again).getByRole("button", { name: "Remove all" }))
    await waitFor(() => expect(api.removeAllDirectDevices).toHaveBeenCalled())
    await waitFor(() => expect(refreshDirect).toHaveBeenCalled())
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
  })

  it("says this browser must enter the token again when it removed itself", async () => {
    api.removeAllDirectDevices.mockResolvedValue({ removedSelf: true })
    mount({ directDevices: [direct({ current: true })] })

    fireEvent.click(
      screen.getByRole("button", { name: "Remove all direct-access browsers" })
    )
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
})
