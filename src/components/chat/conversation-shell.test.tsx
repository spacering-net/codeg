import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import type { ComponentProps } from "react"
import { render, screen } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"

// The shell's own children are not under test: stand each in with a marker.
vi.mock("@/components/chat/chat-input", () => ({
  ChatInput: (props: { nextAgent?: string | null }) => (
    <div data-testid="composer" data-next-agent={String(props.nextAgent)} />
  ),
}))
vi.mock("@/components/chat/chat-width-handles", () => ({
  ChatWidthHandles: () => <div data-testid="width-handles" />,
}))
vi.mock("@/components/chat/composer-status-strips", () => ({
  ComposerStatusStrips: () => null,
}))
vi.mock("@/components/chat/remote-control-strip", () => ({
  RemoteControlStrip: (props: {
    remoteControl: { session_url: string | null }
    onTurnOff?: () => void
    canTurnOff: boolean
  }) => (
    <div
      data-testid="remote-control-strip"
      data-url={String(props.remoteControl.session_url)}
      data-can-turn-off={String(props.canTurnOff)}
      data-has-turn-off={String(props.onTurnOff !== undefined)}
    />
  ),
}))
vi.mock("@/components/chat/connection-blocking-prompts", async () => {
  const { useTranscriptRoot } =
    await import("@/components/ai-elements/markdown-local-image")
  return {
    RequestCard: function RequestCard(props: {
      request: { request_id: string; type: string; subject?: string }
      agentType?: string | null
      queued?: number
    }) {
      const root = useTranscriptRoot()
      const kind =
        props.request.type === "approval" && props.request.subject === "plan"
          ? "plan-approval"
          : props.request.type === "approval"
            ? "permission"
            : props.request.type
      return (
        <div
          data-testid={kind}
          data-request={props.request.request_id}
          data-queued={String(props.queued ?? 0)}
          data-agent={String(props.agentType)}
          data-root={String(root)}
        />
      )
    },
  }
})

import { ConversationShell } from "./conversation-shell"

type ShellProps = ComponentProps<typeof ConversationShell>

function renderShell(extra: Partial<ShellProps> = {}) {
  const noop = () => {}
  const props = {
    status: null,
    promptCapabilities: {},
    claudeApiRetry: null,
    onFocus: noop,
    onSend: noop,
    onCancel: noop,
    ...extra,
  } as unknown as ShellProps
  return render(
    <ConversationShell {...props}>
      <div data-testid="transcript" />
    </ConversationShell>
  )
}

/** The shell's root: the transcript's host is its child. */
const shellRoot = () =>
  screen.getByTestId("transcript").parentElement!.parentElement!

describe("ConversationShell chat-width handles", () => {
  it("has neither handles nor a gutter by default (canvas cards)", () => {
    renderShell()
    expect(screen.queryByTestId("width-handles")).toBeNull()
    expect(shellRoot().style.getPropertyValue("--chat-gutter")).toBe("")
    // Nor the container that trims the column's own padding when narrow: with
    // no gutter behind it, a phone's text and composer would touch the edge.
    expect(shellRoot()).not.toHaveClass("@container/chat-shell")
  })

  it("adds the handles and the window-edge gutter when resizable", () => {
    renderShell({ resizableWidth: true })
    expect(screen.getByTestId("width-handles")).toBeInTheDocument()
    // Mounted beside the transcript, in a positioned host spanning it.
    const host = screen.getByTestId("transcript").parentElement!
    expect(host).toContainElement(screen.getByTestId("width-handles"))
    expect(host).toHaveClass("relative")
    expect(shellRoot().style.getPropertyValue("--chat-gutter")).toBe("12px")
    expect(shellRoot()).toHaveClass("@container/chat-shell")
  })
})

describe("who turns the handles on", () => {
  const read = (path: string) =>
    readFileSync(resolve(process.cwd(), path), "utf8")

  it("is the conversation tab, not the zoomable canvas card", () => {
    // Canvas cards render the shell under the board's scale transform, where
    // the handles' pointer maths would be off by the zoom factor.
    // On everywhere but the phone UI, which has no width to drag: a literal
    // `resizableWidth={false}` must not pass.
    expect(
      read("src/components/conversations/conversation-detail-panel.tsx")
    ).toMatch(
      /<ConversationShell\s+(?:\/\/[^\n]*\n\s*)*resizableWidth=\{!mobileUi\}/
    )
    expect(
      read("src/components/canvas/canvas-conversation-surface.tsx")
    ).not.toContain("resizableWidth")
  })
})

describe("ConversationShell Remote Control strip", () => {
  it("shows Claude Code's Remote Control while it is on", () => {
    renderShell()
    expect(screen.queryByTestId("remote-control-strip")).toBeNull()

    renderShell({
      status: "connected",
      remoteControl: { session_url: "https://claude.ai/code/session_01" },
      onRemoteControlOff: () => {},
    })
    const strip = screen.getByTestId("remote-control-strip")
    expect(strip).toHaveAttribute(
      "data-url",
      "https://claude.ai/code/session_01"
    )
    expect(strip).toHaveAttribute("data-has-turn-off", "true")
    expect(strip).toHaveAttribute("data-can-turn-off", "true")
  })

  it("lets it be turned off only between turns", () => {
    // The adapter refuses `/remote-control off` while Claude is working.
    renderShell({
      status: "prompting",
      remoteControl: { session_url: null },
      onRemoteControlOff: () => {},
    })
    expect(screen.getByTestId("remote-control-strip")).toHaveAttribute(
      "data-can-turn-off",
      "false"
    )
  })
})

const approval = (id: string, subject = "tool") =>
  ({
    request_id: id,
    response_route: "live",
    type: "approval",
    subject,
    title: "Run command?",
    options: [],
  }) as const

const question = (id: string, options: { label: string }[]) =>
  ({
    request_id: id,
    response_route: "live",
    type: "question",
    questions: [
      {
        id: "q1",
        question: "Which?",
        header: "Q",
        multi_select: false,
        options,
      },
    ],
  }) as const

describe("ConversationShell cards below the transcript", () => {
  it("resolve local images against the conversation's folder", () => {
    // Outside the transcript's own image scope, but the same agent wrote
    // them: a plan or a permission request names images as a reply does.
    renderShell({
      defaultPath: "/repo",
      requests: [approval("r1"), approval("p1", "plan")] as never,
    })
    expect(screen.getByTestId("permission")).toHaveAttribute(
      "data-root",
      "/repo"
    )
    expect(screen.getByTestId("plan-approval")).toHaveAttribute(
      "data-root",
      "/repo"
    )
  })

  it("are the session's agent's, whichever the next message goes to", () => {
    renderShell({
      agentType: "claude_code",
      nextAgent: "codex",
      requests: [approval("r1")] as never,
    })
    expect(screen.getByTestId("permission")).toHaveAttribute(
      "data-agent",
      "claude_code"
    )
    expect(screen.getByTestId("composer")).toHaveAttribute(
      "data-next-agent",
      "codex"
    )
  })

  it("renders nothing without open requests", () => {
    renderShell({ requests: [] })
    expect(screen.queryByTestId("permission")).toBeNull()
    expect(screen.queryByTestId("plan-approval")).toBeNull()
    expect(screen.queryByTestId("question")).toBeNull()
  })

  it("shows the oldest approval with the rest counted on it", () => {
    renderShell({
      requests: [approval("r1"), approval("r2"), approval("r3")] as never,
    })
    const cards = screen.getAllByTestId("permission")
    expect(cards).toHaveLength(1)
    expect(cards[0]).toHaveAttribute("data-request", "r1")
    expect(cards[0]).toHaveAttribute("data-queued", "2")
  })

  it("keeps a request that outlives its turn listed beside the rest", () => {
    renderShell({
      requests: [
        { ...approval("bg"), outlives_turn: true },
        question("q", [{ label: "A" }]),
      ] as never,
    })
    expect(screen.getByTestId("permission")).toHaveAttribute(
      "data-request",
      "bg"
    )
    expect(screen.getByTestId("question")).toHaveAttribute("data-request", "q")
  })
})
