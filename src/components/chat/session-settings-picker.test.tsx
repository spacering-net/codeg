import {
  createRef,
  forwardRef,
  useEffect,
  useImperativeHandle,
  type ComponentProps,
  type ReactNode,
  type Ref,
} from "react"
import {
  act,
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { createTranslator, NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

// A long list renders `ModelOptionList`, which needs the same three stand-ins
// as its own suite: the zoom level (it sizes in rem, and throws outside an
// AppearanceProvider), a Virtualizer that renders every row (virtua renders
// none without layout), and a ScrollArea that reports its viewport. The
// ScrollArea stand-in keeps a marked box, so a test can see what scrolls in it.
vi.mock("@/hooks/use-appearance", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/hooks/use-appearance")>()),
  useZoomLevel: () => ({ zoomLevel: 100, setZoomLevel: () => {} }),
}))

vi.mock("virtua", () => ({
  Virtualizer: forwardRef(function VirtualizerMock(
    props: { children?: ReactNode },
    ref: Ref<{ scrollToIndex: (i: number) => void }>
  ) {
    useImperativeHandle(ref, () => ({ scrollToIndex: vi.fn() }))
    return <>{props.children}</>
  }),
}))

vi.mock("@/components/ui/scroll-area", () => ({
  ScrollArea: ({
    children,
    className,
    onViewportRef,
  }: {
    children?: ReactNode
    className?: string
    onViewportRef?: (el: HTMLElement | null) => void
  }) => {
    useEffect(() => {
      onViewportRef?.(document.createElement("div"))
    }, [onViewportRef])
    return (
      <div data-slot="scroll-area" className={className}>
        {children}
      </div>
    )
  },
}))

const registry = vi.hoisted(() => ({ agents: [] as unknown[] }))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({ agents: registry.agents, fresh: true }),
}))
const found = vi.hoisted(() => ({ snapshots: [] as ReadinessSnapshot[] }))
vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: async () => found.snapshots,
  subscribeAgentReadiness: () => () => {},
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  onTransportReconnect: () => null,
}))

import { notInstalled } from "@/components/agents/readiness-row/test-fixtures"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import { resetAgentAvailability } from "@/hooks/use-agent-availability"
import enMessages from "@/i18n/messages/en.json"
import { trustRequestFixture } from "./__fixtures__/agent-contract"
import { SessionSettingsPicker } from "./session-settings-picker"
import type {
  AgentSwitchView,
  ComposerAgentPicker,
} from "./settings-agent-rail"
import type { ReadinessSnapshot } from "@/lib/agent-contract"
import {
  localizeConfigOptions,
  type AgentVocabularyTranslator,
} from "@/lib/agent-label-vocabulary"
import {
  buildSessionSettings,
  type ComposerConfigOption,
} from "@/lib/session-settings"
import type {
  SessionConfigOptionInfo,
  SessionConfigSelectOptionInfo,
  SessionModeInfo,
} from "@/lib/types"
import { decorPartOf } from "@/lib/theme-decor/test-parts"

const MSGS = enMessages.Folder.chat.messageInput

beforeEach(() => {
  found.snapshots = []
  resetAgentAvailability()
})
afterEach(() => cleanup())

function select(
  id: string,
  name: string,
  category: string | null,
  current: string,
  options: (string | SessionConfigSelectOptionInfo)[],
  extra: Partial<SessionConfigOptionInfo> = {}
): SessionConfigOptionInfo {
  return {
    id,
    name,
    description: null,
    category,
    kind: {
      type: "select",
      current_value: current,
      options: options.map((o) =>
        typeof o === "string" ? { value: o, name: o, description: null } : o
      ),
      groups: [],
    },
    ...extra,
  }
}

// claude-agent-acp 0.88's four settings.
const CLAUDE: SessionConfigOptionInfo[] = [
  select("mode", "Mode", "mode", "default", [
    { value: "default", name: "Manual", description: "Always ask first" },
    { value: "acceptEdits", name: "Accept edits", description: null },
    { value: "plan", name: "Plan", description: "Plan first" },
  ]),
  select(
    "model",
    "Model",
    "model",
    "opus",
    [
      { value: "opus", name: "Opus 5.5", description: "Best for everyday" },
      { value: "sonnet", name: "Sonnet 5.5", description: null },
    ],
    { recommended_value: "sonnet" }
  ),
  select(
    "effort",
    "Effort",
    "thought_level",
    "high",
    [
      { value: "low", name: "Low", description: null },
      { value: "medium", name: "Medium", description: null },
      { value: "high", name: "High", description: null },
    ],
    { recommended_value: "medium" }
  ),
  select(
    "fast",
    "Fast mode",
    "model_config",
    "off",
    [
      { value: "on", name: "On", description: null },
      { value: "off", name: "Off", description: null },
    ],
    { description: "Faster responses on supported models" }
  ),
]

function renderPicker({
  configOptions = CLAUDE,
  modes = [],
  currentModeId = null,
  loadingLabel = null,
  brief = false,
}: {
  configOptions?: ComposerConfigOption[]
  modes?: SessionModeInfo[]
  currentModeId?: string | null
  loadingLabel?: string | null
  brief?: boolean
} = {}) {
  const onChange = vi.fn()
  const tree = (options: ComposerConfigOption[]) => (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SessionSettingsPicker
        agentType="claude_code"
        settings={buildSessionSettings({
          configOptions: options,
          modes,
          currentModeId,
          modeTitle: MSGS.modeLabel,
        })}
        loadingLabel={loadingLabel}
        onChange={onChange}
        brief={brief}
      />
    </NextIntlClientProvider>
  )
  const view = render(tree(configOptions))
  // A live update from the agent: same picker, new options.
  const update = (options: ComposerConfigOption[]) =>
    view.rerender(tree(options))
  return { onChange, view, update }
}

function trigger() {
  return screen.getByRole("button", { name: new RegExp(MSGS.agentSettings) })
}

// The chip's merged label (the agent icon carries an SVG <title> of its own).
function summary() {
  return trigger().querySelector('[data-slot="settings-summary"]')?.textContent
}

async function openPopover(user: ReturnType<typeof userEvent.setup>) {
  await user.click(trigger())
  return screen.findByRole("dialog", { name: MSGS.agentSettings })
}

// A pick-one setting other than the model: a row of its title and its value.
function row(popover: HTMLElement, title: string) {
  return within(popover).getByRole("button", {
    name: new RegExp(`^${title}, `),
  })
}

// Opens a row's options beside the panel.
async function expand(
  user: ReturnType<typeof userEvent.setup>,
  popover: HTMLElement,
  title: string
) {
  await user.click(row(popover, title))
}

describe("SessionSettingsPicker — the chip", () => {
  it("joins the values with / — model, effort, then mode", () => {
    renderPicker({
      configOptions: CLAUDE.map((option) =>
        option.id === "mode"
          ? { ...option, kind: { ...option.kind, current_value: "plan" } }
          : option
      ) as SessionConfigOptionInfo[],
    })
    expect(summary()).toBe("Opus 5.5/High/Plan")
  })

  it("reads the model, the effort and the mode only when brief, and still speaks every one", () => {
    const picked: Record<string, string> = { mode: "plan", fast: "on" }
    renderPicker({
      brief: true,
      configOptions: CLAUDE.map((option) => {
        const current = picked[option.id]
        return current
          ? { ...option, kind: { ...option.kind, current_value: current } }
          : option
      }) as SessionConfigOptionInfo[],
    })
    expect(summary()).toBe("Opus 5.5/High/Plan")
    expect(trigger().getAttribute("aria-label")).toContain("Fast mode")
  })

  describe("brief, beside the text (`textRef`)", () => {
    afterEach(() => {
      vi.restoreAllMocks()
      vi.unstubAllGlobals()
    })

    // A value is 7px a letter, the separator 10px, the chip's own icon and
    // padding 60px; the text and the chip share `line` px, 150 of them the
    // chip's. "Opus 5.5 / High / Plan": 60 + 56 + 28 + 28 + 20 = 192.
    function renderBeside(line: number) {
      vi.stubGlobal(
        "ResizeObserver",
        class {
          observe() {}
          unobserve() {}
          disconnect() {}
        }
      )
      const width = function (this: Element) {
        if (this.hasAttribute("data-measure-part"))
          return (this.textContent ?? "").length * 7
        if (this.hasAttribute("data-measure-separator")) return 10
        if (this.getAttribute("data-slot") === "settings-slot") return 150
        if (this.getAttribute("data-testid") === "text") return line - 150
        return this.tagName === "BUTTON" ? 60 : 0
      }
      vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockImplementation(
        width
      )
      vi.spyOn(Element.prototype, "clientWidth", "get").mockImplementation(
        width
      )
      const textRef = createRef<HTMLDivElement>()
      render(
        <NextIntlClientProvider locale="en" messages={enMessages}>
          <div ref={textRef} data-testid="text" />
          <SessionSettingsPicker
            agentType="claude_code"
            settings={buildSessionSettings({
              configOptions: CLAUDE.map((option) =>
                option.id === "mode"
                  ? {
                      ...option,
                      kind: { ...option.kind, current_value: "plan" },
                    }
                  : option
              ) as SessionConfigOptionInfo[],
              modes: [],
              currentModeId: null,
              modeTitle: MSGS.modeLabel,
            })}
            loadingLabel={null}
            onChange={vi.fn()}
            fit
            brief
            textRef={textRef}
          />
        </NextIntlClientProvider>
      )
      return document.querySelector<HTMLElement>('[data-slot="settings-slot"]')!
    }

    it("shows the values that leave the text 4.75rem, the mode dropped first", () => {
      // 192 for the chip and 76 for the text.
      renderBeside(268)
      expect(summary()).toBe("Opus 5.5/High/Plan")
      cleanup()
      renderBeside(267)
      expect(summary()).toBe("Opus 5.5/High")
      cleanup()
      // 60 + 56 + 10 + 28 = 154, and 76.
      renderBeside(230)
      expect(summary()).toBe("Opus 5.5/High")
      cleanup()
      renderBeside(229)
      expect(summary()).toBe("Opus 5.5")
    })

    it("cuts the model short rather than the text's room", () => {
      // 116 for the chip, 190 - 76 = 114 to be had.
      expect(renderBeside(190).style.maxWidth).toBe("114px")
      expect(summary()).toBe("Opus 5.5")
    })

    it("leaves the text more at a larger zoom", () => {
      document.documentElement.style.fontSize = "24px"
      try {
        renderBeside(268)
        expect(summary()).toBe("Opus 5.5/High")
      } finally {
        document.documentElement.style.fontSize = ""
      }
    })
  })

  it("leaves a default value and a switch that is off out of the label", () => {
    renderPicker()
    // Mode is `default` (Manual) and Fast mode is off: no segment, and no
    // dangling separator for either.
    expect(summary()).toBe("Opus 5.5/High")
  })

  it("speaks every setting, the left-out ones included", () => {
    renderPicker()
    expect(trigger()).toHaveAccessibleName(
      `${MSGS.agentSettings}: Model Opus 5.5, Effort High, Mode Manual, Fast mode ${MSGS.toggleOff}`
    )
  })

  it("names a switch in the label while it is on", () => {
    renderPicker({
      configOptions: [
        ...CLAUDE.slice(0, 3),
        select("fast", "Fast mode", "model_config", "on", ["on", "off"]),
      ],
    })
    expect(summary()).toBe("Opus 5.5/High/Fast mode")
  })

  it("holds a placeholder while the settings are on their way", () => {
    renderPicker({ configOptions: [], loadingLabel: MSGS.loadingSettings })
    expect(
      screen.getByRole("status", { name: MSGS.loadingSettings })
    ).toBeInTheDocument()
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("renders nothing when there is nothing to show or wait for", () => {
    const { view } = renderPicker({ configOptions: [] })
    expect(view.container).toBeEmptyDOMElement()
  })

  it("hints what the chip is in its title, not what it holds", () => {
    renderPicker()
    expect(trigger()).toHaveAttribute("title", MSGS.agentSettings)
  })

  it("sets the values beside the model's a shade lighter", () => {
    renderPicker()
    const value = (text: string) => within(trigger()).getByText(text)
    expect(value("High")).toHaveClass("opacity-75")
    expect(value("Opus 5.5")).not.toHaveClass("opacity-75")
  })
})

describe("SessionSettingsPicker — the popover", () => {
  it("opens with focus on the panel itself, not on a control", async () => {
    // A search box first in line would raise the on-screen keyboard on touch.
    const user = userEvent.setup()
    renderPicker({
      configOptions: [
        select(
          "model",
          "Model",
          "model",
          "m0",
          Array.from({ length: 30 }, (_, i) => `m${i}`)
        ),
      ],
    })
    const popover = await openPopover(user)
    expect(popover).toHaveFocus()
  })

  it("applies a model pick at once and stays open for the next one", async () => {
    const user = userEvent.setup()
    const { onChange } = renderPicker()
    const popover = await openPopover(user)

    await user.click(within(popover).getByRole("button", { name: /Sonnet/ }))
    expect(onChange).toHaveBeenCalledWith(
      { type: "config", configId: "model" },
      "sonnet"
    )
    // Still open: the next setting can be changed in the same visit.
    await expand(user, popover, "Effort")
    await user.click(within(popover).getByRole("button", { name: "Low" }))
    expect(onChange).toHaveBeenLastCalledWith(
      { type: "config", configId: "effort" },
      "low"
    )
    expect(
      screen.getByRole("dialog", { name: MSGS.agentSettings })
    ).toBeInTheDocument()
  })

  it("marks the current model and badges the recommended one apart from it", async () => {
    const user = userEvent.setup()
    renderPicker()
    const popover = await openPopover(user)
    const opus = within(popover).getByRole("button", { name: /Opus 5\.5/ })
    const sonnet = within(popover).getByRole("button", { name: /Sonnet 5\.5/ })
    expect(opus).toHaveAttribute("aria-current", "true")
    expect(opus).not.toHaveTextContent(MSGS.recommendedBadge)
    expect(sonnet).not.toHaveAttribute("aria-current")
    expect(sonnet).toHaveTextContent(MSGS.recommendedBadge)
  })

  it("sets each model's effort range on its row when the models differ", async () => {
    const user = userEvent.setup()
    const model = (
      value: string,
      name: string,
      values: string[]
    ): SessionConfigSelectOptionInfo => ({
      value,
      name,
      description: null,
      reasoning_efforts: { values, recommended: null },
    })
    const effortOption = CLAUDE[2]!
    const shortList = [
      select("model", "Model", "model", "opus", [
        model("opus", "Opus 5.5", ["low", "medium", "high"]),
        model("sonnet", "Sonnet 5.5", ["low", "medium"]),
      ]),
      effortOption,
    ]
    renderPicker({ configOptions: shortList })
    let popover = await openPopover(user)
    const opus = within(popover).getByRole("button", { name: /Opus 5\.5/ })
    expect(within(opus).getByText("Low–High")).toHaveAttribute(
      "title",
      MSGS.effortRange.replace("{range}", "Low–High")
    )
    expect(
      within(popover).getByRole("button", { name: /Sonnet 5\.5/ })
    ).toHaveTextContent("Low–Medium")
    cleanup()

    // The searchable list (past eight models) sets it the same way.
    const many = Array.from({ length: 9 }, (_, i) =>
      model(`m${i}`, `Model ${i}`, i === 0 ? ["low", "ultra"] : ["low", "high"])
    )
    renderPicker({
      configOptions: [
        select("model", "Model", "model", "m1", many),
        effortOption,
      ],
    })
    popover = await openPopover(user)
    expect(
      within(popover).getByRole("option", { name: /Model 0/ })
    ).toHaveTextContent("Low–Ultra")
    expect(
      within(popover).getByRole("option", { name: /Model 1/ })
    ).toHaveTextContent("Low–High")
  })

  it("sets no effort range when every model would show the same one", async () => {
    const user = userEvent.setup()
    const same = { values: ["low", "high"], recommended: "low" }
    renderPicker({
      configOptions: [
        select("model", "Model", "model", "opus", [
          { value: "opus", name: "Opus 5.5", reasoning_efforts: same },
          { value: "sonnet", name: "Sonnet 5.5", reasoning_efforts: same },
        ]),
        CLAUDE[2]!,
      ],
    })
    const popover = await openPopover(user)
    expect(within(popover).queryByText("Low–High")).toBeNull()
  })

  it("scrolls the panel and a short list in the app's scrollbar, not the native one", async () => {
    const user = userEvent.setup()
    renderPicker()
    const popover = await openPopover(user)
    // The plain model list scrolls in a ScrollArea of its own, inside the
    // panel's.
    const list = within(popover)
      .getByRole("group", { name: "Model" })
      .closest('[data-slot="scroll-area"]')
    expect(list).not.toBeNull()
    expect(
      list?.parentElement?.closest('[data-slot="scroll-area"]')
    ).not.toBeNull()
    // Nothing in the popover scrolls with a native scrollbar.
    for (const element of [popover, ...popover.querySelectorAll("*")]) {
      expect(element.getAttribute("class") ?? "").not.toMatch(
        /overflow-(y-)?(auto|scroll)/
      )
    }
  })

  it("does not re-send the value that is already selected", async () => {
    const user = userEvent.setup()
    const { onChange } = renderPicker()
    const popover = await openPopover(user)
    await user.click(within(popover).getByRole("button", { name: /Opus 5\.5/ }))
    await expand(user, popover, "Effort")
    await user.click(within(popover).getByRole("button", { name: "High" }))
    expect(onChange).not.toHaveBeenCalled()
  })

  it("shows a pick-one setting as its title and value, its options beside the panel", async () => {
    const user = userEvent.setup()
    const { onChange } = renderPicker()
    const popover = await openPopover(user)
    // The model's list is open as it is; the others are rows, closed.
    expect(
      within(popover).getByRole("group", { name: "Model" })
    ).toBeInTheDocument()
    expect(row(popover, "Effort")).toHaveAccessibleName("Effort, High")
    expect(row(popover, "Mode")).toHaveAccessibleName("Mode, Manual")
    expect(row(popover, "Effort")).toHaveAttribute("aria-expanded", "false")
    expect(within(popover).queryByRole("group", { name: "Effort" })).toBeNull()

    await expand(user, popover, "Effort")
    expect(row(popover, "Effort")).toHaveAttribute("aria-expanded", "true")
    const effort = within(popover).getByRole("group", { name: "Effort" })
    const high = within(effort).getByRole("button", { name: "High" })
    expect(high).toHaveAttribute("aria-current", "true")
    // Focus goes to the current option.
    expect(high).toHaveFocus()
    expect(
      within(effort).getByRole("button", { name: /Medium/ })
    ).toHaveTextContent(MSGS.recommendedBadge)

    // One open at a time: the mode's replace the effort's.
    await expand(user, popover, "Mode")
    expect(within(popover).queryByRole("group", { name: "Effort" })).toBeNull()
    const mode = within(popover).getByRole("group", { name: "Mode" })
    expect(mode).toHaveTextContent("Always ask first")

    // A pick applies, closes the options and hands focus back to the row.
    await user.click(within(mode).getByRole("button", { name: /^Plan/ }))
    expect(onChange).toHaveBeenCalledWith(
      { type: "config", configId: "mode" },
      "plan"
    )
    expect(within(popover).queryByRole("group", { name: "Mode" })).toBeNull()
    expect(row(popover, "Mode")).toHaveFocus()
  })

  it("closes a row's options on Escape, not the panel", async () => {
    const user = userEvent.setup()
    renderPicker()
    const popover = await openPopover(user)
    await expand(user, popover, "Effort")
    await user.keyboard("{Escape}")
    expect(within(popover).queryByRole("group", { name: "Effort" })).toBeNull()
    expect(row(popover, "Effort")).toHaveFocus()
    expect(
      screen.getByRole("dialog", { name: MSGS.agentSettings })
    ).toBeInTheDocument()
    // A second Escape closes the panel.
    await user.keyboard("{Escape}")
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("opens a row's options out of the panel, closing them on a press elsewhere in it", async () => {
    const user = userEvent.setup()
    renderPicker()
    const popover = await openPopover(user)
    await expand(user, popover, "Effort")
    const flyout = popover.querySelector('[data-slot="settings-options"]')
    expect(decorPartOf(flyout!, "menu")).toBe(flyout)
    // The chosen option is lit as the row of any menu is.
    const chosen = flyout!.querySelectorAll('[aria-current="true"]')
    expect(chosen).toHaveLength(1)
    expect(decorPartOf(chosen[0], "menuItem", "active")).toBe(chosen[0])
    // Beside the settings, not among them: the rows' list does not hold it.
    expect(row(popover, "Effort").parentElement?.contains(flyout!)).toBe(false)
    // The arrow points along the way it opens.
    expect(row(popover, "Effort").querySelector("svg")).toHaveClass(
      "lucide-chevron-right"
    )
    await user.click(within(popover).getByRole("switch", { name: "Fast mode" }))
    expect(popover.querySelector('[data-slot="settings-options"]')).toBeNull()
  })

  // Placed on arrival, in one pass: outside StrictMode its layout effect runs
  // once, in a commit where Radix has the content's ref detached.
  it("shows a row's options as soon as they open", async () => {
    const user = userEvent.setup()
    renderPicker()
    const popover = await openPopover(user)
    for (const title of ["Effort", "Mode"]) {
      await expand(user, popover, title)
      const flyout = popover.querySelector<HTMLElement>(
        '[data-slot="settings-options"]'
      )
      expect(flyout).not.toHaveClass("invisible")
      expect(flyout?.style.top).not.toBe("")
    }
  })

  it("opens a row's options with the arrow it points along", async () => {
    const user = userEvent.setup()
    renderPicker()
    const popover = await openPopover(user)
    row(popover, "Effort").focus()
    await user.keyboard("{ArrowRight}")
    expect(
      within(within(popover).getByRole("group", { name: "Effort" })).getByRole(
        "button",
        { name: "High" }
      )
    ).toHaveFocus()
  })

  it("closes a row's options from the row, and opens closed again", async () => {
    const user = userEvent.setup()
    renderPicker()
    let popover = await openPopover(user)
    await expand(user, popover, "Effort")
    await user.click(row(popover, "Effort"))
    expect(within(popover).queryByRole("group", { name: "Effort" })).toBeNull()

    await expand(user, popover, "Effort")
    await user.keyboard("{Escape}")
    await user.keyboard("{Escape}")
    popover = await openPopover(user)
    expect(row(popover, "Effort")).toHaveAttribute("aria-expanded", "false")
  })

  it("flips an on/off select as a switch, sending the agent's own values", async () => {
    const user = userEvent.setup()
    const { onChange } = renderPicker()
    const popover = await openPopover(user)
    const fast = within(popover).getByRole("switch", { name: "Fast mode" })
    expect(fast).toHaveAttribute("aria-checked", "false")
    expect(fast).toHaveAccessibleDescription(
      "Faster responses on supported models"
    )
    await user.click(fast)
    expect(onChange).toHaveBeenCalledWith(
      { type: "config", configId: "fast" },
      "on"
    )
  })

  it("flips a boolean option from anywhere on its row", async () => {
    const user = userEvent.setup()
    const { onChange } = renderPicker({
      configOptions: [
        {
          id: "auto_approve",
          name: "Auto-approve tools",
          description: "Approve every tool call",
          category: null,
          kind: { type: "boolean", current_value: true },
        },
      ],
    })
    const popover = await openPopover(user)
    await user.click(within(popover).getByText("Approve every tool call"))
    expect(onChange).toHaveBeenCalledWith(
      { type: "config", configId: "auto_approve" },
      "false"
    )
  })

  it("groups a provider-prefixed model list and commits the full value", async () => {
    const user = userEvent.setup()
    const { onChange } = renderPicker({
      configOptions: [
        select("model", "Model", null, "anthropic/claude-opus", [
          "anthropic/claude-opus",
          "openai/gpt-4o",
        ]),
      ],
    })
    expect(trigger()).toHaveTextContent("claude-opus")
    expect(trigger()).not.toHaveTextContent("anthropic/")
    const popover = await openPopover(user)
    expect(within(popover).getByText("anthropic")).toBeInTheDocument()
    expect(within(popover).getByText("openai")).toBeInTheDocument()
    await user.click(within(popover).getByRole("button", { name: /gpt-4o/ }))
    expect(onChange).toHaveBeenCalledWith(
      { type: "config", configId: "model" },
      "openai/gpt-4o"
    )
  })

  it("searches a long list", async () => {
    const user = userEvent.setup()
    const options = Array.from(
      { length: 30 },
      (_, i) => `openrouter/model-${i}`
    )
    const { onChange } = renderPicker({
      configOptions: [select("model", "Model", "model", options[0], options)],
    })
    const popover = await openPopover(user)
    const search = within(popover).getByRole("combobox", {
      name: MSGS.searchModelAria,
    })
    await user.type(search, "model-17")
    await user.click(within(popover).getByRole("option", { name: /model-17/ }))
    expect(onChange).toHaveBeenCalledWith(
      { type: "config", configId: "model" },
      "openrouter/model-17"
    )
  })

  it("searches a long non-model list as options, not models", async () => {
    const user = userEvent.setup()
    const agents = Array.from({ length: 9 }, (_, i) => `agent-${i}`)
    renderPicker({
      configOptions: [select("mode", "Agent", "mode", agents[0], agents)],
    })
    const popover = await openPopover(user)
    await expand(user, popover, "Agent")
    const search = within(popover).getByRole("combobox", {
      name: MSGS.searchOptionsAria,
    })
    expect(search).toHaveAttribute("placeholder", MSGS.searchOptions)
    // Opened with a click: the search box waits, so a touch keyboard stays
    // down.
    expect(search).not.toHaveFocus()
  })

  it("goes on into a row's search box when opened from the keyboard", async () => {
    const user = userEvent.setup()
    const agents = Array.from({ length: 9 }, (_, i) => `agent-${i}`)
    renderPicker({
      configOptions: [select("mode", "Agent", "mode", agents[0], agents)],
    })
    const popover = await openPopover(user)
    row(popover, "Agent").focus()
    await user.keyboard("{Enter}")
    expect(
      within(popover).getByRole("combobox", { name: MSGS.searchOptionsAria })
    ).toHaveFocus()
  })

  it("sends a legacy mode pick to the mode, not a config option", async () => {
    const user = userEvent.setup()
    const { onChange } = renderPicker({
      configOptions: [],
      modes: [
        { id: "default", name: "Default", description: "Prompts for approval" },
        { id: "yolo", name: "YOLO", description: null },
      ],
      currentModeId: "default",
    })
    // Its only value is `default`, so the label falls back to showing it.
    expect(trigger()).toHaveTextContent("Default")
    const popover = await openPopover(user)
    await expand(user, popover, MSGS.modeLabel)
    await user.click(within(popover).getByRole("button", { name: "YOLO" }))
    expect(onChange).toHaveBeenCalledWith({ type: "mode" }, "yolo")
  })

  it("moves through a group with the arrows without committing", async () => {
    const user = userEvent.setup()
    const { onChange } = renderPicker()
    const popover = await openPopover(user)
    await expand(user, popover, "Effort")
    const effort = within(popover).getByRole("group", { name: "Effort" })
    const high = within(effort).getByRole("button", { name: "High" })
    // One tab stop per group: the current value.
    expect(
      within(effort)
        .getAllByRole("button")
        .map((button) => button.tabIndex)
    ).toEqual([-1, -1, 0])
    high.focus()
    await user.keyboard("{ArrowLeft}")
    const medium = within(effort).getByRole("button", { name: /^Medium/ })
    expect(medium).toHaveFocus()
    expect(onChange).not.toHaveBeenCalled()
    await user.keyboard("{Enter}")
    expect(onChange).toHaveBeenCalledWith(
      { type: "config", configId: "effort" },
      "medium"
    )
  })

  it("picks a short-list option with Enter", async () => {
    const user = userEvent.setup()
    const { onChange } = renderPicker()
    const popover = await openPopover(user)
    within(popover)
      .getByRole("button", { name: /Sonnet 5\.5/ })
      .focus()
    await user.keyboard("{Enter}")
    expect(onChange).toHaveBeenCalledWith(
      { type: "config", configId: "model" },
      "sonnet"
    )
  })

  it("marks no recommendation when the agent names none, or one it does not offer", async () => {
    const user = userEvent.setup()
    renderPicker({
      configOptions: CLAUDE.map((option) =>
        option.id === "model"
          ? { ...option, recommended_value: "retired" }
          : option.id === "effort"
            ? { ...option, recommended_value: null }
            : option
      ),
    })
    const popover = await openPopover(user)
    expect(popover).not.toHaveTextContent(MSGS.recommendedBadge)
    await expand(user, popover, "Effort")
    expect(popover).not.toHaveTextContent(MSGS.recommendedBadge)
  })

  it("headers a provider group by its display name and floats unprefixed models", async () => {
    // OpenCode: values `opencode/…`, names `OpenCode Zen/…`, plus a model with
    // no provider prefix at all.
    const user = userEvent.setup()
    renderPicker({
      configOptions: [
        select("model", "Model", "model", "opencode/big-pickle", [
          {
            value: "opencode/big-pickle",
            name: "OpenCode Zen/Big Pickle",
            description: null,
          },
          {
            value: "opencode/space-bunny",
            name: "OpenCode Zen/Space Bunny",
            description: null,
          },
          // Last in the agent's list — it still leads, under no header.
          { value: "solo", name: "Solo Model", description: null },
        ]),
      ],
    })
    // The provider is implied by the group, so the chip names the model only.
    expect(summary()).toBe("Big Pickle")
    const popover = await openPopover(user)
    const list = within(popover).getByRole("group", { name: "Model" })
    // The human name heads the group; the value prefix never shows.
    expect(within(list).getByText("OpenCode Zen")).toBeInTheDocument()
    expect(within(list).queryByText("opencode")).toBeNull()
    expect(
      within(list).getByRole("button", { name: /^Space Bunny/ })
    ).toBeInTheDocument()
    // The unprefixed model leads, under no header.
    expect(list.firstElementChild).toHaveAccessibleName(/^Solo Model/)
  })

  it("keeps the tab stop on the focused option when the options reorder", async () => {
    const user = userEvent.setup()
    const effort = (order: string[]) =>
      select(
        "effort",
        "Effort",
        "thought_level",
        "high",
        order.map((value) => ({
          value,
          name: value[0].toUpperCase() + value.slice(1),
          description: null,
        }))
      )
    const { update } = renderPicker({
      configOptions: [effort(["low", "medium", "high"])],
    })
    const popover = await openPopover(user)
    await expand(user, popover, "Effort")
    within(popover).getByRole("button", { name: "High" }).focus()
    await user.keyboard("{ArrowLeft}")
    const medium = within(popover).getByRole("button", { name: "Medium" })
    expect(medium).toHaveFocus()
    // The agent re-sends the same levels in another order.
    update([effort(["medium", "low", "high"])])
    const group = within(
      screen.getByRole("dialog", { name: MSGS.agentSettings })
    ).getByRole("group", { name: "Effort" })
    expect(
      within(group)
        .getAllByRole("button")
        .map((button) => [button.textContent, button.tabIndex])
    ).toEqual([
      ["Medium", 0],
      ["Low", -1],
      ["High", -1],
    ])
    // Focus itself stayed on the same option through the update.
    expect(within(group).getByRole("button", { name: "Medium" })).toHaveFocus()
  })

  it("names a localised option under its translated title", () => {
    // deepseek-acp names its model picker in Chinese; the composer translates
    // the option's title but keeps the model's own name.
    const vocabularyT = createTranslator({
      locale: "en",
      messages: enMessages,
      namespace: "AgentVocabulary",
    }) as AgentVocabularyTranslator
    const configOptions = localizeConfigOptions(
      "deepseek",
      [
        select("model", "模型", "model", "deepseek-flash", [
          {
            value: "deepseek-flash",
            name: "DeepSeek Flash",
            description: null,
          },
          {
            value: "deepseek-v4-pro",
            name: "DeepSeek V4 Pro",
            description: null,
          },
        ]),
      ],
      vocabularyT
    )
    renderPicker({ configOptions })
    expect(trigger()).toHaveAccessibleName(
      `${MSGS.agentSettings}: Model DeepSeek Flash`
    )
  })
})

describe("SessionSettingsPicker — the agents", () => {
  const agent = (
    agent_type: string,
    { enabled = true, available = true } = {}
  ) => ({ agent_type, enabled, available, installed_version: null })

  function renderWithAgents(
    initial: Partial<ComponentProps<typeof SessionSettingsPicker>> = {},
    picker: Partial<ComposerAgentPicker> = {}
  ) {
    registry.agents = [
      agent("codex"),
      agent("claude_code"),
      agent("gemini", { enabled: false }),
      agent("cursor"),
      agent("grok", { available: false }),
    ]
    const onSelect = vi.fn()
    const tree = (
      props: typeof initial,
      agentPicker: Partial<ComposerAgentPicker>
    ) => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <SessionSettingsPicker
          agentType="claude_code"
          settings={buildSessionSettings({
            configOptions: CLAUDE,
            modes: [],
            currentModeId: null,
            modeTitle: MSGS.modeLabel,
          })}
          loadingLabel={null}
          onChange={vi.fn()}
          agentPicker={{
            onSelect,
            locked: false,
            error: null,
            noneEnabled: false,
            ...agentPicker,
          }}
          {...props}
        />
      </NextIntlClientProvider>
    )
    const view = render(tree(initial, picker))
    return {
      onSelect,
      update: (
        props: typeof initial,
        agentPicker: Partial<ComposerAgentPicker> = {}
      ) => view.rerender(tree(props, agentPicker)),
    }
  }

  const agents = (popover: HTMLElement) =>
    within(within(popover).getByRole("group", { name: MSGS.agentList }))
      .getAllByRole("button")
      .map((button) => button as HTMLButtonElement)

  it("lists the enabled agents in the user's order, the current one marked", async () => {
    const user = userEvent.setup()
    found.snapshots = [notInstalled("cursor")]
    renderWithAgents()
    const list = agents(await openPopover(user))
    await act(async () => {})
    expect(list.map((button) => button.dataset.agentType)).toEqual([
      "codex",
      "claude_code",
      "cursor",
      "grok",
    ])
    expect(
      list
        .filter((button) => button.getAttribute("aria-pressed") === "true")
        .map((button) => button.dataset.agentType)
    ).toEqual(["claude_code"])
    // Not offered on this platform: shown, not pickable. Not installed: a
    // pick, which is how its error is reached.
    expect(list.map((button) => button.disabled)).toEqual([
      false,
      false,
      false,
      true,
    ])
    const hint = enMessages.Folder.chat.agentSelector.notInstalled
    expect(list.map((button) => button.title.includes(hint))).toEqual([
      false,
      false,
      true,
      false,
    ])
  })

  it("stays open over a switch: loading, then the picked agent's settings", async () => {
    const user = userEvent.setup()
    const { onSelect, update } = renderWithAgents()
    const popover = await openPopover(user)
    await expand(user, popover, "Effort")
    await user.click(agents(popover)[0])
    expect(onSelect).toHaveBeenCalledWith("codex")
    // The previous agent's options do not stay out over the next one.
    expect(popover.querySelector('[data-slot="settings-options"]')).toBeNull()

    update({
      agentType: "codex",
      settings: [],
      loadingLabel: MSGS.loadingSettings,
    })
    expect(popover).toBeInTheDocument()
    expect(
      within(popover).getByRole("status", { name: MSGS.loadingSettings })
    ).toBeInTheDocument()

    update({ agentType: "codex" })
    expect(within(popover).queryByRole("status")).toBeNull()
    expect(row(popover, "Effort")).toBeInTheDocument()
  })

  it("keeps its height as the agents are gone through, the models making up for the rest", async () => {
    const user = userEvent.setup()
    const { update } = renderWithAgents()
    const popover = await openPopover(user)
    const growing = () => popover.querySelector(".basis-34")
    expect(popover.style.minHeight).toBe("")
    expect(growing()).toBeNull()

    const height = vi
      .spyOn(HTMLElement.prototype, "offsetHeight", "get")
      .mockReturnValue(433)
    await user.click(agents(popover)[0])
    height.mockRestore()
    expect(popover.style.minHeight).toContain("433px")
    // What is in it as well: only so is there room for the models to take.
    const held = Array.from(popover.querySelectorAll("div")).filter((div) =>
      div.style.minHeight.includes("433px")
    )
    expect(held).toHaveLength(1)

    const models = (count: number) =>
      update({
        agentType: "codex",
        settings: buildSessionSettings({
          configOptions: [
            select(
              "model",
              "Model",
              "model",
              "m0",
              Array.from({ length: count }, (_, i) => `m${i}`)
            ),
          ],
          modes: [],
          currentModeId: null,
          modeTitle: MSGS.modeLabel,
        }),
      })
    // With a search box, and without one.
    models(9)
    expect(growing()).toContainElement(
      within(popover).getByRole("option", { name: "m0" })
    )
    models(5)
    expect(growing()).toContainElement(
      within(popover).getByRole("button", { name: "m0" })
    )
    // So few take less than the least a list grows from.
    models(2)
    expect(growing()).toBeNull()
  })

  it("says at once why the picked agent cannot run, and where to fix it", async () => {
    const user = userEvent.setup()
    const { update } = renderWithAgents()
    const popover = await openPopover(user)
    const onOpenAgentsSettings = vi.fn()
    update(
      { agentType: "cursor", settings: [], loadingLabel: "Loading" },
      { error: "Cursor is not installed", onOpenAgentsSettings }
    )
    const alert = within(popover).getByRole("alert")
    expect(alert).toHaveTextContent("Cursor is not installed")
    // Nothing is on its way any more.
    expect(within(popover).queryByRole("status")).toBeNull()
    // The chip says so too once the popover is closed.
    expect(trigger()).toHaveAttribute("title", "Cursor is not installed")

    await user.click(
      within(alert).getByRole("button", {
        name: enMessages.Folder.chat.agentSelector.openAgentsSettings,
      })
    )
    expect(onOpenAgentsSettings).toHaveBeenCalledOnce()
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("with no agent enabled, names none and leads to enabling one", async () => {
    const user = userEvent.setup()
    const { noEnabledAgents, noAgent, openAgentsSettings } =
      enMessages.Folder.chat.agentSelector
    const onOpenAgentsSettings = vi.fn()
    renderWithAgents(
      {},
      { noneEnabled: true, error: noEnabledAgents, onOpenAgentsSettings }
    )
    // The draft's agent is only a placeholder, and nothing has failed.
    expect(trigger()).toHaveTextContent(noAgent)
    expect(trigger()).toHaveAccessibleName(
      `${MSGS.agentSettings}: ${noEnabledAgents}`
    )
    expect(
      trigger().querySelector('[data-slot="settings-error-mark"]')
    ).toBeNull()

    const popover = await openPopover(user)
    expect(popover).toHaveTextContent(noEnabledAgents)
    expect(popover).not.toHaveTextContent("Claude Code")
    expect(within(popover).queryByRole("alert")).toBeNull()
    expect(within(popover).queryByRole("group")).toBeNull()

    await user.click(
      within(popover).getByRole("button", { name: openAgentsSettings })
    )
    expect(onOpenAgentsSettings).toHaveBeenCalledOnce()
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("with no agent enabled, a conversation still shows its own", async () => {
    const user = userEvent.setup()
    const { noEnabledAgents, noAgent } = enMessages.Folder.chat.agentSelector
    const { update } = renderWithAgents(
      { settings: [] },
      { noneEnabled: true, locked: true, error: noEnabledAgents }
    )
    expect(trigger()).toHaveTextContent("Claude Code")
    expect(trigger()).not.toHaveTextContent(noAgent)
    const popover = await openPopover(user)
    expect(popover).toHaveTextContent(noEnabledAgents)

    // Its agent is answering all the same: its settings, and no empty list.
    update({}, { noneEnabled: true, locked: true })
    expect(row(popover, "Effort")).toBeInTheDocument()
    expect(
      within(popover).queryByRole("group", { name: MSGS.agentList })
    ).toBeNull()
  })

  it("is there with no settings at all, to switch away from", async () => {
    const user = userEvent.setup()
    renderWithAgents({ settings: [] })
    const popover = await openPopover(user)
    expect(popover).toHaveTextContent(MSGS.noAgentSettings)
    expect(agents(popover)).toHaveLength(4)
  })

  it("tells the host each time it is opened, and loads in place", async () => {
    const user = userEvent.setup()
    const onOpen = vi.fn()
    const { update } = renderWithAgents({ settings: [], onOpen })
    expect(onOpen).not.toHaveBeenCalled()
    const popover = await openPopover(user)
    expect(onOpen).toHaveBeenCalledOnce()

    // What the host answers with: the session reconnects under the panel.
    update({ settings: [], loadingLabel: MSGS.loadingSettings, onOpen })
    expect(
      within(popover).getByRole("status", { name: MSGS.loadingSettings })
    ).toBeInTheDocument()
    expect(popover).not.toHaveTextContent(MSGS.noAgentSettings)
    update({ onOpen })
    expect(row(popover, "Effort")).toBeInTheDocument()

    // Closing it is not an opening.
    await user.keyboard("{Escape}")
    expect(screen.queryByRole("dialog")).toBeNull()
    expect(onOpen).toHaveBeenCalledOnce()
  })

  describe("while what it is set to isn't known", () => {
    // What the agent offers is, from the last time it was used here.
    const settings = buildSessionSettings({
      configOptions: CLAUDE.slice(0, 3).map(
        (option) =>
          ({
            ...option,
            kind: { ...option.kind, current_value: "" },
          }) as SessionConfigOptionInfo
      ),
      modes: [],
      currentModeId: null,
      modeTitle: MSGS.modeLabel,
    })
    it("claims no value, and can be changed already", async () => {
      const user = userEvent.setup()
      const onChange = vi.fn()
      const { update } = renderWithAgents({
        settings,
        onChange,
        loadingLabel: MSGS.loadingSettings,
      })
      expect(summary()).toBe("Claude Code")
      expect(trigger()).toHaveAccessibleName(
        `${MSGS.agentSettings}: Claude Code`
      )

      const popover = await openPopover(user)
      expect(within(popover).queryByRole("status")).toBeNull()
      expect(popover.querySelector("[aria-current]")).toBeNull()
      const effort = within(popover).getByRole("button", { name: "Effort" })
      await user.click(within(popover).getByRole("button", { name: /^Opus/ }))
      expect(onChange).toHaveBeenCalledWith(
        { type: "config", configId: "model" },
        "opus"
      )

      // The values come in under the open panel, which stays as it is.
      update({ onChange })
      expect(summary()).toBe("Opus 5.5/High")
      expect(popover).toBeInTheDocument()
      expect(row(popover, "Effort")).toBe(effort)
    })

    it("reads the agent's name with nothing on its way", () => {
      renderWithAgents({ settings })
      expect(summary()).toBe("Claude Code")
    })
  })

  it("only shows the agent of an existing conversation", async () => {
    const user = userEvent.setup()
    const { onSelect } = renderWithAgents({}, { locked: true })
    const popover = await openPopover(user)
    const list = agents(popover)
    expect(list.every((button) => button.disabled)).toBe(true)
    await user.click(list[0])
    expect(onSelect).not.toHaveBeenCalled()
    expect(list[0].title).toContain(MSGS.agentLocked)
    // Its settings are still there to change.
    expect(row(popover, "Effort")).toBeEnabled()
  })

  const NOTICES = enMessages.Folder.chat.composerNotices
  const settingsOf = (configOptions: ComposerConfigOption[]) =>
    buildSessionSettings({
      configOptions,
      modes: [],
      currentModeId: null,
      modeTitle: MSGS.modeLabel,
    })

  it("asks for the sign-in where a signed-out agent has no models", async () => {
    const user = userEvent.setup()
    const signInForModels = vi.fn()
    renderWithAgents(
      { settings: [], loadingLabel: MSGS.loadingSettings },
      { signInForModels }
    )
    const popover = await openPopover(user)
    expect(popover).toHaveTextContent(NOTICES.signInForModels)
    expect(popover).not.toHaveTextContent(MSGS.noAgentSettings)
    await user.click(
      within(popover).getByRole("button", {
        name: enMessages.AgentReadiness.fix.signIn,
      })
    )
    expect(signInForModels).toHaveBeenCalledOnce()
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("does so in place of an empty model list, beside the other settings", async () => {
    const user = userEvent.setup()
    renderWithAgents(
      {
        settings: settingsOf([
          {
            ...select("model", "Model", "model", "", []),
            lock: "sign_in",
          },
          CLAUDE[2],
        ]),
      },
      { signInForModels: vi.fn() }
    )
    const popover = await openPopover(user)
    expect(popover).toHaveTextContent(NOTICES.signInForModels)
    expect(row(popover, "Effort")).toBeEnabled()
  })

  // An agent that takes a change between turns only, while one is running.
  const DURING = CLAUDE.map((option) => ({
    ...option,
    afterTurn: true as const,
  }))
  const NOTE = enMessages.Folder.chat.composerNotices.changesAfterTurn

  it("offers everything as at any other time, with nothing said", async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    renderWithAgents({ settings: settingsOf(DURING), onChange })
    const popover = await openPopover(user)
    expect(popover.querySelector("[data-slot=settings-locked]")).toBeNull()
    expect(popover).not.toHaveTextContent(NOTE)
    await expand(user, popover, "Effort")
    await user.click(within(popover).getByRole("button", { name: "Low" }))
    expect(onChange).toHaveBeenCalledExactlyOnceWith(
      { type: "config", configId: "effort" },
      "low"
    )
  })

  it("says once when the picks take effect, however many there are", async () => {
    const user = userEvent.setup()
    renderWithAgents({
      settings: settingsOf(
        DURING.map((option) => ({ ...option, waiting: true as const }))
      ),
    })
    const popover = await openPopover(user)
    expect(within(popover).getAllByText(NOTE)).toHaveLength(1)
    expect(row(popover, "Effort")).toBeEnabled()
  })
})

describe("SessionSettingsPicker — settings held for now", () => {
  const during = CLAUDE.map((option) =>
    option.id === "effort" ? { ...option, lock: "other" as const } : option
  )
  const reason = enMessages.Folder.chat.composerNotices.lock.other

  it("shows one with its value and why, and frees it once it can be changed", async () => {
    const user = userEvent.setup()
    const { onChange, update } = renderPicker()
    const popover = await openPopover(user)
    await expand(user, popover, "Effort")
    expect(
      within(popover).getByRole("group", { name: "Effort" })
    ).toBeInTheDocument()

    // Held while its options are out: they go.
    update(during)
    expect(within(popover).queryByRole("group", { name: "Effort" })).toBeNull()
    expect(
      within(popover).queryByRole("button", { name: /^Effort, / })
    ).toBeNull()
    const held = within(popover).getByRole("group", {
      name: `Effort, High, ${reason}`,
    })
    expect(held).toHaveAttribute("aria-disabled", "true")
    expect(held).toHaveAttribute("title", reason)
    // The others still change.
    expect(row(popover, "Mode")).toBeEnabled()

    // They don't come back out on their own.
    update(CLAUDE)
    expect(row(popover, "Effort")).toHaveAttribute("aria-expanded", "false")
    await expand(user, popover, "Effort")
    await user.click(within(popover).getByRole("button", { name: "Low" }))
    expect(onChange).toHaveBeenLastCalledWith(
      { type: "config", configId: "effort" },
      "low"
    )
  })

  it("writes the reason out on the phone, where nothing hovers", async () => {
    const user = userEvent.setup()
    render(
      <MobileUiProvider>
        <NextIntlClientProvider locale="en" messages={enMessages}>
          <SessionSettingsPicker
            agentType="claude_code"
            settings={buildSessionSettings({
              configOptions: during,
              modes: [],
              currentModeId: null,
              modeTitle: MSGS.modeLabel,
            })}
            loadingLabel={null}
            onChange={vi.fn()}
          />
        </NextIntlClientProvider>
      </MobileUiProvider>
    )
    const popover = await openPopover(user)
    expect(within(popover).getByText(reason)).toBeInTheDocument()
  })
})

describe("SessionSettingsPicker — the phone's sheet", () => {
  const MODELS = Array.from({ length: 14 }, (_, i) => ({
    value: `m${i}`,
    name: `Model ${i}`,
    description: null,
  }))

  async function openSheet(
    configOptions: ComposerConfigOption[] = CLAUDE,
    agentPicker: Partial<ComposerAgentPicker> | null = null
  ) {
    registry.agents = ["codex", "claude_code"].map((agent_type) => ({
      agent_type,
      enabled: true,
      available: true,
      installed_version: "1.0.0",
    }))
    const onChange = vi.fn()
    const onSelect = vi.fn()
    const user = userEvent.setup()
    render(
      <MobileUiProvider>
        <NextIntlClientProvider locale="en" messages={enMessages}>
          <SessionSettingsPicker
            agentType="claude_code"
            settings={buildSessionSettings({
              configOptions,
              modes: [],
              currentModeId: null,
              modeTitle: MSGS.modeLabel,
            })}
            loadingLabel={agentPicker?.trust ? MSGS.loadingSettings : null}
            onChange={onChange}
            agentPicker={
              agentPicker && {
                onSelect,
                locked: false,
                error: null,
                noneEnabled: false,
                ...agentPicker,
              }
            }
          />
        </NextIntlClientProvider>
      </MobileUiProvider>
    )
    return { user, sheet: await openPopover(user), onChange, onSelect }
  }

  it("lists the models at once, as the popover does", async () => {
    const { user, sheet, onChange } = await openSheet()
    expect(sheet).toHaveAttribute("data-slot", "drawer-popup")
    await user.click(within(sheet).getByRole("button", { name: /^Sonnet 5.5/ }))
    expect(onChange).toHaveBeenCalledWith(
      { type: "config", configId: "model" },
      "sonnet"
    )
    expect(sheet).toBeInTheDocument()
  })

  it("opens any other setting's options a level down, and comes back", async () => {
    const { user, sheet, onChange } = await openSheet()
    await user.click(row(sheet, "Effort"))
    const page = sheet.querySelector<HTMLElement>(
      "[data-slot=phone-sheet-page]"
    )
    expect(page).toHaveAccessibleName("Effort")
    await user.click(within(page!).getByRole("button", { name: /^Low/ }))
    expect(onChange).toHaveBeenCalledWith(
      { type: "config", configId: "effort" },
      "low"
    )
    // Back at the settings, for the next one.
    expect(row(sheet, "Effort")).toBeEnabled()
    expect(
      sheet.querySelector("[data-slot=phone-sheet-page]")
    ).not.toBeInTheDocument()
  })

  it("searches a long model list without bringing the keyboard up first", async () => {
    const { user, sheet, onChange } = await openSheet([
      select("model", "Model", "model", "m0", MODELS),
    ])
    const search = within(sheet).getByRole("combobox", {
      name: MSGS.searchModelAria,
    })
    expect(search).not.toHaveFocus()
    const chosen = within(sheet).getByRole("option", { selected: true })
    expect(decorPartOf(chosen, "menuItem", "active")).toBe(chosen)
    await user.type(search, "13")
    await user.click(within(sheet).getByRole("option", { name: "Model 13" }))
    expect(onChange).toHaveBeenCalledWith(
      { type: "config", configId: "model" },
      "m13"
    )
  })

  it("asks what the agent waits for in place of its settings", async () => {
    const onRespond = vi.fn()
    const request = trustRequestFixture("workspace_trust")
    const { user, sheet } = await openSheet([], {
      trust: { request, onRespond },
    })
    const card = within(sheet).getByTestId("trust-card")
    // A part of the sheet: no card of its own in a theme either.
    expect(decorPartOf(card, "dialog")).not.toBeNull()
    expect(decorPartOf(card, "notice")).toBeNull()
    expect(within(sheet).queryByText(MSGS.noAgentSettings)).toBeNull()
    expect(within(sheet).queryByRole("status")).toBeNull()
    await user.click(
      within(card).getByRole("button", { name: "Trust and continue" })
    )
    expect(onRespond).toHaveBeenCalledWith(request, {
      type: "option",
      option_id: "trusted",
    })
  })

  it("flips a switch in place", async () => {
    const { user, sheet, onChange } = await openSheet()
    await user.click(within(sheet).getByText("Fast mode"))
    expect(onChange).toHaveBeenCalledWith(
      { type: "config", configId: "fast" },
      "on"
    )
  })

  it("has the agents down its side, the picked one named beside them", async () => {
    const { user, sheet, onSelect } = await openSheet(CLAUDE, {})
    const rail = within(sheet).getByRole("group", { name: MSGS.agentList })
    expect(
      within(rail).getByRole("button", { pressed: true })
    ).toHaveAccessibleName("Claude Code")
    // The icons carry an SVG <title> of the same name.
    expect(
      within(sheet).getByText("Claude Code", { selector: "div" })
    ).toBeInTheDocument()
    // The sheet's own name is only read out.
    expect(within(sheet).getByText(MSGS.agentSettings)).toHaveClass("sr-only")
    await user.click(within(rail).getByRole("button", { name: "Codex" }))
    expect(onSelect).toHaveBeenCalledWith("codex")
  })

  it("says why a conversation can't switch, as nothing hovers there", async () => {
    const { sheet } = await openSheet(CLAUDE, { locked: true })
    const rail = within(sheet).getByRole("group", { name: MSGS.agentList })
    for (const agent of within(rail).getAllByRole("button")) {
      expect(agent).toBeDisabled()
    }
    expect(within(sheet).getByText(MSGS.agentLocked)).toBeInTheDocument()
  })
})

describe.each([
  ["on the desktop", (picker: ReactNode) => picker],
  [
    "on the phone",
    (picker: ReactNode) => <MobileUiProvider>{picker}</MobileUiProvider>,
  ],
])("SessionSettingsPicker — another agent to go on with, %s", (_, around) => {
  const MENU = enMessages.SourceMenu
  const NEXT: AgentSwitchView = {
    inUse: "claude_code",
    notReady: ["cursor"],
    shown: null,
    pending: null,
    panel: null,
    onOpenChange: () => {},
  }

  function renderOpen(
    next: Partial<AgentSwitchView> = {},
    more: Partial<ComposerAgentPicker> = {},
    configOptions = CLAUDE
  ) {
    registry.agents = ["codex", "claude_code", "cursor"].map((agent_type) => ({
      agent_type,
      enabled: true,
      available: true,
      installed_version: "1.0.0",
    }))
    const onSelect = vi.fn()
    const tree = (view: Partial<AgentSwitchView>, agentType: string) => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        {around(
          <SessionSettingsPicker
            agentType={agentType}
            settings={buildSessionSettings({
              configOptions,
              modes: [],
              currentModeId: null,
              modeTitle: MSGS.modeLabel,
            })}
            loadingLabel={null}
            onChange={vi.fn()}
            agentPicker={{
              onSelect,
              locked: false,
              error: null,
              noneEnabled: false,
              ...more,
              next: { ...NEXT, ...view },
            }}
          />
        )}
      </NextIntlClientProvider>
    )
    const agentType = next.pending ? "codex" : "claude_code"
    const view = render(tree(next, agentType))
    return {
      user: userEvent.setup(),
      onSelect,
      update: (to: Partial<AgentSwitchView>, shown = agentType) =>
        view.rerender(tree(to, shown)),
    }
  }

  const onRail = (panel: HTMLElement, name: string) => {
    const rail = within(panel).getByRole("group", { name: MSGS.agentList })
    return within(rail).getByRole("button", { name })
  }
  const PENDING = { carried: null, mode: null }

  it("offers the others from the next message on, and takes a pick back", async () => {
    const { user, onSelect, update } = renderOpen()
    const panel = await openPopover(user)
    expect(onRail(panel, "Codex").title).toBe(`Codex · ${MENU.fromNext}`)
    expect(onRail(panel, "Cursor").title).toBe(`Cursor · ${MENU.out.other}`)
    expect(onRail(panel, "Claude Code").title).toBe("Claude Code")
    expect(onRail(panel, "Claude Code")).toHaveAttribute("aria-current", "true")
    await user.click(onRail(panel, "Codex"))
    expect(onSelect).toHaveBeenCalledExactlyOnceWith("codex")

    update({ pending: PENDING }, "codex")
    expect(onRail(panel, "Codex")).toHaveAttribute("aria-pressed", "true")
    // The one the conversation is with stays marked, and a click away.
    const inUse = onRail(panel, "Claude Code")
    expect(inUse).toHaveAttribute("aria-current", "true")
    expect(inUse.title).toBe(`Claude Code · ${MENU.keepAgent}`)
    await user.click(inUse)
    expect(onSelect).toHaveBeenLastCalledWith("claude_code")
  })

  it("says under its name when it takes over, and what goes along", async () => {
    const { user, update } = renderOpen({ pending: PENDING })
    const panel = await openPopover(user)
    const line = within(panel).getByRole("status")
    expect(line).toHaveTextContent(/^Codex takes over from your next message$/)
    update({ pending: { ...PENDING, carried: "recent" } })
    expect(line).toHaveTextContent(
      `Codex takes over from your next message · ${MENU.carried.recent}`
    )
    // Its settings are there to change.
    expect(row(panel, "Effort")).toBeEnabled()
    // Taken back, there is nothing to say.
    update({}, "claude_code")
    expect(within(panel).queryByRole("status")).toBeNull()
  })

  it("says that it waits for the turn", async () => {
    const pending = { ...PENDING, carried: "recent" as const }
    const { user } = renderOpen({ pending }, { turnRuns: true })
    const panel = await openPopover(user)
    expect(within(panel).getByRole("status")).toHaveTextContent(
      /^Codex takes over once this turn is done$/
    )
  })

  it("asks for a mode, or to go without", async () => {
    const onAgree = vi.fn()
    const mode = { startedIn: null, agreed: false, onAgree }
    const { user, update } = renderOpen({ pending: { ...PENDING, mode } })
    const panel = await openPopover(user)
    const asked = "Codex may act without asking for permission"
    expect(panel).toHaveTextContent(asked)
    expect(row(panel, "Mode")).toBeEnabled()
    const agree = () =>
      within(panel).queryByRole("button", { name: "Use Codex anyway" })
    await user.click(agree()!)
    expect(onAgree).toHaveBeenCalledOnce()
    // Agreed to, it stays said.
    update({ pending: { ...PENDING, mode: { ...mode, agreed: true } } })
    expect(agree()).toBeNull()
    expect(panel).toHaveTextContent(asked)
    // It began in one all the same.
    update({ pending: { ...PENDING, mode: { ...mode, startedIn: "plan" } } })
    expect(panel).toHaveTextContent("Codex started in “Plan”")
    expect(agree()).toBeEnabled()
  })

  it("says that the mode couldn't be read, and reads it again", async () => {
    const unread = { retrying: false, onRetry: vi.fn() }
    const { user, update } = renderOpen({ pending: { ...PENDING, unread } })
    const panel = await openPopover(user)
    expect(panel).toHaveTextContent(
      "Couldn't check which permission mode Codex starts in"
    )
    const retry = within(panel).getByRole("button", { name: "Try again" })
    await user.click(retry)
    expect(unread.onRetry).toHaveBeenCalledOnce()
    // Meanwhile it stays where it is.
    update({ pending: { ...PENDING, unread: { ...unread, retrying: true } } })
    expect(retry).toBeInTheDocument()
    expect(retry).toBeDisabled()
    update({ pending: PENDING })
    expect(retry).not.toBeInTheDocument()
  })

  it("says that an agent without modes may not ask", async () => {
    const mode = { startedIn: null, agreed: false, onAgree: vi.fn() }
    const { user } = renderOpen({ pending: { ...PENDING, mode } }, {}, [])
    expect(await openPopover(user)).toHaveTextContent(
      "Codex may act without asking for permission"
    )
  })

  it("shows what one lacks in place of the settings, until it can be used", async () => {
    const onOpenChange = vi.fn()
    const onSwitch = vi.fn()
    const lacks = { agent: "cursor", missing: "Not installed", onSwitch: null }
    const { user, update } = renderOpen({ shown: lacks, onOpenChange })
    // The conversation is where it was.
    expect(summary()).toBe("Opus 5.5/High")
    const panel = await openPopover(user)
    expect(onOpenChange).toHaveBeenLastCalledWith(true)
    expect(panel).toHaveTextContent("Not installed")
    expect(onRail(panel, "Cursor")).toHaveAttribute("aria-pressed", "true")
    expect(
      within(panel).queryByRole("button", { name: /^Effort, / })
    ).toBeNull()
    const go = () =>
      within(panel).queryByRole("button", { name: "Switch to Cursor" })
    expect(go()).toBeNull()

    update({ shown: { ...lacks, missing: null, onSwitch }, onOpenChange })
    await user.click(go()!)
    expect(onSwitch).toHaveBeenCalledOnce()
    await user.keyboard("{Escape}")
    expect(onOpenChange).toHaveBeenLastCalledWith(false)
  })

  it("opens and closes as it is told, once each time", async () => {
    const opened = { open: true }
    const { user, update } = renderOpen({ panel: opened })
    const panel = () => screen.queryByRole("dialog")
    // That was before this composer was there.
    expect(panel()).toBeNull()
    const again = { open: true }
    update({ panel: again })
    expect(await screen.findByRole("dialog")).toBeInTheDocument()
    await user.keyboard("{Escape}")
    await waitFor(() => expect(panel()).toBeNull())
    update({ panel: again, pending: PENDING })
    expect(panel()).toBeNull()
    await openPopover(user)
    update({ panel: { open: false } })
    await waitFor(() => expect(panel()).toBeNull())
  })
})

it("says whose word a sub-agent's agent was", async () => {
  registry.agents = ["codex", "claude_code"].map((agent_type) => ({
    agent_type,
    enabled: true,
    available: true,
    installed_version: "1.0.0",
  }))
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SessionSettingsPicker
        agentType="claude_code"
        settings={[]}
        loadingLabel={null}
        onChange={vi.fn()}
        agentPicker={{
          onSelect: vi.fn(),
          locked: true,
          followsParent: true,
          error: null,
          noneEnabled: false,
        }}
      />
    </NextIntlClientProvider>
  )
  const panel = await openPopover(userEvent.setup())
  expect(within(panel).getByRole("button", { name: "Codex" }).title).toBe(
    `Codex · ${MSGS.agentLockedSubAgent}`
  )
})
