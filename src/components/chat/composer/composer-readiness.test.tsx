import { act, cleanup, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { useEffect, type ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  needsSignIn,
  notInstalled,
  ready,
} from "@/components/agents/readiness-row/test-fixtures"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type { ReadinessSnapshot } from "@/lib/agent-contract"
import type { AcpAgentInfo } from "@/lib/types"
import { resetSourcesForTest } from "@/stores/sources-store"
import {
  claude,
  source,
} from "@/components/settings/agents/sources/test-fixtures"

const api = vi.hoisted(() => ({
  listAgentReadiness: vi.fn(),
  refreshAgentReadiness: vi.fn(),
  applyReadinessFix: vi.fn(),
  subscribeAgentReadiness: vi.fn(),
  getAgentInstallPlan: vi.fn(),
  chooseAgentBinary: vi.fn(),
  shouldOfferAgentGuide: vi.fn(),
  listSources: vi.fn(),
  openWelcomePage: vi.fn(),
  reconnect: vi.fn(),
  openUrl: vi.fn(),
  agents: [] as Partial<AcpAgentInfo>[],
}))

vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: api.listAgentReadiness,
  refreshAgentReadiness: api.refreshAgentReadiness,
  applyReadinessFix: api.applyReadinessFix,
  subscribeAgentReadiness: api.subscribeAgentReadiness,
  getAgentInstallPlan: api.getAgentInstallPlan,
  chooseAgentBinary: api.chooseAgentBinary,
}))
vi.mock("@/lib/api/onboarding", () => ({
  openWelcomePage: api.openWelcomePage,
  shouldOfferAgentGuide: api.shouldOfferAgentGuide,
}))
vi.mock("@/lib/api/sources", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/sources")>()),
  listSources: api.listSources,
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: vi.fn(() => Promise.resolve(() => {})),
  onTransportReconnect: () => null,
  openUrl: api.openUrl,
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({ agents: api.agents, fresh: true }),
}))
vi.mock("@/components/settings/agents/sources", () => ({
  AddSourceDialog: () => null,
  ChangeKeyDialog: ({ id, open }: { id: string; open: boolean }) =>
    open ? <div role="dialog" aria-label={`Key of ${id}`} /> : null,
}))
vi.mock("@/contexts/acp-connections-context", () => {
  const actions = { reconnect: api.reconnect }
  return { useAcpActions: () => actions }
})
vi.mock("@/components/agents/sign-in", () => ({
  AgentSignInDialog: ({
    instance,
    open,
  }: {
    instance: string
    open: boolean
  }) =>
    open ? <div role="dialog" aria-label={`Sign in to ${instance}`} /> : null,
}))

import {
  useComposerReadiness,
  useComposerTrustNotice,
  type ComposerReadiness,
  type UseComposerReadinessOptions,
} from "./composer-readiness"

let emit: (snapshot: ReadinessSnapshot) => void = () => {}
let held: ComposerReadiness
const onReady = vi.fn()

function Surface(props: Partial<UseComposerReadinessOptions>) {
  const readiness = useComposerReadiness({
    instance: "codex",
    agentType: "codex",
    enabled: true,
    answering: false,
    welcome: false,
    onReady,
    ...props,
  })
  useEffect(() => {
    held = readiness
  })
  return (
    <>
      {readiness.notice}
      {readiness.dialogs}
    </>
  )
}

function TrustSurface(
  props: Partial<Parameters<typeof useComposerTrustNotice>[0]>
) {
  return (
    <>
      {useComposerTrustNotice({
        contextKey: "tab-1",
        agentType: "codex",
        answering: false,
        error: null,
        errorCode: null,
        connectError: null,
        ...props,
      })}
    </>
  )
}

function wrap(node: ReactNode) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      {node}
    </NextIntlClientProvider>
  )
}

const SET_UP = enMessages.Folder.chat.composerNotices.setUp
const line = () => document.querySelector("[data-slot='composer-readiness']")

const TOO_OLD: ReadinessSnapshot = {
  instance: "codex",
  launch: { type: "blocked", reason: "too_old" },
  auth: "signed_in",
  install: { type: "idle" },
  fix: "use_managed",
  source: { origin: "mine", path: "/usr/local/bin/codex" },
  version: "0.90.0",
  min_version: "0.120.0",
  update_command: "npm i -g @openai/codex",
}

beforeEach(() => {
  vi.clearAllMocks()
  api.openWelcomePage.mockResolvedValue(undefined)
  api.listAgentReadiness.mockResolvedValue([needsSignIn("codex")])
  api.refreshAgentReadiness.mockResolvedValue([])
  api.shouldOfferAgentGuide.mockResolvedValue(false)
  api.listSources.mockResolvedValue([])
  api.reconnect.mockResolvedValue(true)
  api.agents = []
  api.subscribeAgentReadiness.mockImplementation(
    (cb: (snapshot: ReadinessSnapshot) => void) => {
      emit = cb
      return () => {}
    }
  )
})
afterEach(() => {
  cleanup()
  resetSourcesForTest()
})

describe("a source that can't run", () => {
  it.each([
    ["on the desktop", (node: ReactNode) => node],
    [
      "on the phone",
      (node: ReactNode) => <MobileUiProvider>{node}</MobileUiProvider>,
    ],
  ])("is told and signed in to in place, %s", async (_where, around) => {
    const user = userEvent.setup()
    render(wrap(around(<Surface />)))
    await waitFor(() =>
      expect(line()).toHaveTextContent("Codex: Needs sign-in")
    )
    expect(held.blocked).toBe(true)
    // The agent is there; what it runs on is not.
    expect(held.agentMissing).toBe(false)
    await user.click(await screen.findByRole("button", { name: "Sign in" }))
    expect(
      await screen.findByRole("dialog", { name: "Sign in to codex" })
    ).toBeInTheDocument()
  })

  it("offers no sign-in before it is known that there is one", async () => {
    api.listSources.mockReturnValue(new Promise(() => {}))
    api.listAgentReadiness.mockResolvedValue([needsSignIn("codex@glm")])
    render(wrap(<Surface instance="codex@glm" />))
    await waitFor(() => expect(line()).not.toBeNull())
    expect(screen.queryByRole("button", { name: "Sign in" })).toBeNull()
    expect(screen.getByRole("button", { name: SET_UP })).toBeInTheDocument()
    expect(held.signInForModels).toBeUndefined()
  })

  it("asks for another key where the key isn't accepted", async () => {
    const user = userEvent.setup()
    api.listAgentReadiness.mockResolvedValue([needsSignIn("claude_code@glm")])
    api.listSources.mockResolvedValue([
      claude([
        source("claude_code@glm", {
          source_type: "provider",
          name: "GLM",
          key_hint: "1f2a",
        }),
      ]),
    ])
    render(wrap(<Surface instance="claude_code@glm" agentType="claude_code" />))
    await waitFor(() => expect(line()).toHaveTextContent("Key not accepted"))
    expect(screen.queryByRole("button", { name: "Sign in" })).toBeNull()
    expect(held.signInForModels).toBeUndefined()
    await user.click(screen.getByRole("button", { name: "Change the key" }))
    expect(
      screen.getByRole("dialog", { name: "Key of claude_code@glm" })
    ).toBeInTheDocument()
  })

  it("has no sign-in for a key the agent's own files hold", async () => {
    api.listAgentReadiness.mockResolvedValue([needsSignIn("claude_code")])
    api.listSources.mockResolvedValue([
      claude([source("claude_code", { source_type: "own", by_key: true })]),
    ])
    render(wrap(<Surface instance="claude_code" agentType="claude_code" />))
    await waitFor(() => expect(line()).toHaveTextContent("Key not accepted"))
    expect(screen.getAllByRole("button")).toEqual([
      screen.getByRole("button", { name: SET_UP }),
    ])
  })

  it("shows how to install one that Codeg can't install", async () => {
    const user = userEvent.setup()
    api.agents = [
      {
        agent_type: "kiro",
        distribution_type: "system",
        install_url: "https://kiro.example/install",
      },
    ]
    api.listAgentReadiness.mockResolvedValue([notInstalled("kiro")])
    render(wrap(<Surface instance="kiro" agentType="kiro" />))
    await user.click(
      await screen.findByRole("button", { name: "Install guide" })
    )
    expect(api.openUrl).toHaveBeenCalledWith("https://kiro.example/install")
    expect(screen.queryByRole("button", { name: "Install" })).toBeNull()
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("installs one that runs through uv at once: there is no plan to show", async () => {
    const user = userEvent.setup()
    api.agents = [{ agent_type: "custom:goose", distribution_type: "uvx" }]
    api.listAgentReadiness.mockResolvedValue([notInstalled("custom:goose")])
    api.applyReadinessFix.mockResolvedValue(notInstalled("custom:goose"))
    render(wrap(<Surface instance="custom:goose" agentType="custom:goose" />))
    await user.click(await screen.findByRole("button", { name: "Install" }))
    expect(api.applyReadinessFix).toHaveBeenCalledWith(
      "custom:goose",
      "install"
    )
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("offers the install of one that isn't there", async () => {
    api.listAgentReadiness.mockResolvedValue([notInstalled("codex")])
    render(wrap(<Surface />))
    await waitFor(() =>
      expect(line()).toHaveTextContent("Codex: Not installed")
    )
    expect(screen.getByRole("button", { name: "Install" })).toBeInTheDocument()
    expect(held.agentMissing).toBe(true)
  })

  it("names the version one needs, and how to update it", async () => {
    api.listAgentReadiness.mockResolvedValue([TOO_OLD])
    render(wrap(<Surface />))
    await waitFor(() =>
      expect(line()).toHaveTextContent(
        "Codex: Version 0.90.0 is too old (needs 0.120.0 or later)"
      )
    )
    expect(
      screen.getByRole("button", { name: "Copy command" })
    ).toHaveAttribute("title", "npm i -g @openai/codex")
    expect(
      screen.getByRole("button", { name: "Use Codeg's copy" })
    ).toBeInTheDocument()
    expect(held.agentMissing).toBe(true)
  })

  it("names the version of an app that updates itself, and where to get it", async () => {
    const user = userEvent.setup()
    api.agents = [
      {
        agent_type: "zcode",
        distribution_type: "system",
        install_url: "https://zcode.example",
      },
    ]
    api.listAgentReadiness.mockResolvedValue([
      {
        ...TOO_OLD,
        instance: "zcode",
        fix: "update_mine",
        version: "0.17.0",
        min_version: "0.18.4",
        min_app_version: "4.2.1",
        update_command: undefined,
      },
    ])
    render(wrap(<Surface instance="zcode" agentType="zcode" />))
    await waitFor(() =>
      expect(line()).toHaveTextContent(
        "ZCode: Needs version 4.2.1 or later of the app. Open the app: it updates itself"
      )
    )
    expect(screen.queryByRole("button", { name: "Update mine" })).toBeNull()
    await user.click(screen.getByRole("button", { name: "Install guide" }))
    expect(api.openUrl).toHaveBeenCalledWith("https://zcode.example")
  })

  it("opens the guided setup at that source", async () => {
    const user = userEvent.setup()
    api.listAgentReadiness.mockResolvedValue([needsSignIn("codex@work")])
    render(wrap(<Surface instance="codex@work" />))
    await user.click(await screen.findByRole("button", { name: SET_UP }))
    expect(api.openWelcomePage).toHaveBeenCalledWith({ agent: "codex@work" })
  })

  it("says nothing of an agent that is ready, or answering here", async () => {
    api.listAgentReadiness.mockResolvedValue([
      ready("codex"),
      needsSignIn("claude_code"),
    ])
    const { rerender } = render(wrap(<Surface />))
    await waitFor(() => expect(api.listAgentReadiness).toHaveBeenCalled())
    await act(async () => {})
    expect(line()).toBeNull()
    expect(held.blocked).toBe(false)
    expect(held.signInForModels).toBeUndefined()

    rerender(
      wrap(<Surface instance="claude_code" agentType="claude_code" answering />)
    )
    expect(line()).toBeNull()
    expect(held.blocked).toBe(false)
    // Its models may still need the sign-in.
    expect(held.signInForModels).toBeTypeOf("function")
  })

  it("leaves the new-conversation screen to the agent guide while it is up", async () => {
    api.shouldOfferAgentGuide.mockResolvedValue(true)
    const { rerender } = render(wrap(<Surface welcome />))
    await waitFor(() => expect(held.blocked).toBe(true))
    await act(async () => {})
    expect(line()).toBeNull()
    expect(held.guided).toBe(true)
    // With one agent ready the guide goes, and the line speaks for this one.
    act(() => emit(ready("pi")))
    rerender(wrap(<Surface welcome />))
    expect(line()).not.toBeNull()
    expect(held.guided).toBe(false)
  })

  it("connects once the source becomes ready", async () => {
    render(wrap(<Surface />))
    await waitFor(() => expect(line()).not.toBeNull())
    expect(onReady).not.toHaveBeenCalled()
    act(() => emit(ready("codex")))
    expect(line()).toBeNull()
    expect(onReady).toHaveBeenCalledTimes(1)
  })

  it("stays put while the agent is looked at again", async () => {
    api.listAgentReadiness.mockResolvedValue([TOO_OLD])
    render(wrap(<Surface />))
    await waitFor(() => expect(line()).toHaveTextContent("is too old"))
    act(() =>
      emit({ ...TOO_OLD, launch: { type: "checking" }, fix: undefined })
    )
    expect(line()).toHaveTextContent("is too old")
    expect(held.blocked).toBe(true)
    act(() => emit(ready("codex")))
    expect(line()).toBeNull()
    expect(onReady).toHaveBeenCalledTimes(1)
  })

  it("doesn't take a switch to a ready source for a recovery", async () => {
    api.listAgentReadiness.mockResolvedValue([
      needsSignIn("codex"),
      ready("codex@work"),
    ])
    const { rerender } = render(wrap(<Surface />))
    await waitFor(() => expect(line()).not.toBeNull())
    rerender(wrap(<Surface instance="codex@work" />))
    expect(line()).toBeNull()
    expect(onReady).not.toHaveBeenCalled()
  })
})

describe("a folder the user didn't trust", () => {
  const DECLINED = "the folder /repo is not trusted"

  it("is told with a way to be asked again", async () => {
    const user = userEvent.setup()
    render(wrap(<TrustSurface connectError={DECLINED} />))
    expect(screen.getByRole("status")).toHaveTextContent(
      "Codex didn't start: you chose not to trust this folder (/repo)."
    )
    expect(api.reconnect).not.toHaveBeenCalled()
    await user.click(screen.getByRole("button", { name: "Ask again" }))
    expect(api.reconnect).toHaveBeenCalledExactlyOnceWith("tab-1")
  })

  it("is told in the connection's own error too", () => {
    render(
      wrap(
        <TrustSurface
          error="Codex didn't start."
          errorCode="workspace_trust_declined"
        />
      )
    )
    expect(screen.getByRole("status")).toHaveTextContent("Codex didn't start.")
  })

  it("says nothing of any other error, or once the agent answers", () => {
    const { container, rerender } = render(
      wrap(
        <TrustSurface
          error="boom"
          errorCode="process_exited"
          connectError="spawn failed"
        />
      )
    )
    expect(container).toBeEmptyDOMElement()
    rerender(wrap(<TrustSurface connectError={DECLINED} answering />))
    expect(container).toBeEmptyDOMElement()
  })
})
