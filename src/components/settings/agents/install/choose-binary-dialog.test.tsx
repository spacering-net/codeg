import { useState } from "react"
import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import { ready } from "@/components/agents/readiness-row/test-fixtures"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import type {
  AgentInstanceId,
  BlockReason,
  ReadinessSnapshot,
} from "@/lib/agent-contract"

type ChooseBinary = (
  instance: AgentInstanceId,
  path: string
) => Promise<ReadinessSnapshot>

const api = vi.hoisted(() => ({
  chooseAgentBinary: vi.fn<ChooseBinary>(),
}))

vi.mock("@/lib/api/agent-readiness", () => ({
  chooseAgentBinary: api.chooseAgentBinary,
}))

import { ChooseBinaryDialog } from "./choose-binary-dialog"

const PATH = "/opt/codex/bin/codex"

function blocked(
  reason: BlockReason,
  extra: Partial<ReadinessSnapshot> = {}
): ReadinessSnapshot {
  return {
    instance: "codex",
    launch: { type: "blocked", reason },
    auth: "unknown",
    install: { type: "idle" },
    ...extra,
  }
}

interface HarnessProps {
  onSnapshot?: (snapshot: ReadinessSnapshot) => void
}

/** A parent that owns `open`, as the real callers do. */
function Harness({ onSnapshot }: HarnessProps) {
  const [open, setOpen] = useState(true)
  return (
    <ChooseBinaryDialog
      instance="codex"
      open={open}
      onOpenChange={setOpen}
      onSnapshot={onSnapshot}
    />
  )
}

function renderDialog(props: HarnessProps = {}, phone = false) {
  const harness = <Harness {...props} />
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      {phone ? <MobileUiProvider>{harness}</MobileUiProvider> : harness}
    </NextIntlClientProvider>
  )
}

/** Types `path` into the open dialog and submits it. */
async function choose(path: string) {
  const dialog = await screen.findByRole("dialog", {
    name: "Choose an installed binary",
  })
  await userEvent.type(
    within(dialog).getByLabelText("Path to the Codex binary"),
    path
  )
  await userEvent.click(
    within(dialog).getByRole("button", { name: "Use this binary" })
  )
  return dialog
}

beforeEach(() => {
  vi.clearAllMocks()
})
afterEach(() => {
  cleanup()
})

describe("ChooseBinaryDialog", () => {
  it("needs a path before it can use one", async () => {
    renderDialog()
    const dialog = await screen.findByRole("dialog", {
      name: "Choose an installed binary",
    })
    expect(
      within(dialog).getByRole("button", { name: "Use this binary" })
    ).toBeDisabled()
    expect(dialog).toHaveTextContent(
      "Point Codeg at a copy of Codex that's already installed."
    )
  })

  it("uses a binary that works", async () => {
    const onSnapshot = vi.fn()
    api.chooseAgentBinary.mockResolvedValue(ready("codex"))
    renderDialog({ onSnapshot })
    const dialog = await choose(`  ${PATH}  `)

    // Sent without the stray spaces.
    expect(api.chooseAgentBinary).toHaveBeenCalledWith("codex", PATH)
    const status = await within(dialog).findByRole("status")
    expect(status).toHaveTextContent(
      "Codeg will use Codex 1.0.0 from this path."
    )
    expect(onSnapshot).toHaveBeenCalledWith(ready("codex"))

    await userEvent.click(within(dialog).getByRole("button", { name: "Done" }))
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  })

  it("uses a binary that still needs a step, like signing in", async () => {
    api.chooseAgentBinary.mockResolvedValue(
      blocked("needs_sign_in", { version: "0.171.0" })
    )
    renderDialog()
    const dialog = await choose(PATH)
    expect(await within(dialog).findByRole("status")).toHaveTextContent(
      "Codeg will use Codex 0.171.0 from this path."
    )
  })

  it("says when the binary is too old", async () => {
    api.chooseAgentBinary.mockResolvedValue(
      blocked("too_old", { version: "0.100.0", min_version: "0.166.0" })
    )
    renderDialog()
    const dialog = await choose(PATH)
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "This is version 0.100.0, which is too old: Codeg needs 0.166.0 or later."
    )
    // Not done yet: the user picks another one.
    expect(within(dialog).queryByRole("button", { name: "Done" })).toBeNull()
  })

  it("says when the version is known not to work", async () => {
    api.chooseAgentBinary.mockResolvedValue(blocked("broken"))
    renderDialog()
    const dialog = await choose(PATH)
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "This version is known not to work with Codeg."
    )
  })

  it("says when the path isn't the agent", async () => {
    api.chooseAgentBinary.mockResolvedValue(blocked("not_installed"))
    renderDialog()
    const dialog = await choose("/usr/bin/true")
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "Codeg couldn't run Codex from this path."
    )
  })

  it("shows the backend's reason when it refuses the path", async () => {
    const onSnapshot = vi.fn()
    api.chooseAgentBinary.mockRejectedValue(
      new Error("not a file: /opt/codex/bin")
    )
    renderDialog({ onSnapshot })
    const dialog = await choose("/opt/codex/bin")
    const alert = await within(dialog).findByRole("alert")
    expect(alert).toHaveTextContent("Codeg didn't accept this path.")
    expect(alert).toHaveTextContent("not a file: /opt/codex/bin")
    expect(onSnapshot).not.toHaveBeenCalled()
  })

  it("says in the user's language that it is no program", async () => {
    api.chooseAgentBinary.mockRejectedValue({
      code: "invalid_input",
      message: "/opt/codex/bin is not an executable file",
      i18n_key: "AgentInstall.choose.notExecutable",
      i18n_params: { path: "/opt/codex/bin" },
    })
    renderDialog()
    const dialog = await choose("/opt/codex/bin")
    const alert = await within(dialog).findByRole("alert")
    expect(alert).toHaveTextContent(
      "/opt/codex/bin isn't a program that can be run."
    )
  })
})

// The phone UI (`/mobile`) shows the same dialog.
describe("ChooseBinaryDialog on the phone UI", () => {
  it("chooses a binary", async () => {
    api.chooseAgentBinary.mockResolvedValue(ready("codex"))
    renderDialog({}, true)
    const dialog = await choose(PATH)
    expect(await within(dialog).findByRole("status")).toHaveTextContent(
      "Codeg will use Codex 1.0.0 from this path."
    )
  })
})
