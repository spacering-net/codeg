import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { useEffect } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import { resetSourcesForTest, useSourcesStore } from "@/stores/sources-store"

import { useSourceFixes, type SourceFixes } from "./source-fixes"

const h = vi.hoisted(() => ({
  updateSource: vi.fn(),
  addFoundSource: vi.fn(),
  getSourceEnv: vi.fn(),
  listModelProviders: vi.fn(),
  listSources: vi.fn(),
}))

vi.mock("@/lib/api/sources", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/sources")>()),
  updateSource: h.updateSource,
  addFoundSource: h.addFoundSource,
  getSourceEnv: h.getSourceEnv,
  listSources: h.listSources,
}))
vi.mock("@/lib/api/model-providers", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/model-providers")>()),
  listModelProviders: h.listModelProviders,
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))

/** The settings' own dialogs, down to their two ends. */
function standIn(label: string, onDone: () => void, onClose: () => void) {
  return (
    <div role="dialog" aria-label={label}>
      <button type="button" onClick={onDone}>
        done
      </button>
      <button type="button" onClick={onClose}>
        close
      </button>
    </div>
  )
}
interface DialogProps {
  onOpenChange: (open: boolean) => void
}
vi.mock("@/components/agents/sign-in", () => ({
  AgentSignInDialog: ({
    instance,
    name,
    onSucceeded,
    onOpenChange,
  }: DialogProps & {
    instance: string
    name: string
    onSucceeded: () => void
  }) =>
    standIn(`sign in ${instance} ${name}`, onSucceeded, () =>
      onOpenChange(false)
    ),
}))
vi.mock("@/components/settings/agents/sources", () => ({
  AddSourceDialog: ({
    kind,
    start,
    onAdded,
    onOpenChange,
  }: DialogProps & {
    kind: string
    start?: string
    onAdded: (id: string) => void
  }) =>
    standIn(
      `add ${kind} ${start ?? "any"}`,
      () => onAdded("codex@new"),
      () => onOpenChange(false)
    ),
}))
vi.mock("@/components/settings/model-provider-dialog", () => ({
  ModelProviderDialog: ({
    provider,
    onSaved,
    onOpenChange,
  }: DialogProps & { provider: { name: string }; onSaved: () => void }) =>
    standIn(`provider ${provider.name}`, onSaved, () => onOpenChange(false)),
}))
vi.mock("@/components/conversations/folder-connections-dialog", () => ({
  FolderConnectionsDialog: ({
    folderId,
    onClose,
  }: {
    folderId: number
    onClose: () => void
  }) => standIn(`folder ${folderId}`, onClose, onClose),
}))

let fixes: SourceFixes
function Surface() {
  const held = useSourceFixes("codex")
  useEffect(() => {
    fixes = held
  })
  return <>{held.dialogs}</>
}

const tell = { onFixed: vi.fn(), onGivenUp: vi.fn() }
const start = (run: () => void) => act(async () => run())
const press = (name: string) =>
  act(async () => {
    fireEvent.click(screen.getByRole("button", { name }))
  })

const CODEX = testSources(
  "codex",
  [
    testSource("codex@work", "Work"),
    testSource("codex@key", "Key", { by_key: true }),
    testSource("codex@glm", "GLM", {
      source_type: "provider",
      provider: { id: 3, name: "GLM" },
    }),
  ],
  { add: { key: { env: "OPENAI_API_KEY", extra: ["OPENAI_BASE_URL"] } } }
)

beforeEach(async () => {
  tell.onFixed.mockReset()
  tell.onGivenUp.mockReset()
  h.updateSource.mockReset().mockResolvedValue({})
  h.addFoundSource.mockReset().mockResolvedValue({ id: "codex" })
  h.getSourceEnv.mockReset().mockResolvedValue({})
  h.listModelProviders.mockReset().mockResolvedValue([{ id: 3, name: "GLM" }])
  h.listSources.mockReset().mockResolvedValue([CODEX])
  useSourcesStore.setState({ kinds: [CODEX] })
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <Surface />
    </NextIntlClientProvider>
  )
  await act(async () => {})
})
afterEach(() => {
  cleanup()
  resetSourcesForTest()
})

describe("a fix with a dialog", () => {
  it("tells of it once, however the dialog closes after", async () => {
    await start(() => fixes.signIn("codex@work", tell))
    expect(
      screen.getByRole("dialog", { name: "sign in codex@work Work" })
    ).toBeInTheDocument()
    await press("done")
    await press("close")
    expect(tell.onFixed).toHaveBeenCalledExactlyOnceWith("codex@work")
    expect(tell.onGivenUp).not.toHaveBeenCalled()
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("tells when it is closed without it", async () => {
    await start(() => fixes.add(tell, "key"))
    expect(
      screen.getByRole("dialog", { name: "add codex key" })
    ).toBeInTheDocument()
    await press("close")
    expect(tell.onGivenUp).toHaveBeenCalledExactlyOnceWith()
    expect(tell.onFixed).not.toHaveBeenCalled()
  })

  it("names the one that was added", async () => {
    await start(() => fixes.add(tell))
    await press("done")
    expect(tell.onFixed).toHaveBeenCalledExactlyOnceWith("codex@new")
  })

  it("opens what the folder uses", async () => {
    await start(() => fixes.folder(7))
    expect(screen.getByRole("dialog", { name: "folder 7" })).toBeInTheDocument()
    await press("close")
    expect(screen.queryByRole("dialog")).toBeNull()
  })
})

describe("another key", () => {
  it("of a provider is set where all its agents get it", async () => {
    await start(() => fixes.changeKey("codex@glm", tell))
    expect(
      screen.getByRole("dialog", { name: "provider GLM" })
    ).toBeInTheDocument()
    await press("done")
    expect(tell.onFixed).toHaveBeenCalledExactlyOnceWith("codex@glm")
  })

  it("of the vendor's keeps the source's other variables", async () => {
    h.getSourceEnv.mockResolvedValue({
      OPENAI_API_KEY: "old",
      HTTPS_PROXY: "http://proxy",
    })
    await start(() => fixes.changeKey("codex@key", tell))
    const field = screen.getByLabelText(/OPENAI_API_KEY/)
    expect(
      screen.getByRole("button", { name: "Save and continue" })
    ).toBeDisabled()
    // Nothing else is asked for.
    expect(screen.queryByRole("textbox")).toBeNull()
    fireEvent.change(field, { target: { value: " new " } })
    await press("Save and continue")
    expect(h.updateSource).toHaveBeenCalledExactlyOnceWith("codex@key", {
      env: { OPENAI_API_KEY: "new", HTTPS_PROXY: "http://proxy" },
    })
    expect(tell.onFixed).toHaveBeenCalledExactlyOnceWith("codex@key")
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("that can't be saved says why and stays open", async () => {
    h.updateSource.mockRejectedValue(new Error("disk full"))
    await start(() => fixes.changeKey("codex@key", tell))
    fireEvent.change(screen.getByLabelText(/OPENAI_API_KEY/), {
      target: { value: "new" },
    })
    await press("Save and continue")
    expect(screen.getByRole("alert")).toHaveTextContent("disk full")
    expect(tell.onFixed).not.toHaveBeenCalled()
    await press("Cancel")
    expect(tell.onGivenUp).toHaveBeenCalledExactlyOnceWith()
  })
})

describe("a fix without a dialog", () => {
  it("is known everywhere before it is told", async () => {
    const order: string[] = []
    h.updateSource.mockImplementation(async () => {
      order.push("saved")
    })
    h.listSources.mockImplementation(async () => {
      order.push("read")
      return [CODEX]
    })
    tell.onFixed.mockImplementation(() => {
      order.push("told")
    })
    await start(() => fixes.turnOn("codex@work", tell))
    expect(h.updateSource).toHaveBeenCalledExactlyOnceWith("codex@work", {
      enabled: true,
    })
    expect(tell.onFixed).toHaveBeenCalledExactlyOnceWith("codex@work")
    expect(order).toEqual(["saved", "read", "told"])
    expect(fixes.busy).toBe(false)
  })

  it("uses what the computer is set up with", async () => {
    await start(() => fixes.addFound("own", tell))
    expect(h.addFoundSource).toHaveBeenCalledExactlyOnceWith("codex", "own")
    expect(tell.onFixed).toHaveBeenCalledExactlyOnceWith("codex")
  })

  it("uses one without asking from now on", async () => {
    await start(() => fixes.useAlways("codex@work", tell))
    expect(h.updateSource).toHaveBeenCalledExactlyOnceWith("codex@work", {
      autoUse: true,
    })
  })

  it("says why it didn't work", async () => {
    h.updateSource.mockRejectedValue(new Error("disk full"))
    await start(() => fixes.turnOn("codex@work", tell))
    expect(tell.onGivenUp).toHaveBeenCalledExactlyOnceWith("disk full")
    expect(tell.onFixed).not.toHaveBeenCalled()
  })
})
