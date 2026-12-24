import { render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { SrnAccountState } from "@/lib/srn-account/types"

const api = vi.hoisted(() => ({
  getSrnInstanceAccount: vi.fn(),
  checkSrnInstanceOnline: vi.fn(),
  cancelSrnInstanceSignIn: vi.fn(),
  signOutSrnInstance: vi.fn(),
}))
vi.mock("@/lib/api", () => api)

// Whether SpaceRing's relay is on, which decides if signing out asks first.
const relayApi = vi.hoisted(() => ({ getLocalRelayStatus: vi.fn() }))
vi.mock("@/lib/remote-access/api", () => relayApi)

vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(async () => () => {}),
  onTransportReconnect: () => null,
}))

const instance = vi.hoisted(() => ({
  way: "desktop" as "desktop" | "browser" | "elsewhere",
  startInstanceSignIn: vi.fn(),
  reopenInstanceSignIn: vi.fn(),
}))
vi.mock("@/lib/srn-account/instance", () => ({
  instanceSignInWay: () => instance.way,
  startInstanceSignIn: instance.startInstanceSignIn,
  reopenInstanceSignIn: instance.reopenInstanceSignIn,
}))

const pages = vi.hoisted(() => ({
  desktopConsole: vi.fn(async () => {}),
  webConsole: vi.fn(async () => {}),
}))
vi.mock("@/lib/srn-account/source", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/lib/srn-account/source")>()
  return {
    ...real,
    desktopSrnAccount: {
      openConsole: pages.desktopConsole,
      avatar: vi.fn(() => new Promise(() => {})),
    },
  }
})
vi.mock("@/lib/srn-account/web-source", () => ({
  webSrnAccount: {
    openConsole: pages.webConsole,
    avatar: vi.fn(() => new Promise(() => {})),
  },
}))

const toast = vi.hoisted(() => ({ error: vi.fn(), warning: vi.fn() }))
vi.mock("sonner", () => ({ toast }))

import { SrnAccountCard } from "./srn-account-card"

const signedIn = (
  online: Partial<Extract<SrnAccountState, { status: "signedIn" }>["online"]>
): SrnAccountState => ({
  status: "signedIn",
  account: { srn: 10086, name: "Xintao", avatarPath: null },
  online: {
    status: "confirmed",
    checking: false,
    checkedAt: null,
    confirmedAt: null,
    problem: null,
    ...online,
  },
  relayScope: false,
})

function renderCard() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SrnAccountCard />
    </NextIntlClientProvider>
  )
}

const card = () => screen.findByTestId("srn-account-card")

beforeEach(() => {
  vi.clearAllMocks()
  instance.way = "desktop"
  relayApi.getLocalRelayStatus.mockResolvedValue({
    links: [{ id: "srn", kind: "srn", enabled: false }],
  })
})

describe("SrnAccountCard", () => {
  it("offers sign-in, with what it brings, when signed out", async () => {
    api.getSrnInstanceAccount.mockResolvedValue({ status: "signedOut" })
    instance.startInstanceSignIn.mockResolvedValue({
      status: "pending",
      authorizationUrl: "https://srn.example/authorize",
      expiresAt: "2026-12-17T00:00:00Z",
      completing: false,
    })
    renderCard()

    expect(
      await screen.findByText(
        "Sign in so this computer can use SpaceRing's services."
      )
    ).toBeInTheDocument()
    expect(screen.getByText("Hosted relay")).toBeInTheDocument()
    expect(screen.getByText("End-to-end encrypted")).toBeInTheDocument()
    expect(screen.getByText("Multiple regions")).toBeInTheDocument()

    await userEvent.click(
      screen.getByRole("button", { name: "Sign in to SpaceRing" })
    )
    expect(instance.startInstanceSignIn).toHaveBeenCalledTimes(1)
    expect(
      await screen.findByText("Finish signing in in your browser")
    ).toBeInTheDocument()
    expect(screen.getByText("Waiting")).toBeInTheDocument()
    expect(screen.queryByText("Hosted relay")).not.toBeInTheDocument()
  })

  it("reopens or cancels a sign-in that waits for the browser", async () => {
    const pending: SrnAccountState = {
      status: "pending",
      authorizationUrl: "https://srn.example/authorize",
      expiresAt: "2026-12-17T00:00:00Z",
      completing: false,
    }
    api.getSrnInstanceAccount.mockResolvedValue(pending)
    instance.reopenInstanceSignIn.mockResolvedValue(pending)
    api.cancelSrnInstanceSignIn.mockResolvedValue({ status: "signedOut" })
    renderCard()

    await userEvent.click(
      await screen.findByRole("button", {
        name: "Open the sign-in page again",
      })
    )
    expect(instance.reopenInstanceSignIn).toHaveBeenCalledWith(pending)

    await userEvent.click(screen.getByRole("button", { name: "Cancel" }))
    expect(api.cancelSrnInstanceSignIn).toHaveBeenCalledTimes(1)
    expect(
      await screen.findByRole("button", { name: "Sign in to SpaceRing" })
    ).toBeInTheDocument()
  })

  it("says the tab, not the browser, on a codeg-server page", async () => {
    instance.way = "browser"
    api.getSrnInstanceAccount.mockResolvedValue({
      status: "pending",
      authorizationUrl: "https://srn.example/authorize",
      expiresAt: "2026-12-17T00:00:00Z",
      completing: false,
    })
    renderCard()
    expect(
      await screen.findByText("Finish signing in in the SpaceRing tab")
    ).toBeInTheDocument()
  })

  it("shows a signed-in account in one row, without the relay's scope", async () => {
    api.getSrnInstanceAccount.mockResolvedValue(signedIn({}))
    renderCard()

    const section = await card()
    expect(await within(section).findByText("Xintao")).toBeInTheDocument()
    expect(within(section).getByText("SRN 10086")).toBeInTheDocument()
    expect(within(section).getByText("Confirmed online")).toBeInTheDocument()
    // `relayScope: false` belongs to the relay, not to this card.
    expect(section).not.toHaveTextContent(/relay/i)
    expect(within(section).getAllByRole("button")).toHaveLength(1)
  })

  it("says an unconfirmed check in the status line and checks again inline", async () => {
    api.getSrnInstanceAccount.mockResolvedValue(
      signedIn({
        status: "unconfirmed",
        problem: {
          code: "network",
          message: "offline",
          i18n_key: "SrnAccount.errors.network",
        },
      })
    )
    api.checkSrnInstanceOnline.mockResolvedValue(signedIn({}))
    renderCard()

    expect(
      await screen.findByText(
        "Not confirmed online (SRN could not be reached); still signed in"
      )
    ).toBeInTheDocument()
    await userEvent.click(screen.getByRole("button", { name: "Check again" }))
    expect(api.checkSrnInstanceOnline).toHaveBeenCalledWith("user")
    expect(await screen.findByText("Confirmed online")).toBeInTheDocument()
  })

  it("opens the console, checks again and signs out from the menu", async () => {
    api.getSrnInstanceAccount.mockResolvedValue(signedIn({}))
    api.checkSrnInstanceOnline.mockResolvedValue(signedIn({}))
    api.signOutSrnInstance.mockResolvedValue({
      state: { status: "signedOut" },
      remote: "confirmed",
    })
    renderCard()
    const user = userEvent.setup()
    const more = await screen.findByRole("button", { name: "Account actions" })

    await user.click(more)
    await user.click(
      await screen.findByRole("menuitem", { name: "SpaceRing console" })
    )
    expect(pages.desktopConsole).toHaveBeenCalledTimes(1)

    await waitFor(() => expect(more).toBeEnabled())
    await user.click(more)
    await user.click(
      await screen.findByRole("menuitem", { name: "Check again" })
    )
    expect(api.checkSrnInstanceOnline).toHaveBeenCalledWith("user")

    await waitFor(() => expect(more).toBeEnabled())
    await user.click(more)
    await user.click(await screen.findByRole("menuitem", { name: "Sign out" }))
    await waitFor(() =>
      expect(api.signOutSrnInstance).toHaveBeenCalledWith(10086)
    )
    expect(
      await screen.findByRole("button", { name: "Sign in to SpaceRing" })
    ).toBeInTheDocument()
  })

  it("opens the console in a tab on a codeg-server page", async () => {
    instance.way = "browser"
    api.getSrnInstanceAccount.mockResolvedValue(signedIn({}))
    renderCard()
    const user = userEvent.setup()
    await user.click(
      await screen.findByRole("button", { name: "Account actions" })
    )
    await user.click(
      await screen.findByRole("menuitem", { name: "SpaceRing console" })
    )
    expect(pages.webConsole).toHaveBeenCalledTimes(1)
    expect(pages.desktopConsole).not.toHaveBeenCalled()
  })

  it("says a failed command in a toast", async () => {
    api.getSrnInstanceAccount.mockResolvedValue({ status: "signedOut" })
    instance.startInstanceSignIn.mockRejectedValue({
      code: "network",
      message: "offline",
      i18n_key: "SrnAccount.errors.network",
    })
    renderCard()
    await userEvent.click(
      await screen.findByRole("button", { name: "Sign in to SpaceRing" })
    )
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith("SRN could not be reached.")
    )
  })

  it("keeps an unreadable sign-in's try-again and sign-out", async () => {
    api.getSrnInstanceAccount.mockResolvedValue({
      status: "credentialUnreadable",
      problem: {
        code: "keychain_read_failed",
        message: "locked",
        i18n_key: "SrnAccount.errors.keychainRead",
      },
    })
    api.signOutSrnInstance.mockResolvedValue({
      state: { status: "signedOut" },
      remote: "notSignedIn",
    })
    renderCard()

    expect(
      await screen.findByText("The stored sign-in can't be read")
    ).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Try again" })).toBeEnabled()
    await userEvent.click(screen.getByRole("button", { name: "Sign out" }))
    await waitFor(() =>
      expect(api.signOutSrnInstance).toHaveBeenCalledWith(undefined)
    )
  })

  /** This account is the one SpaceRing's relay uses: signing it out drops
   *  the devices connected through it, so that is asked first. */
  it("asks before signing out while SpaceRing's relay is on", async () => {
    relayApi.getLocalRelayStatus.mockResolvedValue({
      links: [{ id: "srn", kind: "srn", enabled: true }],
    })
    api.getSrnInstanceAccount.mockResolvedValue(signedIn({}))
    api.signOutSrnInstance.mockResolvedValue({
      state: { status: "signedOut" },
      remote: "confirmed",
    })
    renderCard()
    const user = userEvent.setup()
    const more = await screen.findByRole("button", { name: "Account actions" })

    await user.click(more)
    await user.click(await screen.findByRole("menuitem", { name: "Sign out" }))
    const dialog = await screen.findByRole("alertdialog")
    expect(dialog).toHaveTextContent("Sign out of SpaceRing?")
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }))
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
    expect(api.signOutSrnInstance).not.toHaveBeenCalled()

    await user.click(more)
    await user.click(await screen.findByRole("menuitem", { name: "Sign out" }))
    await user.click(
      within(await screen.findByRole("alertdialog")).getByRole("button", {
        name: "Sign out",
      })
    )
    await waitFor(() =>
      expect(api.signOutSrnInstance).toHaveBeenCalledWith(10086)
    )
  })

  /** A browser signed in as a direct-access device: the server refuses its
   *  own token for signing out, and the access token confirms it. */
  it("confirms signing out with the access token when asked for it", async () => {
    api.getSrnInstanceAccount.mockResolvedValue(signedIn({}))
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
      await screen.findByRole("button", { name: "Account actions" })
    )
    await user.click(await screen.findByRole("menuitem", { name: "Sign out" }))
    const token = await screen.findByLabelText(
      enMessages.RemoteAccess.sharedToken.label
    )
    await user.type(token, "shared-secret")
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
    expect(
      await screen.findByRole("button", { name: "Sign in to SpaceRing" })
    ).toBeInTheDocument()
    expect(toast.error).not.toHaveBeenCalled()
  })

  it("confirms ending a sign-in with the access token when asked for it", async () => {
    api.getSrnInstanceAccount.mockResolvedValue({
      status: "pending",
      authorizationUrl: "https://srn.example/authorize",
      expiresAt: "2026-12-17T00:00:00Z",
      completing: false,
    })
    api.cancelSrnInstanceSignIn
      .mockRejectedValueOnce({
        code: "permission_denied",
        message: "Only the access token can manage who may come in",
        detail: "shared_token_required",
      })
      .mockResolvedValueOnce({ status: "signedOut" })
    renderCard()
    const user = userEvent.setup()

    await user.click(await screen.findByRole("button", { name: "Cancel" }))
    const token = await screen.findByLabelText(
      enMessages.RemoteAccess.sharedToken.label
    )
    await user.type(token, "shared-secret")
    await user.click(
      screen.getByRole("button", {
        name: enMessages.RemoteAccess.sharedToken.confirm,
      })
    )
    await waitFor(() =>
      expect(api.cancelSrnInstanceSignIn).toHaveBeenLastCalledWith({
        authToken: "shared-secret",
      })
    )
  })

  it("sends the person to the computer through a relay", async () => {
    instance.way = "elsewhere"
    renderCard()
    expect(
      await screen.findByText("Manage the SpaceRing account on the computer")
    ).toBeInTheDocument()
    expect(api.getSrnInstanceAccount).not.toHaveBeenCalled()
  })
})
