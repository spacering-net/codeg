import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, expect, it, vi } from "vitest"
import { useTabStore, type TabItem } from "@/stores/tab-store"
import { useAskConversationDrawerStore as askStore } from "@/stores/ask-conversation-drawer-store"
import en from "@/i18n/messages/en.json"

const h = vi.hoisted(() => ({
  live: new Map<string, Set<string>>(),
  active: null as string | null,
  status: "connected",
  isConversations: true,
  setOpen: vi.fn(),
  openTab: vi.fn(),
  detach: vi.fn(),
  rows: [] as {
    id: number
    title: string
    kind: string
    agent_type: string
    status: string
    folder_id: number
    created_at: string
  }[],
}))
vi.mock("@/contexts/acp-connections-context", () => ({
  useAcpActions: () => actions,
}))
const actions = {
  registerLiveSurfaceKeys: (source: string, keys: Set<string>) =>
    h.live.set(source, keys),
  setActiveKey: (key: string | null) => {
    h.active = key
  },
}
vi.mock("@/contexts/aux-panel-context", () => ({
  useAuxPanelContext: () => ({ setOpen: h.setOpen }),
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({ isConversations: h.isConversations }),
}))
vi.mock("@/hooks/use-ask-conversations", () => ({
  useAskConversations: () => h.rows.filter((r) => r.kind === "ask"),
  useCheckConversations: () => h.rows.filter((r) => r.kind === "check"),
  useLinkedConversations: (_: number, kind: string) =>
    h.rows.filter((r) => r.kind === kind),
}))
vi.mock("@/hooks/use-connection", () => ({
  useConnection: () => ({ status: h.status }),
}))
vi.mock("@/lib/platform", () => ({ subscribe: async () => () => {} }))
vi.mock("./use-detach-ask-conversation", () => ({
  useDetachAskConversation: () => h.detach,
}))
vi.mock("@/components/agent-icon", () => ({ AgentIcon: () => null }))
// The ACP surface is the external boundary. Its editor models local unsent
// state; identity and active/background props are the panel's contract.
vi.mock("@/components/canvas/canvas-conversation-surface", () => ({
  CanvasConversationSurface: ({
    contextKey,
    isActive,
    connectInBackground,
  }: {
    contextKey: string
    isActive: boolean
    connectInBackground: boolean
  }) => (
    <textarea
      aria-label={contextKey}
      data-active={String(isActive)}
      data-background={String(connectInBackground)}
    />
  ),
}))
import { AuxPanelAskTab } from "./aux-panel-ask-tab"

const parent = (id: number): TabItem => ({
  id: `main-${id}`,
  kind: "conversation",
  conversationId: id,
  folderId: 3,
  agentType: "codex",
  title: `Main ${id}`,
  isPinned: false,
})
function open(id: number, parentId = 1, kind: "ask" | "check" = "ask") {
  askStore.getState().openExisting({
    kind,
    conversationId: id,
    parentConversationId: parentId,
    agentType: "codex",
    folderId: 3,
    workingDir: "/repo",
  })
}
function panel(visible = true) {
  return (
    <NextIntlClientProvider locale="en" messages={en}>
      <AuxPanelAskTab visible={visible} />
    </NextIntlClientProvider>
  )
}
const liveKeys = () => [...h.live.values()].flatMap((keys) => [...keys])
beforeEach(() => {
  h.live.clear()
  h.active = null
  h.status = "connected"
  h.isConversations = true
  h.rows = []
  vi.clearAllMocks()
  askStore.setState({
    target: null,
    targets: {},
    activeByParent: {},
    creatingKeys: {},
    discardArmed: false,
    parentId: null,
  })
  useTabStore.setState({ tabs: [parent(1), parent(2)], activeTabId: "main-1" })
})

it("keeps the editor and selection on collapse, returns activeKey, and releases idle pins", () => {
  open(10)
  const { rerender } = render(panel())
  const editor = screen.getByRole("textbox")
  fireEvent.change(editor, { target: { value: "unsent follow-up" } })
  expect(liveKeys()).toContain("ask-drawer-10")
  rerender(panel(false))
  expect(editor).toHaveAttribute("data-active", "false")
  expect(editor.closest("[inert]")).not.toBeNull()
  expect(liveKeys()).not.toContain("ask-drawer-10")
  expect(h.active).toBe("main-1")
  rerender(panel())
  expect(screen.getByRole("textbox")).toBe(editor)
  expect(editor).toHaveValue("unsent follow-up")
})

it("follows the active parent and restores each parent's retained editor", () => {
  open(10)
  open(20, 2, "check")
  const { container } = render(panel())
  const first = container.querySelector('textarea[data-active="true"]')!
  expect(first).toHaveAttribute("aria-label", "ask-drawer-10")
  act(() => useTabStore.setState({ activeTabId: "main-2" }))
  expect(
    container.querySelector('textarea[data-active="true"]')
  ).toHaveAttribute("aria-label", "ask-drawer-20")
  expect(container.querySelectorAll('[data-active="true"]')).toHaveLength(1)
  act(() => useTabStore.setState({ activeTabId: "main-1" }))
  expect(container.querySelector('textarea[data-active="true"]')).toBe(first)
})

it("pins hidden prompting and creating surfaces, then releases them when idle", () => {
  open(10)
  h.status = "prompting"
  const { rerender } = render(panel(false))
  expect(liveKeys()).toContain("ask-drawer-10")
  h.status = "connected"
  act(() => askStore.getState().setCreating("ask-drawer-10", true))
  rerender(panel(false))
  expect(liveKeys()).toContain("ask-drawer-10")
  act(() => askStore.getState().setCreating("ask-drawer-10", false))
  expect(liveKeys()).not.toContain("ask-drawer-10")
})

it("continues preparing a hidden first send without marking the surface active", () => {
  askStore.getState().openNew({
    parentConversationId: 1,
    agentType: "codex",
    folderId: 3,
    workingDir: "/repo",
    initialSend: {
      draft: { blocks: [{ type: "text", text: "why" }], displayText: "why" },
      modeId: null,
    },
  })
  const { container } = render(panel(false))
  const editor = container.querySelector("textarea")!
  expect(editor).toHaveAttribute("data-active", "false")
  expect(editor).toHaveAttribute("data-background", "true")
  expect(liveKeys()).toHaveLength(1)
  expect(h.active).toBe("main-1")
})

it("shows check conversations in the switcher and disables activity off the conversations route", async () => {
  h.rows = [
    {
      id: 20,
      kind: "check",
      title: "Verification",
      agent_type: "codex",
      status: "in_progress",
      folder_id: 3,
      created_at: "2026-12-01",
    },
  ]
  open(20, 1, "check")
  const { rerender, container } = render(panel())
  expect(
    screen.getByRole("button", { name: "Switch question" })
  ).toHaveTextContent("Verification")
  expect(container.querySelector("[data-ask-panel]")).toHaveClass("select-text")
  fireEvent.click(screen.getByRole("button", { name: "Collapse panel" }))
  expect(h.setOpen).toHaveBeenCalledWith(false)
  h.isConversations = false
  rerender(panel())
  expect(container.querySelector("textarea")).toHaveAttribute(
    "data-active",
    "false"
  )
  expect(h.active).toBe("main-1")
})
