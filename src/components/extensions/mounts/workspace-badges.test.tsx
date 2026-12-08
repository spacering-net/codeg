import { act, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

import b4 from "@/i18n/extensions/B4.json"
import u3 from "@/i18n/extensions/U3.json"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  MountDeclarations,
} from "@/lib/extensions/types.gen"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import {
  BADGE_DEBOUNCE_MS,
  ExtensionWorkspaceBadge,
  ExtensionWorkspaceBadgesProvider,
  MAX_BADGE_BATCH,
} from "./workspace-badges"

const COMMAND = "extensions_contrib_request"

function extension(
  instance: string,
  title: string,
  mounts: MountDeclarations | null,
  activation = `${instance}-1`
): ExtensionContributions {
  const base: ExtensionContributions = {
    instance,
    activation,
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: title },
    media: {},
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [],
    panels: [],
    statusBar: [],
    navBadges: [],
  }
  // `mounts` is the phase-two field of the snapshot (absent when none).
  return mounts ? Object.assign(base, { mounts }) : base
}

// Ids out of order on purpose: extensions are asked by id.
const issues = extension("acme.issues", "Issues", {
  workspaceBadges: [{ id: "open", title: { en: "Open issues" } }],
})
const ci = extension("acme.ci", "CI", {
  workspaceBadges: [{ id: "ci", title: { en: "CI" } }],
})
const plain = extension("acme.plain", "Plain", null)

/** Put contributions in the store, each live under its activation. */
function show(list: ExtensionContributions[], enabled = true) {
  useExtensionsStore.setState({
    enabled,
    phase: "ready",
    extensions: new Map(list.map((entry) => [entry.instance, entry])),
    activations: new Map(
      list.map((entry) => [entry.instance, entry.activation])
    ),
  })
}

function Rows({ ids }: { ids: number[] }) {
  return (
    <NextIntlClientProvider
      locale="en"
      messages={{ extensions: { B4: b4.en, U3: u3.en } }}
    >
      <ExtensionWorkspaceBadgesProvider>
        {ids.map((id) => (
          <div key={id} data-testid={`row-${id}`}>
            <ExtensionWorkspaceBadge folderId={id} />
          </div>
        ))}
      </ExtensionWorkspaceBadgesProvider>
    </NextIntlClientProvider>
  )
}

/** Let the answers come back and render. */
async function flush() {
  await act(async () => {
    for (let i = 0; i < 20; i += 1) await Promise.resolve()
  })
}

/** Advance the clock (the debounce by default), then let answers land. */
async function settle(ms = BADGE_DEBOUNCE_MS) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })
  await flush()
}

function requests() {
  return backend.callsTo(COMMAND)
}

function folderIdsOf(index: number): string[] {
  const input = requests()[index]?.args.input as { folderIds: string[] }
  return input.folderIds
}

function ok(badges: Record<string, unknown>) {
  return { kind: "ok", value: { badges } }
}

function badgeIn(row: number): string[] {
  return Array.from(
    screen.getByTestId(`row-${row}`).querySelectorAll("[data-extension-badge]"),
    (element) => element.getAttribute("data-extension-badge") ?? ""
  )
}

let backend: MockTransport

beforeEach(() => {
  vi.useFakeTimers()
  backend = createMockTransport()
})

afterEach(() => {
  resetExtensionsStore()
  vi.useRealTimers()
})

describe("ExtensionWorkspaceBadge", () => {
  it("asks each extension once per debounce window for all visible rows", async () => {
    backend.answer(COMMAND, ok({}))
    show([issues, ci, plain])
    const view = render(<Rows ids={[3, 1]} />)

    await settle(BADGE_DEBOUNCE_MS - 100)
    expect(requests()).toHaveLength(0)
    // A row scrolls in: the window starts again.
    view.rerender(<Rows ids={[3, 1, 2]} />)
    await settle(BADGE_DEBOUNCE_MS - 1)
    expect(requests()).toHaveLength(0)
    await settle(1)

    // One request per extension that declares a badge, every visible row.
    expect(requests().map((call) => call.args)).toEqual([
      {
        instance: "acme.ci",
        kind: "workspaceBadges",
        id: "ci",
        input: { folderIds: ["1", "2", "3"] },
      },
      {
        instance: "acme.issues",
        kind: "workspaceBadges",
        id: "open",
        input: { folderIds: ["1", "2", "3"] },
      },
    ])

    // Nothing moved: nothing more is asked.
    await settle(BADGE_DEBOUNCE_MS * 3)
    expect(requests()).toHaveLength(2)
  })

  it("shows the badge text with its tone and tooltip", async () => {
    backend.answer(COMMAND, (args: Record<string, unknown>) =>
      args.instance === "acme.issues"
        ? ok({
            "1": {
              text: "3 open",
              tone: "attention",
              tooltip: "3 open issues",
            },
          })
        : ok({ "1": { text: "failed", tone: "error" } })
    )
    show([issues, ci])
    render(<Rows ids={[1, 2]} />)
    await settle()

    const open = screen.getByTitle("3 open issues")
    expect(open).toHaveClass(
      "bg-primary/10",
      "text-primary",
      // Hidden in a sidebar narrower than 12rem.
      "hidden",
      "@[12rem]/workspace-list:inline-flex"
    )
    expect(within(open).getByText("3 open")).toHaveAttribute(
      "aria-hidden",
      "true"
    )
    // Screen readers hear the declared title with the text.
    expect(within(open).getByText("Open issues: 3 open")).toHaveClass("sr-only")

    // No tooltip: the title is the same sentence.
    const failed = screen.getByTitle("CI: failed")
    expect(failed).toHaveClass("bg-destructive/15", "text-destructive")

    // By extension id; a row without badges shows none.
    expect(badgeIn(1)).toEqual(["acme.ci", "acme.issues"])
    expect(screen.getByTestId("row-2")).toBeEmptyDOMElement()
  })

  it("drops answers for rows that scrolled away or an extension that was disabled", async () => {
    show([issues, ci])
    // Asked by id: CI first.
    const ciAnswer = backend.defer(COMMAND)
    const issuesAnswer = backend.defer(COMMAND)
    const view = render(<Rows ids={[1, 2]} />)
    await settle()
    expect(ciAnswer.called).toBe(true)
    expect(issuesAnswer.called).toBe(true)

    // While both are out: row 2 scrolls away and CI is disabled (the
    // activation table drops it before the refetched snapshot does).
    view.rerender(<Rows ids={[1]} />)
    act(() => {
      useExtensionsStore.setState({
        activations: new Map([[issues.instance, issues.activation]]),
      })
    })
    await act(async () => {
      ciAnswer.resolve(ok({ "1": { text: "stale", tone: "error" } }))
      issuesAnswer.resolve(
        ok({ "1": { text: "1 open" }, "2": { text: "2 open" } })
      )
    })
    await flush()

    expect(screen.getByTitle("Open issues: 1 open")).toBeInTheDocument()
    expect(screen.queryByText("stale")).toBeNull()

    // Row 2 comes back: the part of the answer it missed is not used.
    view.rerender(<Rows ids={[1, 2]} />)
    expect(screen.getByTestId("row-2")).toBeEmptyDOMElement()

    // Issues is disabled too: its badge goes.
    act(() => {
      useExtensionsStore.setState({ activations: new Map() })
    })
    expect(badgeIn(1)).toEqual([])
  })

  it("renders nothing while extensions are off", async () => {
    backend.answer(COMMAND, ok({ "1": { text: "3 open" } }))
    show([issues, ci], false)
    const { container } = render(<Rows ids={[1, 2]} />)
    await settle(BADGE_DEBOUNCE_MS * 3)

    expect(backend.calls).toHaveLength(0)
    expect(container.querySelector("[data-extension-badge]")).toBeNull()
    expect(screen.getByTestId("row-1")).toBeEmptyDOMElement()
    expect(screen.getByTestId("row-2")).toBeEmptyDOMElement()
  })

  it("asks for more than 200 visible rows in batches, one after the other", async () => {
    const first = backend.defer(COMMAND)
    backend.answer(COMMAND, ok({ "250": { text: "last" } }))
    show([issues])
    const ids = Array.from({ length: 250 }, (_, index) => index + 1)
    render(<Rows ids={ids} />)
    await settle()

    expect(requests()).toHaveLength(1)
    expect(folderIdsOf(0)).toEqual(ids.slice(0, MAX_BADGE_BATCH).map(String))

    await act(async () => {
      first.resolve(ok({ "1": { text: "first" } }))
    })
    await flush()

    expect(requests()).toHaveLength(2)
    expect(folderIdsOf(1)).toEqual(ids.slice(MAX_BADGE_BATCH).map(String))
    expect(screen.getByTitle("Open issues: first")).toBeInTheDocument()
    expect(screen.getByTitle("Open issues: last")).toBeInTheDocument()
  })

  it("does not ask an extension again while its request is in flight", async () => {
    const held = backend.defer(COMMAND)
    show([issues])
    const view = render(<Rows ids={[1]} />)
    await settle()
    expect(requests()).toHaveLength(1)

    // The visible rows change while the request is out: queued, not sent.
    view.rerender(<Rows ids={[1, 2]} />)
    await settle(BADGE_DEBOUNCE_MS * 3)
    expect(requests()).toHaveLength(1)

    backend.answer(COMMAND, ok({}))
    await act(async () => {
      held.resolve(ok({}))
    })
    await flush()
    await settle()

    expect(requests()).toHaveLength(2)
    expect(folderIdsOf(1)).toEqual(["1", "2"])
  })

  it("asks again for a row that scrolled away and back while its request was out", async () => {
    const held = backend.defer(COMMAND)
    show([issues])
    const view = render(<Rows ids={[1, 2]} />)
    await settle()

    // Away and back before the answer: a new mount of row 2.
    view.rerender(<Rows ids={[1]} />)
    view.rerender(<Rows ids={[1, 2]} />)
    backend.answer(COMMAND, ok({ "2": { text: "fresh" } }))
    await act(async () => {
      held.resolve(ok({ "2": { text: "old" } }))
    })
    await flush()
    expect(screen.queryByText("old")).toBeNull()

    await settle()
    expect(requests()).toHaveLength(2)
    expect(folderIdsOf(1)).toEqual(["1", "2"])
    expect(screen.getByTitle("Open issues: fresh")).toBeInTheDocument()
  })

  it("is not held back by other contributions changing meanwhile", async () => {
    backend.answer(COMMAND, ok({}))
    show([issues])
    render(<Rows ids={[1]} />)
    // A panel posting every 200 ms replaces the store's maps each time.
    for (let tick = 0; tick < 3; tick += 1) {
      await settle(200)
      act(() => {
        useExtensionsStore.setState({
          extensions: new Map([[issues.instance, { ...issues }]]),
        })
      })
    }
    expect(requests()).toHaveLength(1)
  })

  it("drops a badge whose text is longer than 12 characters", async () => {
    backend.answer(
      COMMAND,
      ok({
        "1": { text: "thirteen-char" },
        // Twelve characters, though more UTF-16 units.
        "2": { text: "🙂".repeat(12), tone: "success" },
      })
    )
    show([issues])
    render(<Rows ids={[1, 2]} />)
    await settle()

    expect(screen.getByTestId("row-1")).toBeEmptyDOMElement()
    expect(badgeIn(2)).toEqual(["acme.issues"])
  })
})
