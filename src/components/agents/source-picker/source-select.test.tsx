import { act, cleanup, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import { listSources } from "@/lib/api/sources"
import { resetSourcesForTest } from "@/stores/sources-store"

import { SourceSelect, useSourceName } from "./source-select"
import { testSource, testSources } from "./test-fixtures"

vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn(),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(() => Promise.resolve(() => {})),
  onTransportReconnect: () => null,
}))

const ME = testSource("claude_code", "", { account: "me@example.com" })
const WORK = testSource("claude_code@work", "Work", { color: "#2563eb" })

const listed = vi.mocked(listSources)
const select = () => screen.queryByRole("combobox", { name: "Connection" })

/** Renders `node` once the sources are read. */
async function show(node: ReactNode) {
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {node}
    </NextIntlClientProvider>
  )
  await act(async () => {})
}

beforeEach(() => {
  resetSourcesForTest()
  listed.mockResolvedValue([
    testSources("claude_code", [ME, WORK]),
    testSources("codex", [testSource("codex")]),
  ])
})

afterEach(() => {
  cleanup()
  vi.clearAllMocks()
  resetSourcesForTest()
})

describe("SourceSelect", () => {
  it("renders nothing for an agent with one source, or no agent", async () => {
    await show(
      <>
        <SourceSelect kind="codex" value={null} onChange={vi.fn()} />
        <SourceSelect kind={null} value={null} onChange={vi.fn()} />
      </>
    )
    expect(listed).toHaveBeenCalledTimes(1)
    expect(select()).toBeNull()
  })

  it("offers Automatic first, then each source by its name", async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    await show(
      <SourceSelect kind="claude_code" value={null} onChange={onChange} />
    )
    expect(select()).toHaveTextContent("Automatic")
    await user.click(select()!)
    const options = await screen.findAllByRole("option")
    expect(options.map((option) => option.textContent)).toEqual([
      "Automatic",
      "me@example.com",
      "Work",
    ])
    await user.click(screen.getByRole("option", { name: "me@example.com" }))
    // The bare kind is a fixed pick, not "by the rules".
    expect(onChange).toHaveBeenCalledWith("claude_code")
  })

  it("goes back to the rules", async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    await show(
      <SourceSelect kind="claude_code" value={WORK.id} onChange={onChange} />
    )
    expect(select()).toHaveTextContent("Work")
    await user.click(select()!)
    await user.click(await screen.findByRole("option", { name: "Automatic" }))
    expect(onChange).toHaveBeenCalledWith(null)
  })

  it("shows a removed one by its name, and doesn't offer it", async () => {
    const user = userEvent.setup()
    const gone = { ...WORK, removed_at: "2026-12-20T10:00:00Z" }
    listed.mockResolvedValue([
      testSources("claude_code", [ME], { removed: [gone] }),
    ])
    await show(
      <SourceSelect kind="claude_code" value={WORK.id} onChange={vi.fn()} />
    )
    expect(select()).toHaveTextContent("Work")
    await user.click(select()!)
    const option = await screen.findByRole("option", { name: "Work" })
    expect(option).toHaveAttribute("aria-disabled", "true")
    expect(option).toHaveTextContent("Removed")
  })

  it("is the same under the phone UI: a select a settings row can stack", async () => {
    await show(
      <MobileUiProvider>
        <div data-testid="control">
          <SourceSelect kind="claude_code" value={WORK.id} onChange={vi.fn()} />
        </div>
      </MobileUiProvider>
    )
    // Its own trigger is the control's direct child: `SettingRow`'s phone
    // layout puts a combobox under the title at full width.
    expect(select()!.parentElement).toBe(screen.getByTestId("control"))
  })
})

describe("useSourceName", () => {
  function Names({ ids }: { ids: string[] }) {
    const name = useSourceName()
    return <p>{ids.map(name).join(", ")}</p>
  }

  it("names what is listed, and an unknown one by its slug", async () => {
    await show(
      <Names ids={["claude_code@work", "claude_code", "claude_code@gone"]} />
    )
    expect(screen.getByText("Work, me@example.com, gone")).toBeInTheDocument()
  })
})
