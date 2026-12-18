import { fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"

import {
  isSharedTokenCancel,
  useSharedTokenConfirm,
  type SharedTokenCall,
} from "./shared-token-confirm"

const text = enMessages.RemoteAccess.sharedToken

const NEEDS_TOKEN = {
  code: "permission_denied",
  message: "This takes the shared access token",
  detail: "shared_token_required",
}
const REJECTED = {
  code: "authentication_failed",
  message: "The access token was not accepted",
  detail: "auth_token_rejected",
}

type Outcome = { ok: unknown } | { error: unknown }

function Harness({
  call,
  remember,
  onOutcome,
}: {
  call: SharedTokenCall<string>
  remember?: boolean
  onOutcome: (outcome: Outcome) => void
}) {
  const confirm = useSharedTokenConfirm({ remember })
  return (
    <>
      <button
        type="button"
        onClick={() => {
          confirm.run(call).then(
            (ok) => onOutcome({ ok }),
            (error: unknown) => onOutcome({ error })
          )
        }}
      >
        go
      </button>
      {confirm.dialog}
    </>
  )
}

function mount(call: SharedTokenCall<string>, remember?: boolean) {
  const outcomes: Outcome[] = []
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <Harness
        call={call}
        remember={remember}
        onOutcome={(outcome) => outcomes.push(outcome)}
      />
    </NextIntlClientProvider>
  )
  return outcomes
}

function go() {
  fireEvent.click(screen.getByRole("button", { name: "go" }))
}

async function enterToken(token: string) {
  const input = await screen.findByLabelText(text.label)
  fireEvent.change(input, { target: { value: token } })
  fireEvent.click(screen.getByRole("button", { name: text.confirm }))
}

describe("useSharedTokenConfirm", () => {
  it("leaves a call that goes through alone", async () => {
    const call = vi.fn<SharedTokenCall<string>>(async () => "done")
    const outcomes = mount(call)
    go()
    await waitFor(() => expect(outcomes).toEqual([{ ok: "done" }]))
    expect(call).toHaveBeenCalledTimes(1)
    expect(call).toHaveBeenCalledWith()
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("passes on a failure that is not about the token", async () => {
    const failure = { code: "io_error", message: "disk full" }
    const call = vi.fn<SharedTokenCall<string>>(async () => {
      throw failure
    })
    const outcomes = mount(call)
    go()
    await waitFor(() => expect(outcomes).toEqual([{ error: failure }]))
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("asks for the access token and makes the call again with it", async () => {
    const call = vi
      .fn<SharedTokenCall<string>>(async () => "done")
      .mockRejectedValueOnce(NEEDS_TOKEN)
    const outcomes = mount(call)
    go()
    expect(await screen.findByRole("dialog")).toHaveTextContent(
      text.description
    )
    await enterToken("  shared-secret  ")
    await waitFor(() => expect(outcomes).toEqual([{ ok: "done" }]))
    expect(call).toHaveBeenLastCalledWith({ authToken: "shared-secret" })
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  })

  it("keeps the dialog up while the token is wrong", async () => {
    const call = vi
      .fn<SharedTokenCall<string>>(async () => "done")
      .mockRejectedValueOnce(NEEDS_TOKEN)
      .mockRejectedValueOnce(REJECTED)
      .mockRejectedValueOnce(NEEDS_TOKEN)
    const outcomes = mount(call)
    go()
    await enterToken("typo")
    expect(await screen.findByRole("alert")).toHaveTextContent(text.wrongToken)
    // A device's own token: known to the server, but not the shared one.
    await enterToken("device-token")
    expect(await screen.findByRole("alert")).toHaveTextContent(
      text.notSharedToken
    )
    expect(outcomes).toEqual([])
    expect(screen.getByRole("dialog")).toBeInTheDocument()

    await enterToken("shared-secret")
    await waitFor(() => expect(outcomes).toEqual([{ ok: "done" }]))
    expect(call).toHaveBeenCalledTimes(4)
  })

  it("closes the dialog and fails the action when it fails for its own reasons", async () => {
    const failure = { code: "io_error", message: "disk full" }
    const call = vi
      .fn<SharedTokenCall<string>>(async () => {
        throw failure
      })
      .mockRejectedValueOnce(NEEDS_TOKEN)
    const outcomes = mount(call)
    go()
    await enterToken("shared-secret")
    await waitFor(() => expect(outcomes).toEqual([{ error: failure }]))
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  })

  it("rejects quietly when the person cancels", async () => {
    const call = vi
      .fn<SharedTokenCall<string>>(async () => "done")
      .mockRejectedValueOnce(NEEDS_TOKEN)
    const outcomes = mount(call)
    go()
    await screen.findByRole("dialog")
    fireEvent.click(screen.getByRole("button", { name: text.cancel }))
    await waitFor(() => expect(outcomes).toHaveLength(1))
    const [outcome] = outcomes
    expect("error" in outcome && isSharedTokenCancel(outcome.error)).toBe(true)
    expect(call).toHaveBeenCalledTimes(1)
  })

  it("uses a remembered token again only where asked to", async () => {
    const call = vi
      .fn<SharedTokenCall<string>>(async () => "done")
      .mockRejectedValueOnce(NEEDS_TOKEN)
    const outcomes = mount(call, true)
    go()
    await enterToken("shared-secret")
    await waitFor(() => expect(outcomes).toHaveLength(1))
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())

    go()
    await waitFor(() => expect(outcomes).toHaveLength(2))
    expect(call).toHaveBeenCalledTimes(3)
    expect(call).toHaveBeenLastCalledWith({ authToken: "shared-secret" })
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("asks again when the remembered token stops working", async () => {
    const call = vi
      .fn<SharedTokenCall<string>>(async () => "done")
      .mockRejectedValueOnce(NEEDS_TOKEN)
    const outcomes = mount(call, true)
    go()
    await enterToken("old-secret")
    await waitFor(() => expect(outcomes).toHaveLength(1))
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())

    call.mockRejectedValueOnce(REJECTED)
    go()
    await enterToken("new-secret")
    await waitFor(() => expect(outcomes).toHaveLength(2))
    expect(call).toHaveBeenLastCalledWith({ authToken: "new-secret" })
  })
})
