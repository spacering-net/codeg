import { render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import {
  SRN_SIGN_IN_FROM_KEY,
  noteSignInOrigin,
} from "@/lib/srn-account/return-to"

const api = vi.hoisted(() => ({ completeSrnInstanceLogin: vi.fn() }))
vi.mock("@/lib/api", () => api)

import SrnCallbackPage from "./page"

let assign: ReturnType<typeof vi.fn>

beforeEach(() => {
  assign = vi.fn()
  // No fragment: nothing to finish, and "back" is offered at once.
  vi.stubGlobal("location", {
    ...window.location,
    hash: "",
    pathname: "/srn-callback/",
    search: "",
    assign,
  })
})

afterEach(() => {
  vi.unstubAllGlobals()
  localStorage.clear()
})

function renderPage() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SrnCallbackPage />
    </NextIntlClientProvider>
  )
}

const back = () =>
  screen.findByRole("button", { name: enMessages.SrnCallback.backToSettings })

describe("/srn-callback's way back", () => {
  it("leads to Settings → System", async () => {
    renderPage()
    await userEvent.click(await back())
    expect(assign).toHaveBeenCalledWith("/settings/system")
    expect(api.completeSrnInstanceLogin).not.toHaveBeenCalled()
  })

  it("leads to the phone's settings tab when the sign-in started there", async () => {
    noteSignInOrigin("/mobile")
    renderPage()
    await userEvent.click(await back())
    expect(assign).toHaveBeenCalledWith("/mobile?tab=settings")
    // Used once.
    expect(localStorage.getItem(SRN_SIGN_IN_FROM_KEY)).toBeNull()
  })
})
