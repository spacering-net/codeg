import { render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const mocks = vi.hoisted(() => ({
  openSettingsWindow: vi.fn(async () => {}),
  toast: {
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
  },
}))
vi.mock("sonner", () => ({ toast: Object.assign(vi.fn(), mocks.toast) }))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<object>()),
  openSettingsWindow: mocks.openSettingsWindow,
}))

import { resetExtensionsEnabled } from "@/lib/extensions/experimental"
import { useExtensionsStore } from "@/stores/extensions-store"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type { ExtensionSourcesView } from "@/lib/extensions/types.gen"
import { ExtensionSourcesDialog } from "./sources-dialog"
import { fill, indexStatus, m, Providers, sourcesView } from "./test-fixtures"

let backend: MockTransport

beforeEach(() => {
  localStorage.clear()
  resetExtensionsEnabled()
  // The switch as the window's ExtensionsSync mirrors it.
  useExtensionsStore.setState({ enabled: true })
  mocks.openSettingsWindow.mockClear()
  backend = createMockTransport({ mode: "web" })
  backend.answer("get_experimental_settings", { extensions: true })
})

afterEach(() => {
  resetExtensionsEnabled()
  useExtensionsStore.setState(useExtensionsStore.getInitialState(), true)
})

function renderSources() {
  const onClose = vi.fn()
  render(
    <Providers>
      <ExtensionSourcesDialog onClose={onClose} />
    </Providers>
  )
  return { onClose }
}

const ACME = "https://ext.acme.dev/codeg/index.json"

describe("harness sources dialog", () => {
  it("adds, refreshes and removes an index", async () => {
    let view: ExtensionSourcesView = sourcesView()
    backend.answer("extensions_sources_get", () => view)
    backend.answer("extensions_index_add", (args: Record<string, unknown>) => {
      const added = indexStatus(String(args.url), {
        indexName: "ACME internal",
        entries: 12,
        fetchedAtMs: Date.now(),
      })
      view = { ...view, indexes: [added] }
      return added
    })
    backend.answer("extensions_index_refresh", () => view.indexes)
    backend.answer("extensions_index_remove", () => {
      view = { ...view, indexes: [] }
      return null
    })
    renderSources()
    const user = userEvent.setup()

    expect(await screen.findByText(m.sources.indexes.none)).toBeInTheDocument()
    await user.type(screen.getByLabelText(m.sources.indexes.urlLabel), ACME)
    await user.click(
      screen.getByRole("button", { name: m.sources.indexes.add })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_index_add")?.args).toEqual({
        url: ACME,
      })
    )
    // Named by the index itself, since the subscription has no name.
    const list = await screen.findByRole("list", {
      name: m.sources.indexes.title,
    })
    const entry = within(list).getByRole("listitem", { name: "ACME internal" })
    expect(entry).toHaveTextContent(ACME)

    await user.click(
      within(entry).getByRole("button", {
        name: fill(m.sources.indexes.refresh, { name: "ACME internal" }),
      })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_index_refresh")?.args).toEqual({
        url: ACME,
      })
    )

    await user.click(
      within(entry).getByRole("button", {
        name: fill(m.sources.indexes.remove, { name: "ACME internal" }),
      })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_index_remove")?.args).toEqual({
        url: ACME,
      })
    )
    expect(await screen.findByText(m.sources.indexes.none)).toBeInTheDocument()
  })

  it("marks an http index as not encrypted and shows a failed fetch", async () => {
    backend.answer(
      "extensions_sources_get",
      sourcesView({
        indexes: [
          indexStatus("http://10.0.4.7:8080/index.json", {
            subscription: {
              url: "http://10.0.4.7:8080/index.json",
              name: "Test env",
              addedAtMs: 1,
            },
            error: "connection timed out",
          }),
        ],
      })
    )
    renderSources()

    const entry = await screen.findByRole("listitem", { name: "Test env" })
    expect(
      within(entry).getByText(m.sources.indexes.insecure)
    ).toBeInTheDocument()
    expect(entry).toHaveTextContent(
      fill(m.sources.indexes.fetchFailed, { message: "connection timed out" })
    )
  })

  it("sets and clears the npm registry and its token without showing the token", async () => {
    let view: ExtensionSourcesView = sourcesView()
    backend.answer("extensions_sources_get", () => view)
    backend.answer(
      "extensions_npm_set_registry",
      (args: Record<string, unknown>) => {
        const url = (args.url as string | null) ?? null
        view = {
          ...view,
          npm: {
            ...view.npm,
            url,
            effectiveUrl: url ?? "https://registry.npmjs.org",
          },
        }
        return view
      }
    )
    backend.answer(
      "extensions_npm_set_token",
      (args: Record<string, unknown>) => {
        view = { ...view, npm: { ...view.npm, tokenSet: args.token != null } }
        return view
      }
    )
    renderSources()
    const user = userEvent.setup()

    const registry = await screen.findByLabelText(m.sources.npm.registry)
    expect(screen.getByText(m.sources.npm.default)).toBeInTheDocument()
    await user.type(registry, "https://npm.acme.dev")
    await user.click(
      screen.getByRole("button", { name: m.sources.npm.saveRegistry })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_npm_set_registry")?.args).toEqual({
        url: "https://npm.acme.dev",
      })
    )
    await user.click(
      await screen.findByRole("button", { name: m.sources.npm.useDefault })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_npm_set_registry")?.args).toEqual({
        url: null,
      })
    )

    expect(screen.getByText(m.sources.npm.tokenNotSet)).toBeInTheDocument()
    await user.click(
      screen.getByRole("button", { name: m.sources.npm.setToken })
    )
    const token = screen.getByLabelText(m.sources.npm.token)
    expect(token).toHaveAttribute("type", "password")
    await user.type(token, "s3cret-token")
    // The registry row has a "Save" of its own: the token's is in its form.
    const tokenForm = token.closest("form")
    expect(tokenForm).not.toBeNull()
    await user.click(
      within(tokenForm as HTMLElement).getByRole("button", {
        name: m.sources.npm.saveToken,
      })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_npm_set_token")?.args).toEqual({
        token: "s3cret-token",
      })
    )
    expect(await screen.findByText(m.sources.npm.tokenSet)).toBeInTheDocument()
    // Never shown back, in any form.
    expect(screen.queryByDisplayValue("s3cret-token")).toBeNull()
    expect(document.body.textContent).not.toContain("s3cret-token")

    await user.click(
      screen.getByRole("button", { name: m.sources.npm.clearToken })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_npm_set_token")?.args).toEqual({
        token: null,
      })
    )
    expect(
      await screen.findByText(m.sources.npm.tokenNotSet)
    ).toBeInTheDocument()
  })

  it("shows GitHub hosts with their account status", async () => {
    backend.answer(
      "extensions_sources_get",
      sourcesView({
        github: [
          { host: "github.com", username: "acme-bot" },
          { host: "ghe.acme.dev" },
          {
            host: "git.acme.dev",
            username: "ops",
            problem: "token unreadable",
          },
        ],
      })
    )
    renderSources()
    const user = userEvent.setup()

    const signedIn = await screen.findByRole("listitem", {
      name: "github.com",
    })
    expect(signedIn).toHaveTextContent(
      fill(m.sources.github.signedIn, { username: "acme-bot" })
    )
    expect(
      screen.getByRole("listitem", { name: "ghe.acme.dev" })
    ).toHaveTextContent(m.sources.github.anonymous)
    expect(
      screen.getByRole("listitem", { name: "git.acme.dev" })
    ).toHaveTextContent(
      fill(m.sources.github.problem, { problem: "token unreadable" })
    )

    await user.click(
      screen.getByRole("button", { name: m.sources.github.manage })
    )
    await waitFor(() =>
      expect(mocks.openSettingsWindow).toHaveBeenCalledWith("version-control")
    )
  })
})
