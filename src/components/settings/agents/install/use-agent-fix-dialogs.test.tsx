import {
  act,
  cleanup,
  render,
  renderHook,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, describe, expect, it, vi } from "vitest"

import { ready } from "@/components/agents/readiness-row/test-fixtures"
import {
  READINESS_FIXES,
  type ReadinessFix,
  type ReadinessSnapshot,
} from "@/lib/agent-contract"

interface StubProps {
  instance: string
  open: boolean
  onOpenChange: (open: boolean) => void
  onChooseBinary?: () => void
  onSnapshot?: (snapshot: ReadinessSnapshot) => void
}

// The dialogs have their own tests; here only which one is up matters.
vi.mock("./agent-install-dialog", () => ({
  AgentInstallDialog: ({
    instance,
    open,
    onOpenChange,
    onChooseBinary,
  }: StubProps) =>
    open ? (
      <div role="dialog" aria-label={`Install ${instance}`}>
        <button type="button" onClick={onChooseBinary}>
          Choose instead
        </button>
        <button type="button" onClick={() => onOpenChange(false)}>
          Close install
        </button>
      </div>
    ) : null,
}))
vi.mock("./choose-binary-dialog", () => ({
  ChooseBinaryDialog: ({ instance, open, onSnapshot }: StubProps) =>
    open ? (
      <div role="dialog" aria-label={`Choose a binary for ${instance}`}>
        <button type="button" onClick={() => onSnapshot?.(ready(instance))}>
          Chosen
        </button>
      </div>
    ) : null,
}))

import { useAgentFixDialogs } from "./use-agent-fix-dialogs"

function Harness({
  onSnapshot,
}: {
  onSnapshot?: (snapshot: ReadinessSnapshot) => void
}) {
  const { handle, dialogs } = useAgentFixDialogs({ onSnapshot })
  const fixes: [string, ReadinessFix][] = [
    ["codex", "install"],
    ["pi", "choose_binary"],
  ]
  return (
    <>
      {fixes.map(([instance, fix]) => (
        <button key={fix} type="button" onClick={() => handle(instance, fix)}>
          {`${fix} ${instance}`}
        </button>
      ))}
      {dialogs}
    </>
  )
}

afterEach(() => {
  cleanup()
})

describe("useAgentFixDialogs", () => {
  it("takes install and choose_binary, and leaves every other fix", () => {
    const { result } = renderHook(() => useAgentFixDialogs())
    const handled: ReadinessFix[] = []
    for (const fix of READINESS_FIXES) {
      act(() => {
        if (result.current.handle("codex", fix)) handled.push(fix)
      })
    }
    expect(handled).toEqual(["install", "choose_binary"])
  })

  it("renders nothing until a dialog is asked for", () => {
    const { result } = renderHook(() => useAgentFixDialogs())
    expect(result.current.dialogs).toBeNull()
  })

  it("opens the install dialog for install", async () => {
    render(<Harness />)
    await userEvent.click(screen.getByRole("button", { name: "install codex" }))
    expect(
      screen.getByRole("dialog", { name: "Install codex" })
    ).toBeInTheDocument()
    await userEvent.click(screen.getByRole("button", { name: "Close install" }))
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  })

  it("opens the choose-binary dialog for choose_binary", async () => {
    const onSnapshot = vi.fn()
    render(<Harness onSnapshot={onSnapshot} />)
    await userEvent.click(
      screen.getByRole("button", { name: "choose_binary pi" })
    )
    const dialog = screen.getByRole("dialog", {
      name: "Choose a binary for pi",
    })
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Chosen" })
    )
    expect(onSnapshot).toHaveBeenCalledWith(ready("pi"))
  })

  it("swaps a failed install for the choose-binary dialog", async () => {
    render(<Harness />)
    await userEvent.click(screen.getByRole("button", { name: "install codex" }))
    await userEvent.click(
      screen.getByRole("button", { name: "Choose instead" })
    )
    expect(
      screen.getByRole("dialog", { name: "Choose a binary for codex" })
    ).toBeInTheDocument()
    expect(screen.queryByRole("dialog", { name: "Install codex" })).toBeNull()
  })
})
