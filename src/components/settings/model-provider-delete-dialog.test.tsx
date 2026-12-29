import { render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({ impact: vi.fn(), remove: vi.fn() }))

vi.mock("@/lib/api/model-providers", () => ({
  getProviderDeleteImpact: h.impact,
  deleteModelProvider: h.remove,
}))
vi.mock("sonner", () => ({ toast: { success: vi.fn() } }))

import enMessages from "@/i18n/messages/en.json"
import type { ProviderDeleteImpact } from "@/lib/api/model-providers"
import type { ModelProviderInfo } from "@/lib/types"

import { ModelProviderDeleteDialog } from "./model-provider-delete-dialog"

const RELAY: ModelProviderInfo = {
  id: 3,
  uid: "u3",
  name: "Relay",
  has_key: true,
  no_key: false,
  endpoints: [],
  models: [],
  preset_id: null,
  sources: [],
  created_at: "",
  updated_at: "",
}

const UNUSED: ProviderDeleteImpact = {
  sources: [],
  conversations: 0,
  speech: false,
}

function renderDialog() {
  const onOpenChange = vi.fn()
  const onDeleted = vi.fn()
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ModelProviderDeleteDialog
        provider={RELAY}
        open
        onOpenChange={onOpenChange}
        onDeleted={onDeleted}
      />
    </NextIntlClientProvider>
  )
  return { onOpenChange, onDeleted, user: userEvent.setup() }
}

const deleteButton = () => screen.getByRole("button", { name: "Delete" })

beforeEach(() => {
  vi.clearAllMocks()
  h.impact.mockResolvedValue(UNUSED)
  h.remove.mockResolvedValue(undefined)
})

describe("ModelProviderDeleteDialog", () => {
  it("says what goes with it before it can be deleted", async () => {
    let answer: (impact: ProviderDeleteImpact) => void = () => {}
    h.impact.mockReturnValue(
      new Promise<ProviderDeleteImpact>((resolve) => {
        answer = resolve
      })
    )
    renderDialog()
    expect(
      screen.getByRole("alertdialog", { name: "Delete “Relay”?" })
    ).toBeVisible()
    expect(deleteButton()).toBeDisabled()

    answer({
      sources: [
        { instance: "claude_code@relay", name: "" },
        { instance: "codex@relay", name: "Work" },
        { instance: "codex@relay-2", name: "" },
      ],
      conversations: 12,
      speech: true,
    })
    expect(
      await screen.findByText(
        "In use by Claude Code, Codex, with 12 conversations. Their history stays; to go on with one, you pick another connection."
      )
    ).toBeVisible()
    expect(
      screen.getByText(
        "Cloud speech recognition uses it too. Afterwards, choose another provider in the voice settings."
      )
    ).toBeVisible()
    expect(deleteButton()).toBeEnabled()
    expect(h.impact).toHaveBeenCalledWith(3)
    expect(h.remove).not.toHaveBeenCalled()
  })

  it("says what was fixed to it, and who can't start without it", async () => {
    h.impact.mockResolvedValue({
      sources: [{ instance: "codex@relay", name: "" }],
      conversations: 0,
      fixed: ["Nightly", "Ada"],
      last: ["codex"],
      speech: false,
    } satisfies ProviderDeleteImpact)
    renderDialog()
    expect(
      await screen.findByText(
        "Set to always use it, and back to choosing by the rules afterwards: Nightly, Ada"
      )
    ).toBeVisible()
    expect(
      screen.getByText(/^This is the last connection of Codex\./)
    ).toBeVisible()
  })

  it("deletes one nobody uses, then closes", async () => {
    const { onOpenChange, onDeleted, user } = renderDialog()
    expect(await screen.findByText("No agent uses it.")).toBeVisible()
    await user.click(deleteButton())
    await waitFor(() => expect(onDeleted).toHaveBeenCalledTimes(1))
    expect(h.remove).toHaveBeenCalledWith(3)
    expect(onOpenChange).toHaveBeenCalledWith(false)
  })

  it("waits until it could be read what uses it", async () => {
    h.impact.mockRejectedValueOnce(new Error("no answer"))
    const { user } = renderDialog()
    expect(await screen.findByText("no answer")).toBeVisible()
    expect(deleteButton()).toBeDisabled()
    await user.click(screen.getByRole("button", { name: "Try again" }))
    expect(await screen.findByText("No agent uses it.")).toBeVisible()
    expect(deleteButton()).toBeEnabled()
    expect(screen.queryByText("no answer")).toBeNull()
  })

  it("stays with the reason when deleting failed", async () => {
    h.remove.mockRejectedValue(new Error("disk full"))
    const { onOpenChange, onDeleted, user } = renderDialog()
    await screen.findByText("No agent uses it.")
    await user.click(deleteButton())
    expect(await screen.findByText("disk full")).toBeVisible()
    expect(deleteButton()).toBeEnabled()
    expect(onOpenChange).not.toHaveBeenCalled()
    expect(onDeleted).not.toHaveBeenCalled()
  })
})
