import { createRef, useEffect, type ReactNode } from "react"
import type { Editor } from "@tiptap/core"
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const api = vi.hoisted(() => ({
  describeAgentOptions: vi.fn(),
  getDelegationSettings: vi.fn(),
}))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  ...api,
}))
vi.mock("@/components/ui/scroll-area", () => ({
  ScrollArea: ({
    children,
    onViewportRef,
  }: {
    children?: ReactNode
    onViewportRef?: (el: HTMLElement | null) => void
  }) => {
    useEffect(() => {
      onViewportRef?.(document.createElement("div"))
    }, [onViewportRef])
    return <div>{children}</div>
  },
}))

import { __resetAgentOptionsCacheForTests } from "@/components/automations/use-agent-options"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import {
  rememberAgentOptions,
  resetKnownAgentOptionsForTest,
} from "@/lib/known-agent-options"
import type { AgentOptionsSnapshot, SessionConfigOptionInfo } from "@/lib/types"

import { RichComposer, type RichComposerHandle } from "../rich-composer"
import { serializeDocToText } from "../to-prompt-blocks"

const WAIT = { timeout: 5000 }

function select(
  id: string,
  name: string,
  category: string,
  current: string,
  options: { value: string; name: string; levels?: string[] }[]
): SessionConfigOptionInfo {
  return {
    id,
    name,
    category,
    kind: {
      type: "select",
      current_value: current,
      options: options.map(({ levels, ...option }) => ({
        ...option,
        ...(levels ? { reasoning_efforts: { values: levels } } : {}),
      })),
      groups: [],
    },
  }
}

const LEVELS = [
  { value: "low", name: "Low" },
  { value: "medium", name: "Medium" },
  { value: "high", name: "High" },
]
const effort = (current: string, levels = LEVELS) =>
  select("effort", "Effort", "thought_level", current, levels)

/** Its models name their levels, as Codex's do. */
const CODEX: SessionConfigOptionInfo[] = [
  select("mode", "Mode", "mode", "ask", [
    { value: "ask", name: "Ask first" },
    { value: "full", name: "Full access" },
  ]),
  select("model", "Model", "model", "gpt-6.3-astra", [
    {
      value: "gpt-6.3-astra",
      name: "GPT-6.3 Astra",
      levels: ["low", "medium", "high"],
    },
    { value: "gpt-6-mini", name: "GPT-6 Mini", levels: ["low", "medium"] },
  ]),
  effort("medium"),
  select("fast-mode", "Speed", "speed", "off", [
    { value: "off", name: "Standard" },
    { value: "fast", name: "Fast" },
  ]),
]

const answer = (
  config_options: SessionConfigOptionInfo[]
): AgentOptionsSnapshot => ({
  modes: null,
  config_options,
  available_commands: [],
  unapplied_config_ids: [],
})

/** What a new conversation of the agent began with is remembered. */
function remember(agent: string, options: SessionConfigOptionInfo[]) {
  rememberAgentOptions(
    agent,
    agent,
    { modes: [], options },
    {
      folder: null,
      values: {
        mode: null,
        options: Object.fromEntries(
          options.flatMap(({ id, kind }) =>
            kind.type === "select" ? [[id, kind.current_value]] : []
          )
        ),
      },
    }
  )
}

async function compose(text: string, phone = false) {
  const ref = createRef<RichComposerHandle>()
  const composer = <RichComposer ref={ref} />
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {phone ? <MobileUiProvider>{composer}</MobileUiProvider> : composer}
    </NextIntlClientProvider>
  )
  await waitFor(() => expect(ref.current?.getEditor()).not.toBeNull(), WAIT)
  act(() => ref.current!.setText(text))
  await waitFor(
    () =>
      expect(document.querySelector("[data-reference-badge]")).not.toBeNull(),
    WAIT
  )
  const editor = ref.current!.getEditor() as Editor
  return { editor, sent: () => serializeDocToText(editor.state.doc) }
}

const arrows = () => screen.queryAllByRole("button", { name: /^Settings for/ })

async function openPanel(index = 0) {
  fireEvent.click(arrows()[index])
  return screen.findByRole("dialog", undefined, WAIT)
}

/** Picks `value` in the row called `row`, opening its options first. */
async function pickIn(panel: HTMLElement, row: string, value: string) {
  fireEvent.click(
    await within(panel).findByRole(
      "button",
      { name: new RegExp(`^${row}, `) },
      WAIT
    )
  )
  fireEvent.click(await within(panel).findByRole("button", { name: value }))
}

beforeEach(() => {
  cleanup()
  localStorage.clear()
  resetKnownAgentOptionsForTest()
  __resetAgentOptionsCacheForTests()
  api.describeAgentOptions.mockReset()
  api.describeAgentOptions.mockResolvedValue(answer(CODEX))
  api.getDelegationSettings.mockReset()
  api.getDelegationSettings.mockResolvedValue({
    enabled: true,
    depth_limit: 2,
    parallel_limit: 8,
    agent_defaults: {},
  })
})

describe("an agent's options on its mention", () => {
  it("are there at once from what is remembered, as a conversation's are", async () => {
    remember("codex", CODEX)
    await compose("ask [@Codex](codeg://agent/codex) to look")
    const panel = await openPanel()
    expect(
      await within(panel).findByRole("button", { name: /^GPT-6.3 Astra/ }, WAIT)
    ).toHaveAttribute("aria-current", "true")
    for (const name of [
      "Effort, Medium",
      "Speed, Standard",
      // Its parent's, which nobody here can name.
      "Mode, Same as this conversation",
    ]) {
      expect(within(panel).getByRole("button", { name })).toBeInTheDocument()
    }
    expect(api.describeAgentOptions).not.toHaveBeenCalled()
  })

  it("open from anywhere on the mention", async () => {
    remember("codex", CODEX)
    await compose("ask [@Codex](codeg://agent/codex) to look")
    expect(arrows()[0]).toContainElement(
      document.querySelector("[data-reference-badge]") as HTMLElement
    )
  })

  it("go into the link and the name it reads as, and back out", async () => {
    remember("codex", CODEX)
    const { sent } = await compose("ask [@Codex](codeg://agent/codex) to look")
    const panel = await openPanel()
    await pickIn(panel, "Mode", "Full access")
    await pickIn(panel, "Effort", "High")
    expect(sent()).toBe(
      "ask [@Codex · High · Full access]" +
        "(codeg://agent/codex?effort=high&mode=full) to look"
    )
    expect(arrows()[0]).toHaveAccessibleName(
      "Settings for Codex · High · Full access"
    )

    fireEvent.click(
      within(panel).getByRole("button", { name: "Restore defaults" })
    )
    expect(sent()).toBe("ask [@Codex](codeg://agent/codex) to look")
  })

  it("has the modes of an agent that has no other settings", async () => {
    rememberAgentOptions(
      "gemini",
      "gemini",
      {
        modes: [
          { id: "default", name: "Default mode", description: null },
          { id: "yolo", name: "YOLO", description: null },
        ],
        options: [],
      },
      { folder: null, values: { mode: "default", options: {} } }
    )
    const { sent } = await compose("[@Gemini](codeg://agent/gemini)")
    await pickIn(await openPanel(), "Mode", "YOLO")
    expect(sent()).toBe("[@Gemini · YOLO](codeg://agent/gemini?mode=yolo)")
  })

  it("take back a level the next model lacks", async () => {
    remember("codex", CODEX)
    const { sent } = await compose(
      "[@Codex · GPT-6.3 Astra · High]" +
        "(codeg://agent/codex?model=gpt-6.3-astra&effort=high)"
    )
    const panel = await openPanel()
    fireEvent.click(
      await within(panel).findByRole("button", { name: /^GPT-6 Mini/ }, WAIT)
    )
    expect(sent()).toBe(
      "[@Codex · GPT-6 Mini](codeg://agent/codex?model=gpt-6-mini)"
    )
  })

  it("ask an agent whose models don't name their levels", async () => {
    const models = (current: string) =>
      select("model", "Model", "model", current, [
        { value: "x/one", name: "One" },
        { value: "x/two", name: "Two" },
      ])
    remember("open_code", [models("x/one"), effort("medium")])
    api.describeAgentOptions.mockResolvedValue(
      answer([models("x/two"), effort("low", LEVELS.slice(0, 1))])
    )
    const { sent } = await compose(
      "[@OpenCode · High](codeg://agent/open_code?effort=high)"
    )
    const panel = await openPanel()
    fireEvent.click(
      await within(panel).findByRole("button", { name: /^Two/ }, WAIT)
    )
    // Not known yet, and still found out once the panel is closed.
    expect(sent()).toContain("?model=x%2Ftwo&effort=high")
    fireEvent.keyDown(panel, { key: "Escape" })
    await waitFor(
      () =>
        expect(sent()).toBe(
          "[@OpenCode · Two](codeg://agent/open_code?model=x%2Ftwo)"
        ),
      WAIT
    )
    expect(api.describeAgentOptions).toHaveBeenCalledWith(
      "open_code",
      null,
      { model: "x/two" },
      null,
      false
    )
  })

  it.each([
    ["picked just now", "[@OpenCode](codeg://agent/open_code)"],
    [
      "there before",
      "[@OpenCode · Two](codeg://agent/open_code?model=x%2Ftwo)",
    ],
  ])(
    "take back a level picked before the agent has answered for a model %s",
    async (_, text) => {
      const models = (current: string) =>
        select("model", "Model", "model", current, [
          { value: "x/one", name: "One" },
          { value: "x/two", name: "Two" },
        ])
      remember("open_code", [models("x/one"), effort("medium")])
      let tell: (snapshot: AgentOptionsSnapshot) => void = () => {}
      api.describeAgentOptions.mockReturnValue(
        new Promise<AgentOptionsSnapshot>((resolve) => {
          tell = resolve
        })
      )
      const { sent } = await compose(text)
      const panel = await openPanel()
      const two = await within(panel).findByRole(
        "button",
        { name: /^Two/ },
        WAIT
      )
      fireEvent.click(two)
      await pickIn(panel, "Effort", "High")
      expect(sent()).toContain("?model=x%2Ftwo&effort=high")
      fireEvent.keyDown(panel, { key: "Escape" })
      await waitFor(
        () => expect(api.describeAgentOptions).toHaveBeenCalled(),
        WAIT
      )
      await act(async () =>
        tell(answer([models("x/two"), effort("low", LEVELS.slice(0, 1))]))
      )
      await waitFor(
        () =>
          expect(sent()).toBe(
            "[@OpenCode · Two](codeg://agent/open_code?model=x%2Ftwo)"
          ),
        WAIT
      )
    }
  )

  it("ask an agent never seen here, and say so when that fails", async () => {
    api.describeAgentOptions.mockRejectedValueOnce(new Error("no such program"))
    await compose("[@Codex](codeg://agent/codex)")
    const panel = await openPanel()
    expect(
      await within(panel).findByText(/no such program/, undefined, WAIT)
    ).toBeInTheDocument()
    fireEvent.click(within(panel).getByRole("button", { name: "Retry" }))
    expect(
      await within(panel).findByRole("button", { name: /^GPT-6.3 Astra/ }, WAIT)
    ).toBeInTheDocument()
  })

  it("name the default the settings give it", async () => {
    remember("codex", CODEX)
    api.getDelegationSettings.mockResolvedValue({
      enabled: true,
      depth_limit: 2,
      parallel_limit: 8,
      agent_defaults: { codex: { config_values: { effort: "high" } } },
    })
    await compose("[@Codex](codeg://agent/codex)")
    const panel = await openPanel()
    expect(
      await within(panel).findByRole("button", { name: "Effort, High" }, WAIT)
    ).toBeInTheDocument()
  })

  it("are each mention's own", async () => {
    remember("codex", CODEX)
    const { sent } = await compose(
      "[@Codex · Low](codeg://agent/codex?effort=low) and " +
        "[@Codex](codeg://agent/codex)"
    )
    const panel = await openPanel(1)
    await pickIn(panel, "Effort", "High")
    expect(sent()).toBe(
      "[@Codex · Low](codeg://agent/codex?effort=low) and " +
        "[@Codex · High](codeg://agent/codex?effort=high)"
    )
  })

  it("open from the keyboard, right after the mention", async () => {
    remember("codex", CODEX)
    const { editor } = await compose("[@Codex](codeg://agent/codex) ")
    act(() => {
      editor.commands.setTextSelection(editor.state.doc.content.size - 1)
      editor.view.dom.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "ArrowDown",
          altKey: true,
          bubbles: true,
          cancelable: true,
        })
      )
    })
    expect(
      await screen.findByRole("dialog", { name: "Codex" }, WAIT)
    ).toBeInTheDocument()
  })

  it("come up from the bottom on the phone", async () => {
    remember("codex", CODEX)
    const { sent } = await compose("[@Codex](codeg://agent/codex)", true)
    const sheet = await openPanel()
    expect(sheet).toHaveAttribute("data-slot", "drawer-popup")
    await pickIn(sheet, "Effort", "High")
    expect(sent()).toBe("[@Codex · High](codeg://agent/codex?effort=high)")
  })

  it("are not offered for an assistant", async () => {
    await compose("[@Reviewer](codeg://bot/reviewer-1)")
    expect(arrows()).toHaveLength(0)
  })
})
