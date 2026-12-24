import { act, render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import enMessages from "@/i18n/messages/en.json"
import type {
  SrnAccountState,
  SrnAccountSummary,
} from "@/lib/srn-account/types"

const api = vi.hoisted(() => ({
  srnAccountSummary: vi.fn(),
  getSrnInstanceAccount: vi.fn(),
  checkSrnInstanceOnline: vi.fn(),
  cancelSrnInstanceSignIn: vi.fn(),
  signOutSrnInstance: vi.fn(),
}))
vi.mock("@/lib/api", () => api)

// Whether SpaceRing's relay is on, which decides if signing out asks first.
const relayApi = vi.hoisted(() => ({ getLocalRelayStatus: vi.fn() }))
vi.mock("@/lib/remote-access/api", () => relayApi)

const events = vi.hoisted(() => ({
  handlers: new Map<string, () => void>(),
  reconnect: new Set<() => void>(),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(async (event: string, handler: () => void) => {
    events.handlers.set(event, handler)
    return () => events.handlers.delete(event)
  }),
  onTransportReconnect: (callback: () => void) => {
    events.reconnect.add(callback)
    return () => events.reconnect.delete(callback)
  },
}))

const env = vi.hoisted(() => ({
  way: "browser" as "desktop" | "browser" | "elsewhere",
  relay: false,
  native: false,
}))
const instance = vi.hoisted(() => ({
  startInstanceSignIn: vi.fn(),
  reopenInstanceSignIn: vi.fn(),
}))
vi.mock("@/lib/srn-account/instance", () => ({
  instanceSignInWay: () => env.way,
  startInstanceSignIn: instance.startInstanceSignIn,
  reopenInstanceSignIn: instance.reopenInstanceSignIn,
}))
vi.mock("@/lib/relay/embedded", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/relay/embedded")>()),
  isReachedThroughRelay: () => env.relay,
}))
vi.mock("@/lib/transport/detect", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport/detect")>()),
  isNativeShell: () => env.native,
}))

vi.mock("@/lib/srn-account/web-source", () => ({
  webSrnAccount: {
    openConsole: vi.fn(async () => {}),
    avatar: vi.fn(() => new Promise(() => {})),
  },
}))

const toast = vi.hoisted(() => ({ error: vi.fn(), warning: vi.fn() }))
vi.mock("sonner", () => ({ toast }))

import { MobileSrnAccountCard } from "./mobile-srn-account-card"

const t = enMessages.SrnInstanceAccount

const account = { srn: 10086, name: "Xintao", avatarPath: null }

function summary(
  manage: SrnAccountSummary["manage"],
  signedIn = true
): SrnAccountSummary {
  return signedIn
    ? {
        status: "signedIn",
        account,
        online: { status: "confirmed", checking: false },
        manage,
      }
    : { status: "signedOut", account: null, online: null, manage }
}

const signedInState: SrnAccountState = {
  status: "signedIn",
  account,
  online: {
    status: "confirmed",
    checking: false,
    checkedAt: null,
    confirmedAt: null,
    problem: null,
  },
  relayScope: true,
}

function cardUi(hidden = false) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <OverlayHostHiddenProvider hidden={hidden}>
        <MobileSrnAccountCard />
      </OverlayHostHiddenProvider>
    </NextIntlClientProvider>
  )
}

function renderCard() {
  return render(cardUi())
}

/** A read that does not answer. */
const never = () => new Promise<never>(() => {})

beforeEach(() => {
  vi.clearAllMocks()
  localStorage.clear()
  events.handlers.clear()
  events.reconnect.clear()
  env.way = "browser"
  env.relay = false
  env.native = false
  relayApi.getLocalRelayStatus.mockResolvedValue({
    links: [{ id: "srn", kind: "srn", enabled: false }],
  })
})

describe("MobileSrnAccountCard", () => {
  it("manages the account on a direct connection", async () => {
    api.srnAccountSummary.mockResolvedValue(summary("here"))
    api.getSrnInstanceAccount.mockResolvedValue(signedInState)
    renderCard()

    // The card shown while the summary loads gives way to the managing
    // one: look the card up once the account is in.
    expect(await screen.findByText("Xintao")).toBeInTheDocument()
    const card = screen.getByTestId("srn-account-card")
    expect(within(card).getByText("Xintao")).toBeInTheDocument()
    expect(
      await screen.findByRole("button", { name: t.actions.more })
    ).toBeInTheDocument()
    expect(screen.queryByText(t.readOnly.manageOnComputer)).toBeNull()
    // `relayScope` belongs to the relay, not to this card.
    expect(screen.getByTestId("srn-account-card")).not.toHaveTextContent(
      /relay/i
    )
  })

  it("offers sign-in in one line, without what it brings", async () => {
    api.srnAccountSummary.mockResolvedValue(summary("here", false))
    api.getSrnInstanceAccount.mockResolvedValue({ status: "signedOut" })
    instance.startInstanceSignIn.mockResolvedValue(null)
    renderCard()

    const signIn = await screen.findByRole("button", { name: t.actions.signIn })
    expect(screen.getByText(t.signedOutText)).toBeInTheDocument()
    expect(screen.queryByText(t.features.relay.title)).toBeNull()
    await userEvent.click(signIn)
    expect(instance.startInstanceSignIn).toHaveBeenCalledTimes(1)
  })

  it("shows who is signed in, read only, when the computer manages it", async () => {
    api.srnAccountSummary.mockResolvedValue(summary("onComputer"))
    renderCard()

    const card = await screen.findByTestId("srn-account-card")
    expect(await within(card).findByText("Xintao")).toBeInTheDocument()
    expect(within(card).getByText("SRN 10086")).toBeInTheDocument()
    expect(within(card).getByText(t.online.confirmed)).toBeInTheDocument()
    expect(
      within(card).getByText(t.readOnly.manageOnComputer)
    ).toBeInTheDocument()
    expect(within(card).queryAllByRole("button")).toHaveLength(0)
    expect(api.getSrnInstanceAccount).not.toHaveBeenCalled()
  })

  it("says the computer is not signed in, read only", async () => {
    api.srnAccountSummary.mockResolvedValue(summary("onComputer", false))
    renderCard()

    expect(await screen.findByText(t.readOnly.signedOut)).toBeInTheDocument()
    expect(screen.getByText(t.readOnly.manageOnComputer)).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: t.actions.signIn })).toBeNull()
    expect(api.getSrnInstanceAccount).not.toHaveBeenCalled()
  })

  /** The server would let this page manage it; the page knows better. */
  async function expectReadOnlyWhateverTheServerSays() {
    api.srnAccountSummary.mockResolvedValue(summary("here", false))
    renderCard()

    expect(await screen.findByText(t.readOnly.signedOut)).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: t.actions.signIn })).toBeNull()
    expect(api.getSrnInstanceAccount).not.toHaveBeenCalled()
  }

  it("is read only through a relay, whatever the server says", async () => {
    env.relay = true
    await expectReadOnlyWhateverTheServerSays()
  })

  it("is read only inside the Codeg app, whatever the server says", async () => {
    env.native = true
    await expectReadOnlyWhateverTheServerSays()
  })

  it("is read only where a sign-in cannot come back to this page", async () => {
    env.way = "elsewhere"
    api.srnAccountSummary.mockResolvedValue(summary("here"))
    renderCard()

    expect(
      await screen.findByText(t.readOnly.manageOnComputer)
    ).toBeInTheDocument()
    expect(api.getSrnInstanceAccount).not.toHaveBeenCalled()
  })

  it("reads the account again when it changes", async () => {
    api.srnAccountSummary.mockResolvedValue(summary("onComputer", false))
    renderCard()
    expect(await screen.findByText(t.readOnly.signedOut)).toBeInTheDocument()

    api.srnAccountSummary.mockResolvedValue(summary("onComputer"))
    const changed = events.handlers.get("srn://account-changed")
    expect(changed).toBeDefined()
    act(() => changed?.())
    expect(await screen.findByText("Xintao")).toBeInTheDocument()
    expect(screen.queryByText(t.readOnly.signedOut)).toBeNull()
  })

  it("shows the summary's account while the managing card reads it", async () => {
    api.srnAccountSummary.mockResolvedValue(summary("here"))
    api.getSrnInstanceAccount.mockImplementation(never)
    renderCard()

    expect(await screen.findByText("Xintao")).toBeInTheDocument()
    await waitFor(() =>
      expect(api.getSrnInstanceAccount).toHaveBeenCalledTimes(1)
    )
    expect(screen.getByText("Xintao")).toBeInTheDocument()
    expect(screen.queryByText(t.loading)).toBeNull()
  })

  it.each([["onComputer" as const], ["here" as const]])(
    "reads again behind what it shows when the tab is back (%s)",
    async (manage) => {
      api.srnAccountSummary.mockResolvedValue(summary(manage))
      api.getSrnInstanceAccount.mockResolvedValue(signedInState)
      const view = renderCard()
      expect(await screen.findByText("Xintao")).toBeInTheDocument()
      const read =
        manage === "here" ? api.getSrnInstanceAccount : api.srnAccountSummary
      await waitFor(() => expect(read).toHaveBeenCalledTimes(1))

      view.rerender(cardUi(true))
      let answer!: (value: unknown) => void
      read.mockImplementation(
        () => new Promise((resolve) => void (answer = resolve))
      )
      view.rerender(cardUi(false))
      expect(read).toHaveBeenCalledTimes(2)
      expect(screen.getByText("Xintao")).toBeInTheDocument()
      expect(screen.queryByText(t.loading)).toBeNull()

      const renamed = { ...account, name: "Renamed" }
      await act(async () =>
        answer(
          manage === "here"
            ? { ...signedInState, account: renamed }
            : { ...summary(manage), account: renamed }
        )
      )
      expect(screen.getByText("Renamed")).toBeInTheDocument()
    }
  )

  it("lets go of its menu while it is hidden", async () => {
    api.srnAccountSummary.mockResolvedValue(summary("here"))
    api.getSrnInstanceAccount.mockResolvedValue(signedInState)
    const view = renderCard()
    await userEvent.click(
      await screen.findByRole("button", { name: t.actions.more })
    )
    expect(await screen.findByRole("menu")).toBeInTheDocument()

    view.rerender(cardUi(true))
    expect(screen.queryByRole("menu")).toBeNull()
    view.rerender(cardUi(false))
    expect(screen.queryByRole("menu")).toBeNull()
    expect(
      screen.getByRole("button", { name: t.actions.more })
    ).toBeInTheDocument()
  })

  it("shows who was signed in when the app is opened again", async () => {
    env.native = true
    api.srnAccountSummary.mockResolvedValue(summary("onComputer"))
    const first = renderCard()
    expect(await screen.findByText(t.online.confirmed)).toBeInTheDocument()
    first.unmount()

    api.srnAccountSummary.mockImplementation(never)
    const second = renderCard()
    expect(screen.getByText("Xintao")).toBeInTheDocument()
    expect(screen.queryByText(t.loading)).toBeNull()
    // Confirmed then is not confirmed now.
    expect(screen.queryByText(t.online.confirmed)).toBeNull()
    second.unmount()

    // Signed out on the computer: forgotten here too.
    api.srnAccountSummary.mockResolvedValue(summary("onComputer", false))
    const third = renderCard()
    expect(await screen.findByText(t.readOnly.signedOut)).toBeInTheDocument()
    third.unmount()
    api.srnAccountSummary.mockImplementation(never)
    renderCard()
    expect(screen.getByText(t.loading)).toBeInTheDocument()
  })

  it("reads the account once the computer is reached after all", async () => {
    env.native = true
    api.srnAccountSummary.mockResolvedValueOnce(summary("onComputer"))
    const first = renderCard()
    expect(await screen.findByText("Xintao")).toBeInTheDocument()
    first.unmount()
    expect(events.reconnect.size).toBe(0)

    // Opened again, the computer out of reach: who it was stays up.
    api.srnAccountSummary.mockRejectedValueOnce(new Error("Failed to fetch"))
    renderCard()
    await waitFor(() => expect(api.srnAccountSummary).toHaveBeenCalledTimes(2))
    expect(screen.getByText("Xintao")).toBeInTheDocument()

    api.srnAccountSummary.mockResolvedValueOnce({
      ...summary("onComputer"),
      account: { ...account, name: "Renamed" },
    })
    act(() => events.reconnect.forEach((callback) => callback()))
    expect(await screen.findByText("Renamed")).toBeInTheDocument()
  })

  it("keeps nothing in a browser", async () => {
    api.srnAccountSummary.mockResolvedValue(summary("onComputer"))
    renderCard()
    expect(await screen.findByText("Xintao")).toBeInTheDocument()
    expect(localStorage.length).toBe(0)
  })

  it("confirms signing out with the access token on a device", async () => {
    api.srnAccountSummary.mockResolvedValue(summary("withAccessToken"))
    api.getSrnInstanceAccount.mockResolvedValue(signedInState)
    api.signOutSrnInstance
      .mockRejectedValueOnce({
        code: "permission_denied",
        message: "Only the access token can manage who may come in",
        detail: "shared_token_required",
      })
      .mockResolvedValueOnce({
        state: { status: "signedOut" },
        remote: "confirmed",
      })
    renderCard()
    const user = userEvent.setup()

    await user.click(
      await screen.findByRole("button", { name: t.actions.more })
    )
    await user.click(
      await screen.findByRole("menuitem", { name: t.actions.signOut })
    )
    await user.type(
      await screen.findByLabelText(enMessages.RemoteAccess.sharedToken.label),
      "shared-secret"
    )
    await user.click(
      screen.getByRole("button", {
        name: enMessages.RemoteAccess.sharedToken.confirm,
      })
    )
    await waitFor(() =>
      expect(api.signOutSrnInstance).toHaveBeenLastCalledWith(10086, {
        authToken: "shared-secret",
      })
    )
    expect(toast.error).not.toHaveBeenCalled()
  })
})
