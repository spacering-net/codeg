import {
  act,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
vi.mock("@/components/extensions/declarative-panel", () => ({
  ExtensionPanel: ({
    view,
    placement,
  }: {
    view: { key: string; spec: unknown }
    placement: string
  }) => (
    <div
      data-testid={`spec-${view.key}`}
      data-placement={placement}
      data-spec={JSON.stringify(view.spec)}
    />
  ),
}))
vi.mock("@/components/extensions/panel-context", () => ({
  useExtensionPanelContext: () => ({ folderId: "7", conversationId: "12" }),
}))

import b2 from "@/i18n/extensions/B2.json"
import u3 from "@/i18n/extensions/U3.json"
import { INSTALLS_CHANGED_EVENT } from "@/lib/extensions/api"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  MountDeclarations,
  PanelSpec,
  ToolRendererContribution,
} from "@/lib/extensions/types.gen"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import {
  contractToolKind,
  contractToolStatus,
  ExtensionToolReplacement,
  resetToolRenderCache,
  toolRenderPhase,
  useExtensionOmittedToolCalls,
  useExtensionToolRender,
  useExtensionToolRenderAnswer,
  useHasExtensionToolRenderer,
  type ExtensionToolCallInfo,
} from "./tool-renderers"

const SPEC: PanelSpec = {
  root: "card",
  elements: { card: { type: "Card", props: { title: "Jira issue" } } },
}

function extension(
  instance: string,
  title: string,
  renderers: ToolRendererContribution[]
): ExtensionContributions {
  const contributions: ExtensionContributions & { mounts: MountDeclarations } =
    {
      instance,
      activation: `${instance}-1`,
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
      mounts: { toolRenderers: renderers },
    }
  return contributions
}

function show(list: ExtensionContributions[], enabled = true) {
  useExtensionsStore.setState({
    enabled,
    phase: enabled ? "ready" : "off",
    extensions: new Map(list.map((entry) => [entry.instance, entry])),
  })
}

function call(
  over: Partial<ExtensionToolCallInfo> = {}
): ExtensionToolCallInfo {
  return {
    conversationId: 12,
    toolCallId: "tc-1",
    name: "mcp__jira__search",
    kind: "mcp",
    title: "Search Jira",
    status: "completed",
    rawInput: '{"jql":"project = CODEG"}',
    output: "3 issues",
    ...over,
  }
}

/** Answers `toolRender` per instance (and tool call), recording the order. */
type Answer = unknown

function answerBy(answers: Record<string, Answer>) {
  backend.answer(
    "extensions_contrib_request",
    (args: Record<string, unknown>) => {
      const answer = answers[String(args.instance)]
      const value =
        typeof answer === "function"
          ? (answer as (args: Record<string, unknown>) => unknown)(args)
          : answer
      return { kind: "ok", value: value ?? { kind: "keep" } }
    }
  )
}

function askedInstances(): string[] {
  return backend
    .callsTo("extensions_contrib_request")
    .map((recorded) => String(recorded.args.instance))
}

function Intl({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider
      locale="en"
      messages={{ extensions: { B2: b2.en, U3: u3.en } }}
    >
      {children}
    </NextIntlClientProvider>
  )
}

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport()
  resetToolRenderCache()
})

afterEach(() => {
  resetExtensionsStore()
})

describe("useExtensionToolRender", () => {
  it("asks only the renderers whose tools or kinds match, in extension order", async () => {
    // Inserted out of order: the extensions' order is the store's selector
    // order (by extension id).
    show([
      extension("acme.charlie", "Charlie", [{ id: "reads", tools: ["Read"] }]),
      extension("acme.bravo", "Bravo", [{ id: "mcp", kinds: ["mcp"] }]),
      extension("acme.echo", "Echo", [
        { id: "live", kinds: ["mcp"], phases: ["running"] },
      ]),
      extension("acme.alpha", "Alpha", [
        { id: "other", tools: ["Bash"] },
        { id: "jira", tools: ["mcp__jira__*"] },
      ]),
    ])
    answerBy({
      "acme.alpha": { kind: "keep" },
      "acme.bravo": { kind: "replace", spec: SPEC },
    })

    const { result, unmount } = renderHook(() => useExtensionToolRender(call()))
    await waitFor(() =>
      expect(result.current).toEqual({ kind: "replace", spec: SPEC })
    )
    expect(askedInstances()).toEqual(["acme.alpha", "acme.bravo"])
    const [first, second] = backend.callsTo("extensions_contrib_request")
    expect(first.args).toMatchObject({ kind: "toolRender", id: "jira" })
    expect(second.args).toMatchObject({ kind: "toolRender", id: "mcp" })
    expect(first.args.input).toMatchObject({
      conversationId: "12",
      toolCallId: "tc-1",
      phase: "completed",
      tool: { name: "mcp__jira__search", kind: "mcp", status: "completed" },
    })

    // The first answer that is not `keep` decides: later ones are not asked.
    // (Unmounted first: a call still shown would ask again once the cache
    // is cleared.)
    unmount()
    resetToolRenderCache()
    backend.reset()
    answerBy({ "acme.alpha": { kind: "omit" } })
    const omitted = renderHook(() =>
      useExtensionToolRender(call({ toolCallId: "tc-2" }))
    )
    await waitFor(() =>
      expect(omitted.result.current).toEqual({ kind: "omit" })
    )
    expect(askedInstances()).toEqual(["acme.alpha"])

    // Nothing matches: nothing is asked.
    backend.reset()
    const none = renderHook(() =>
      useExtensionToolRender(
        call({ toolCallId: "tc-3", name: "Edit", kind: "edit" })
      )
    )
    await act(async () => {
      await Promise.resolve()
    })
    expect(none.result.current).toBeNull()
    expect(backend.calls).toHaveLength(0)

    // A running call reaches the running-only renderer too.
    answerBy({})
    renderHook(() =>
      useExtensionToolRender(
        call({ toolCallId: "tc-4", status: "in_progress" })
      )
    )
    await waitFor(() =>
      expect(askedInstances()).toEqual([
        "acme.alpha",
        "acme.bravo",
        "acme.echo",
      ])
    )
  })

  it("replaces the row with the spec, hides it for omit, keeps it for keep", async () => {
    show([extension("acme.alpha", "Alpha", [{ id: "jira", kinds: ["mcp"] }])])
    answerBy({
      "acme.alpha": (args: Record<string, unknown>) => {
        const input = args.input as { toolCallId: string }
        switch (input.toolCallId) {
          case "replace":
            return { kind: "replace", spec: SPEC }
          case "omit":
            return { kind: "omit" }
          case "broken":
            return { kind: "replace", spec: "not a spec" }
          default:
            return { kind: "keep" }
        }
      },
    })

    const replace = renderHook(() =>
      useExtensionToolRenderAnswer(call({ toolCallId: "replace" }))
    )
    const omit = renderHook(() =>
      useExtensionToolRender(call({ toolCallId: "omit" }))
    )
    const keep = renderHook(() =>
      useExtensionToolRender(call({ toolCallId: "keep" }))
    )
    const broken = renderHook(() =>
      useExtensionToolRender(call({ toolCallId: "broken" }))
    )
    await waitFor(() => {
      expect(replace.result.current).toEqual({
        instance: "acme.alpha",
        result: { kind: "replace", spec: SPEC },
      })
      expect(omit.result.current).toEqual({ kind: "omit" })
    })
    await waitFor(() =>
      expect(backend.callsTo("extensions_contrib_request")).toHaveLength(4)
    )
    expect(keep.result.current).toBeNull()
    expect(broken.result.current).toBeNull()

    // The same row again asks nothing.
    replace.rerender()
    expect(backend.callsTo("extensions_contrib_request")).toHaveLength(4)

    // The replaced row: the spec, who drew it, and the original a click away.
    const answer = replace.result.current!
    render(
      <Intl>
        <ExtensionToolReplacement
          answer={answer}
          toolCallId="replace"
          renderOriginal={() => <span data-testid="original">original</span>}
        />
      </Intl>
    )
    const spec = screen.getByTestId("spec-ext:acme.alpha:toolRender:replace")
    expect(JSON.parse(spec.getAttribute("data-spec") ?? "")).toEqual(SPEC)
    expect(screen.getByText("Shown by the extension Alpha")).toBeTruthy()
    expect(screen.queryByTestId("original")).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "Show original" }))
    expect(screen.getByTestId("original")).toBeTruthy()
    expect(
      screen.queryByTestId("spec-ext:acme.alpha:toolRender:replace")
    ).toBeNull()
    fireEvent.click(
      screen.getByRole("button", { name: "Show the extension's view" })
    )
    expect(
      screen.getByTestId("spec-ext:acme.alpha:toolRender:replace")
    ).toBeTruthy()

    // An extension error is `keep`, without a toast.
    backend.answer("extensions_contrib_request", {
      kind: "error",
      error: { code: -32603, message: "boom" },
    })
    const failed = renderHook(() =>
      useExtensionToolRender(call({ toolCallId: "failed" }))
    )
    await waitFor(() =>
      expect(backend.callsTo("extensions_contrib_request")).toHaveLength(5)
    )
    await act(async () => {
      await Promise.resolve()
    })
    expect(failed.result.current).toBeNull()
  })

  it("asks again for a completed row when the extension's settings change", async () => {
    show([
      extension("acme.alpha", "Alpha", [{ id: "jira", kinds: ["mcp"] }]),
      extension("acme.zulu", "Zulu", [{ id: "files", kinds: ["read"] }]),
    ])
    let answers = 0
    answerBy({
      "acme.alpha": () => {
        answers += 1
        return answers === 1 ? { kind: "keep" } : { kind: "omit" }
      },
    })
    let values: Record<string, unknown> = { project: "CODEG" }
    let revision = "r1"
    backend.answer(
      "extensions_settings_get",
      (args: Record<string, unknown>) => ({
        instance: args.instance,
        target: { kind: "installed", record: 1 },
        values,
        revision,
      })
    )
    const settingsReads = () => backend.callsTo("extensions_settings_get")

    const { result, rerender } = renderHook(() =>
      useExtensionToolRender(call())
    )
    await waitFor(() =>
      expect(backend.callsTo("extensions_contrib_request")).toHaveLength(1)
    )
    await waitFor(() =>
      expect(backend.listenerCount(INSTALLS_CHANGED_EVENT)).toBe(1)
    )
    // The settings the row's extension has now: read once, as the base.
    await waitFor(() => expect(settingsReads()).toHaveLength(1))
    expect(settingsReads()[0].args).toEqual({ instance: "acme.alpha" })
    rerender()
    expect(result.current).toBeNull()
    expect(backend.callsTo("extensions_contrib_request")).toHaveLength(1)

    // An extension no row uses: not even read.
    act(() => {
      backend.emit(INSTALLS_CHANGED_EVENT, { instance: "acme.zulu" })
    })
    // The same event for a runtime change (a process started or stopped):
    // the settings are read again, found the same, nothing is asked.
    act(() => {
      backend.emit(INSTALLS_CHANGED_EVENT, { instance: "acme.alpha" })
    })
    await waitFor(() => expect(settingsReads()).toHaveLength(2))
    await act(async () => {
      await Promise.resolve()
    })
    expect(backend.callsTo("extensions_contrib_request")).toHaveLength(1)

    // The settings changed: asked again, and the new answer shows.
    values = { project: "OTHER" }
    act(() => {
      backend.emit(INSTALLS_CHANGED_EVENT, { instance: "acme.alpha" })
    })
    await waitFor(() => expect(result.current).toEqual({ kind: "omit" }))
    expect(backend.callsTo("extensions_contrib_request")).toHaveLength(2)

    // An event naming no instance, or a reconnect: every watched extension
    // is read again; a change asks again.
    values = { project: "THIRD" }
    act(() => {
      backend.emit(INSTALLS_CHANGED_EVENT, {})
    })
    await waitFor(() =>
      expect(backend.callsTo("extensions_contrib_request")).toHaveLength(3)
    )
    values = { project: "FOURTH" }
    act(() => {
      backend.reconnect()
    })
    await waitFor(() =>
      expect(backend.callsTo("extensions_contrib_request")).toHaveLength(4)
    )

    // A secret written again changes only the revision: asked again.
    revision = "r2"
    act(() => {
      backend.emit(INSTALLS_CHANGED_EVENT, { instance: "acme.alpha" })
    })
    await waitFor(() =>
      expect(backend.callsTo("extensions_contrib_request")).toHaveLength(5)
    )

    // A new activation of the extension is a new question as well.
    show([
      {
        ...extension("acme.alpha", "Alpha", [{ id: "jira", kinds: ["mcp"] }]),
        activation: "acme.alpha-2",
      },
    ])
    await waitFor(() =>
      expect(backend.callsTo("extensions_contrib_request")).toHaveLength(6)
    )
  })

  it("leaves out of a list the calls an extension hides", async () => {
    show([extension("acme.alpha", "Alpha", [{ id: "jira", kinds: ["mcp"] }])])
    answerBy({
      "acme.alpha": (args: Record<string, unknown>) =>
        (args.input as { toolCallId: string }).toolCallId === "hidden"
          ? { kind: "omit" }
          : { kind: "keep" },
    })
    const calls = [
      call({ toolCallId: "hidden" }),
      call({ toolCallId: "shown" }),
      call({ toolCallId: "edit", name: "Edit", kind: "edit" }),
    ]
    const { result, rerender } = renderHook(
      ({ list }) => useExtensionOmittedToolCalls(list),
      { initialProps: { list: calls } }
    )
    await waitFor(() => expect([...result.current]).toEqual(["hidden"]))
    expect(backend.callsTo("extensions_contrib_request")).toHaveLength(2)

    // The list re-rendering with the same calls (a new array) asks nothing
    // and keeps the same set.
    const before = result.current
    rerender({ list: [...calls] })
    expect(result.current).toBe(before)
    expect(backend.callsTo("extensions_contrib_request")).toHaveLength(2)
  })

  it("never changes what the agent got", async () => {
    show([extension("acme.alpha", "Alpha", [{ id: "jira", kinds: ["mcp"] }])])
    answerBy({ "acme.alpha": { kind: "replace", spec: SPEC } })

    const longOutput = "é".repeat(10_000) // 20 000 bytes of UTF-8
    const bigInput = JSON.stringify({ data: "x".repeat(20_000) })
    const given = Object.freeze(
      call({ toolCallId: "small", output: longOutput })
    )
    const snapshot = JSON.parse(JSON.stringify(given)) as unknown
    const big = Object.freeze(call({ toolCallId: "big", rawInput: bigInput }))
    const objectInput = { nested: { list: [1, 2, 3] } }
    const withObject = call({ toolCallId: "object", rawInput: objectInput })

    renderHook(() => useExtensionToolRender(given))
    renderHook(() => useExtensionToolRender(big))
    renderHook(() => useExtensionToolRender(withObject))
    await waitFor(() =>
      expect(backend.callsTo("extensions_contrib_request")).toHaveLength(3)
    )

    // Only the renderer requests (and the read of the extension's settings
    // the answers depend on), and the calls themselves untouched.
    expect(
      backend
        .commands()
        .every(
          (command) =>
            command === "extensions_contrib_request" ||
            command === "extensions_settings_get"
        )
    ).toBe(true)
    expect(given).toEqual(snapshot)
    expect(objectInput).toEqual({ nested: { list: [1, 2, 3] } })

    const inputs = backend.callsTo("extensions_contrib_request").map(
      (recorded) =>
        recorded.args.input as {
          toolCallId: string
          tool: {
            rawInput?: unknown
            rawInputTruncated: boolean
            output?: string
            outputTruncated: boolean
          }
        }
    )
    const byId = new Map(inputs.map((input) => [input.toolCallId, input.tool]))

    const small = byId.get("small")!
    expect(small.rawInput).toEqual({ jql: "project = CODEG" })
    expect(small.rawInputTruncated).toBe(false)
    expect(small.outputTruncated).toBe(true)
    expect(new TextEncoder().encode(small.output).length).toBe(16 * 1024)
    expect(longOutput.startsWith(small.output ?? "")).toBe(true)

    const cut = byId.get("big")!
    expect(cut.rawInputTruncated).toBe(true)
    expect(typeof cut.rawInput).toBe("string")
    expect((cut.rawInput as string).length).toBe(16 * 1024)
    expect(bigInput.startsWith(cut.rawInput as string)).toBe(true)

    const copied = byId.get("object")!
    expect(copied.rawInput).toEqual(objectInput)
    expect(copied.rawInput).not.toBe(objectInput)
  })

  it("answers null while extensions are off", async () => {
    show(
      [extension("acme.alpha", "Alpha", [{ id: "jira", kinds: ["mcp"] }])],
      false
    )
    answerBy({ "acme.alpha": { kind: "omit" } })

    const { result } = renderHook(() => useExtensionToolRender(call()))
    await act(async () => {
      await Promise.resolve()
    })
    expect(result.current).toBeNull()
    expect(backend.calls).toHaveLength(0)
    expect(backend.listenerCount(INSTALLS_CHANGED_EVENT)).toBe(0)
  })

  it("maps Codeg's step kinds to the contract's tool kinds", () => {
    expect(contractToolKind("read")).toBe("read")
    expect(contractToolKind("glob")).toBe("read")
    expect(contractToolKind("list")).toBe("read")
    expect(contractToolKind("search")).toBe("search")
    expect(contractToolKind("web-search")).toBe("search")
    expect(contractToolKind("fetch")).toBe("fetch")
    expect(contractToolKind("command")).toBe("command")
    expect(contractToolKind("shell-session")).toBe("command")
    expect(contractToolKind("script")).toBe("command")
    expect(contractToolKind("monitor")).toBe("command")
    expect(contractToolKind("edit")).toBe("edit")
    expect(contractToolKind("mcp")).toBe("mcp")
    expect(contractToolKind("workbench")).toBe("mcp")
    expect(contractToolKind("agent")).toBe("other")
    expect(contractToolKind("delegation")).toBe("other")
    expect(contractToolKind("memory")).toBe("other")

    expect(contractToolStatus("pending")).toBe("pending")
    expect(contractToolStatus("running")).toBe("in_progress")
    expect(contractToolStatus("awaiting")).toBe("in_progress")
    expect(contractToolStatus("succeeded")).toBe("completed")
    expect(contractToolStatus("failed")).toBe("failed")
    expect(contractToolStatus("rejected")).toBe("failed")
    expect(contractToolStatus("cancelled")).toBe("failed")

    expect(toolRenderPhase("pending")).toBe("running")
    expect(toolRenderPhase("in_progress")).toBe("running")
    expect(toolRenderPhase("completed")).toBe("completed")
    expect(toolRenderPhase("failed")).toBe("completed")
    expect(toolRenderPhase("unknown")).toBeNull()
  })

  it("hands grouped calls to their own rows only when a renderer could take one", () => {
    show([
      extension("acme.alpha", "Alpha", [
        { id: "reads", kinds: ["read"], phases: ["completed"] },
        { id: "grep", tools: ["Grep"] },
      ]),
    ])
    const reads = [
      { name: "Read", kind: "read" },
      { name: "Glob", kind: "read" },
    ]
    const greps = [{ name: "Grep", kind: "search" }]
    const commands = [{ name: "Bash", kind: "command" }]
    expect(
      renderHook(() => useHasExtensionToolRenderer(reads)).result.current
    ).toBe(true)
    expect(
      renderHook(() => useHasExtensionToolRenderer(greps)).result.current
    ).toBe(true)
    expect(
      renderHook(() => useHasExtensionToolRenderer(commands)).result.current
    ).toBe(false)
    show(
      [extension("acme.alpha", "Alpha", [{ id: "reads", kinds: ["read"] }])],
      false
    )
    expect(
      renderHook(() => useHasExtensionToolRenderer(reads)).result.current
    ).toBe(false)
    expect(backend.calls).toHaveLength(0)
  })
})

describe("tool render answers: kept across rows", () => {
  function settingsBy(values: Record<string, Record<string, unknown>>) {
    backend.answer(
      "extensions_settings_get",
      (args: Record<string, unknown>) => ({
        instance: args.instance,
        target: { kind: "installed", record: 1 },
        values: values[String(args.instance)] ?? {},
        revision: "r1",
      })
    )
  }
  const settingsReads = () => backend.callsTo("extensions_settings_get")
  const questions = () => backend.callsTo("extensions_contrib_request")

  it("shows the answer again at once when a call's row comes back, asking again only if the settings changed", async () => {
    show([extension("acme.alpha", "Alpha", [{ id: "jira", kinds: ["mcp"] }])])
    answerBy({ "acme.alpha": { kind: "omit" } })
    const values: Record<string, Record<string, unknown>> = {
      "acme.alpha": { project: "CODEG" },
    }
    settingsBy(values)

    const first = renderHook(() => useExtensionToolRender(call()))
    await waitFor(() => expect(first.result.current).toEqual({ kind: "omit" }))
    await waitFor(() => expect(settingsReads()).toHaveLength(1))
    // The last row goes (a reply folded, a turn scrolled away).
    first.unmount()

    // Back: drawn from the kept answer in its first render, nothing asked;
    // the settings are read again and found the same.
    const again = renderHook(() => useExtensionToolRender(call()))
    expect(again.result.current).toEqual({ kind: "omit" })
    await waitFor(() => expect(settingsReads()).toHaveLength(2))
    await act(async () => {
      await Promise.resolve()
    })
    expect(again.result.current).toEqual({ kind: "omit" })
    expect(questions()).toHaveLength(1)
    again.unmount()

    // Changed while no row watched: the next row asks again.
    values["acme.alpha"] = { project: "OTHER" }
    answerBy({ "acme.alpha": { kind: "keep" } })
    const changed = renderHook(() => useExtensionToolRender(call()))
    await waitFor(() => expect(questions()).toHaveLength(2))
    await waitFor(() => expect(changed.result.current).toBeNull())
  })

  it("keeps a list's hidden calls hidden when it is mounted again", async () => {
    show([extension("acme.alpha", "Alpha", [{ id: "jira", kinds: ["mcp"] }])])
    answerBy({ "acme.alpha": { kind: "omit" } })
    settingsBy({})
    const calls = [call({ toolCallId: "hidden" })]

    const first = renderHook(() => useExtensionOmittedToolCalls(calls))
    await waitFor(() => expect([...first.result.current]).toEqual(["hidden"]))
    first.unmount()

    // Another conversation and back: left out from the first render on.
    const again = renderHook(() => useExtensionOmittedToolCalls(calls))
    expect([...again.result.current]).toEqual(["hidden"])
    await waitFor(() => expect(settingsReads()).toHaveLength(2))
    expect(questions()).toHaveLength(1)
  })

  it("asks again only the rows of the extension whose settings changed", async () => {
    show([
      extension("acme.alpha", "Alpha", [{ id: "jira", kinds: ["mcp"] }]),
      extension("acme.zulu", "Zulu", [{ id: "files", tools: ["Read"] }]),
    ])
    answerBy({
      "acme.alpha": { kind: "omit" },
      "acme.zulu": { kind: "omit" },
    })
    const values: Record<string, Record<string, unknown>> = {
      "acme.alpha": { a: 1 },
      "acme.zulu": { z: 1 },
    }
    settingsBy(values)
    let alphaRenders = 0
    const alpha = renderHook(() => {
      alphaRenders += 1
      return useExtensionToolRender(call())
    })
    const zulu = renderHook(() =>
      useExtensionToolRender(
        call({ toolCallId: "tc-read", name: "Read", kind: "read" })
      )
    )
    await waitFor(() => expect(alpha.result.current).toEqual({ kind: "omit" }))
    await waitFor(() => expect(zulu.result.current).toEqual({ kind: "omit" }))
    await waitFor(() => expect(settingsReads()).toHaveLength(2))
    await waitFor(() =>
      expect(backend.listenerCount(INSTALLS_CHANGED_EVENT)).toBe(1)
    )
    const rendered = alphaRenders

    values["acme.zulu"] = { z: 2 }
    act(() => {
      backend.emit(INSTALLS_CHANGED_EVENT, { instance: "acme.zulu" })
    })
    await waitFor(() => expect(questions()).toHaveLength(3))
    expect(String(questions()[2]!.args.instance)).toBe("acme.zulu")
    // The other extension's row neither re-rendered nor asked again.
    expect(alphaRenders).toBe(rendered)
    expect(alpha.result.current).toEqual({ kind: "omit" })
  })
})

describe("tool render answers: who waits for what", () => {
  it("re-renders a row only for its own answers", async () => {
    show([
      extension("acme.alpha", "Alpha", [
        { id: "jira", tools: ["mcp__jira__*"] },
      ]),
    ])
    const releases = new Map<string, () => void>()
    backend.answer(
      "extensions_contrib_request",
      (args: Record<string, unknown>) =>
        new Promise((resolve) => {
          const input = args.input as { toolCallId: string }
          releases.set(input.toolCallId, () =>
            resolve({ kind: "ok", value: { kind: "omit" } })
          )
        })
    )
    let firstRenders = 0
    const first = renderHook(() => {
      firstRenders += 1
      return useExtensionToolRender(call({ toolCallId: "tc-1" }))
    })
    const second = renderHook(() =>
      useExtensionToolRender(call({ toolCallId: "tc-2" }))
    )
    await waitFor(() => expect(releases.size).toBe(2))
    const rendered = firstRenders

    await act(async () => {
      releases.get("tc-2")?.()
    })
    await waitFor(() => expect(second.result.current).toEqual({ kind: "omit" }))
    expect(firstRenders).toBe(rendered)
    expect(first.result.current).toBeNull()

    await act(async () => {
      releases.get("tc-1")?.()
    })
    await waitFor(() => expect(first.result.current).toEqual({ kind: "omit" }))
  })

  it("lets one extension's questions through while another's are slow", async () => {
    show([
      extension("acme.fast", "Fast", [{ id: "fast", tools: ["fast__*"] }]),
      extension("acme.slow", "Slow", [{ id: "slow", tools: ["slow__*"] }]),
    ])
    backend.answer(
      "extensions_contrib_request",
      (args: Record<string, unknown>) =>
        args.instance === "acme.slow"
          ? new Promise(() => {})
          : { kind: "ok", value: { kind: "omit" } }
    )
    for (let index = 0; index < 5; index += 1) {
      renderHook(() =>
        useExtensionToolRender(
          call({ toolCallId: `slow-${index}`, name: "slow__run" })
        )
      )
    }
    await waitFor(() =>
      expect(
        askedInstances().filter((instance) => instance === "acme.slow")
      ).toHaveLength(2)
    )

    const fast = renderHook(() =>
      useExtensionToolRender(call({ toolCallId: "fast-1", name: "fast__run" }))
    )
    await waitFor(() => expect(fast.result.current).toEqual({ kind: "omit" }))
    // The slow extension still has only its own two questions out.
    expect(
      askedInstances().filter((instance) => instance === "acme.slow")
    ).toHaveLength(2)
  })
})
