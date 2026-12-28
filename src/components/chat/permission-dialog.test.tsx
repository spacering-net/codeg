import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, describe, expect, it, vi } from "vitest"

import { PermissionDialog } from "./permission-dialog"
import enMessages from "@/i18n/messages/en.json"
import type { AgentRequest, Item, RequestAnswer } from "@/lib/agent-contract"
import type { ApprovalRequest } from "@/lib/permission-request"
import { decorPartOf } from "@/lib/theme-decor/test-parts"

const h = vi.hoisted(() => ({
  items: new Map<string, unknown>(),
}))

// MessageResponse (Streamdown) pulls in async Shiki highlighting and the
// link-safety hook: stub it to a sentinel that echoes its source, so a test
// can see the agent's text routed through the Markdown renderer.
vi.mock("@/components/ai-elements/message", () => ({
  MessageResponse: ({ children }: { children: string }) => (
    <div data-testid="markdown-response">{children}</div>
  ),
}))
vi.mock("@/components/ai-elements/code-block", () => ({
  CodeBlock: ({ code }: { code: string }) => (
    <pre data-testid="code-block">{code}</pre>
  ),
}))
vi.mock("@/components/diff/unified-diff-preview", () => ({
  UnifiedDiffPreview: ({ diffText }: { diffText: string }) => (
    <pre data-testid="diff">{diffText}</pre>
  ),
}))
// The tool call an approval is about is read from the transcript.
vi.mock("@/stores/conversation-runtime/store", () => ({
  useConversationRuntimeStore: (select: (state: unknown) => unknown) =>
    select({}),
}))
vi.mock("@/stores/conversation-runtime/selectors", () => ({
  selectTranscriptItem: (
    _state: unknown,
    _conversationId: number,
    id: string
  ) => h.items.get(id) ?? null,
}))

afterEach(() => {
  h.items.clear()
})

function renderWithIntl(ui: React.ReactElement) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )
}

const OPTIONS: ApprovalRequest["options"] = [
  {
    option_id: "allow",
    label: "Allow once",
    intent: { action: "allow", scope: "once" },
  },
  {
    option_id: "reject",
    label: "Reject",
    intent: { action: "reject", scope: "once" },
  },
]

function approval(overrides: Partial<ApprovalRequest> = {}): ApprovalRequest {
  return {
    request_id: "req-1",
    response_route: "live",
    type: "approval",
    subject: "tool",
    title: "Run unit tests",
    options: OPTIONS,
    ...overrides,
  }
}

/** A responder whose promise the test settles. */
function deferredResponder() {
  let resolve: (value: unknown) => void = () => {}
  let reject: (reason: unknown) => void = () => {}
  const onRespond = vi.fn<(answer: RequestAnswer) => Promise<unknown>>(
    () =>
      new Promise((res, rej) => {
        resolve = res
        reject = rej
      })
  )
  return {
    onRespond,
    resolve: (value: unknown) => act(async () => resolve(value)),
    reject: (reason: unknown) => act(async () => reject(reason)),
  }
}

const isEmphasised = (name: string) =>
  screen.getByRole("button", { name }).className.includes("bg-primary")

describe("PermissionDialog", () => {
  it("renders nothing without a request", () => {
    const { container } = renderWithIntl(
      <PermissionDialog request={null} onRespond={() => {}} />
    )
    expect(container.firstChild).toBeNull()
  })

  it("shows the title and answers with the option the user picked", () => {
    const onRespond = vi.fn()
    renderWithIntl(
      <PermissionDialog request={approval()} onRespond={onRespond} />
    )
    expect(
      decorPartOf(screen.getByText("Run unit tests"), "notice")
    ).not.toBeNull()
    expect(
      screen.getByText("Agent requests permission to continue this turn.")
    ).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "Allow once" }))
    expect(onRespond).toHaveBeenCalledWith({
      type: "option",
      option_id: "allow",
    })
  })

  it("accents every option but a rejection", () => {
    renderWithIntl(
      <PermissionDialog request={approval()} onRespond={() => {}} />
    )
    expect(isEmphasised("Allow once")).toBe(true)
    expect(isEmphasised("Reject")).toBe(false)
  })

  it("adds a decline when the agent offers no rejection of its own", () => {
    const onRespond = vi.fn()
    renderWithIntl(
      <PermissionDialog
        request={approval({ options: [OPTIONS[0]] })}
        onRespond={onRespond}
      />
    )
    fireEvent.click(screen.getByRole("button", { name: "Decline" }))
    expect(onRespond).toHaveBeenCalledWith({ type: "decline" })
  })

  it("adds no decline beside the agent's own rejection", () => {
    renderWithIntl(
      <PermissionDialog request={approval()} onRespond={() => {}} />
    )
    expect(
      screen.queryByRole("button", { name: "Decline" })
    ).not.toBeInTheDocument()
  })

  it("localises an agent's hardcoded approval labels, keeping the ids it answers with", () => {
    // `deepseek-acp` hardcodes its approval buttons in Simplified Chinese.
    const onRespond = vi.fn()
    renderWithIntl(
      <PermissionDialog
        request={approval({
          options: [
            {
              option_id: "allow-once",
              label: "允许本次",
              intent: { action: "allow", scope: "once" },
            },
            {
              option_id: "reject-once",
              label: "拒绝",
              intent: { action: "reject", scope: "once" },
            },
          ],
        })}
        onRespond={onRespond}
        agentType="deepseek"
      />
    )
    fireEvent.click(screen.getByRole("button", { name: "Allow once" }))
    expect(screen.queryByText("允许本次")).not.toBeInTheDocument()
    expect(onRespond).toHaveBeenCalledWith({
      type: "option",
      option_id: "allow-once",
    })
  })

  it("shows how many approvals wait behind this one", () => {
    const { rerender } = renderWithIntl(
      <PermissionDialog request={approval()} onRespond={() => {}} queued={3} />
    )
    expect(screen.getByText("+3 waiting")).toBeInTheDocument()
    rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <PermissionDialog request={approval()} onRespond={() => {}} />
      </NextIntlClientProvider>
    )
    expect(screen.queryByText(/waiting/)).not.toBeInTheDocument()
  })

  it("shows the agent's reason through the Markdown renderer", () => {
    renderWithIntl(
      <PermissionDialog
        request={approval({ detail: "The migration renames a column." })}
        onRespond={() => {}}
      />
    )
    expect(screen.getByTestId("markdown-response")).toHaveTextContent(
      "The migration renames a column."
    )
  })

  it("lists a hooks approval's entries and the folder it is for", () => {
    renderWithIntl(
      <PermissionDialog
        request={approval({
          subject: "hooks",
          title: "Run this folder's hooks?",
          path: "/work/api",
          entries: ["PreToolUse: ./scripts/check.sh", "Stop: make lint"],
        })}
        onRespond={() => {}}
      />
    )
    expect(screen.getByText("/work/api")).toBeInTheDocument()
    expect(
      screen.getByText("PreToolUse: ./scripts/check.sh")
    ).toBeInTheDocument()
    expect(screen.getByText("Stop: make lint")).toBeInTheDocument()
    // Not a tool call: no tool subtitle.
    expect(
      screen.queryByText("Agent requests permission to continue this turn.")
    ).not.toBeInTheDocument()
  })

  it("shows a workspace-trust approval's folder and what it would run", () => {
    renderWithIntl(
      <PermissionDialog
        request={approval({
          subject: "workspace_trust",
          title: "Trust this folder?",
          path: "/work/new-repo",
          detail: "It has project settings that run commands.",
        })}
        onRespond={() => {}}
      />
    )
    expect(screen.getByText("Trust this folder?")).toBeInTheDocument()
    expect(screen.getByText("/work/new-repo")).toBeInTheDocument()
    expect(screen.getByTestId("markdown-response")).toHaveTextContent(
      "It has project settings that run commands."
    )
  })

  it("shows the command of the tool call it is about", () => {
    h.items.set("call-1", {
      id: "call-1",
      status: "pending",
      type: "tool_call",
      name: "Bash",
      canonical: "shell",
      input: { command: "pnpm test", cwd: "/repo" },
    } as Item)
    renderWithIntl(
      <PermissionDialog
        request={approval({ item_id: "call-1" })}
        conversationId={7}
        onRespond={() => {}}
      />
    )
    expect(screen.getByTestId("code-block")).toHaveTextContent("pnpm test")
  })

  it("names a delete riding along with a diffed update", () => {
    h.items.set("call-2", {
      id: "call-2",
      status: "pending",
      type: "tool_call",
      name: "apply_patch",
      canonical: "edit",
      changes: [
        { op: "update", path: "a.ts", old: "one\n", new: "two\n" },
        { op: "delete", path: "src/keep-me.ts" },
        { op: "move", path: "new/b.ts", from_path: "old/b.ts" },
      ],
    } as Item)
    const { container } = renderWithIntl(
      <PermissionDialog
        request={approval({ item_id: "call-2" })}
        conversationId={7}
        onRespond={() => {}}
      />
    )
    expect(screen.getByTestId("diff")).toHaveTextContent("a.ts")
    const deleted = container.querySelector('[data-file-op="delete"]')
    expect(deleted).toHaveTextContent("Delete")
    expect(deleted).toHaveTextContent("src/keep-me.ts")
    expect(container.querySelector('[data-file-op="move"]')).toHaveTextContent(
      "Move from old/b.ts"
    )
  })

  it("disables its buttons while an answer is out, and for good once it went through", async () => {
    const responder = deferredResponder()
    renderWithIntl(
      <PermissionDialog request={approval()} onRespond={responder.onRespond} />
    )
    fireEvent.click(screen.getByRole("button", { name: "Allow once" }))
    expect(screen.getByRole("button", { name: "Allow once" })).toBeDisabled()
    expect(screen.getByRole("button", { name: "Reject" })).toBeDisabled()
    // A second click while it is out sends nothing.
    fireEvent.click(screen.getByRole("button", { name: "Reject" }))
    expect(responder.onRespond).toHaveBeenCalledTimes(1)

    // Someone else answered first: no error, the card waits to go.
    await responder.resolve("already_resolved")
    expect(screen.getByRole("button", { name: "Allow once" })).toBeDisabled()
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
  })

  it("says so and lets the user try again when the answer fails", async () => {
    const responder = deferredResponder()
    renderWithIntl(
      <PermissionDialog request={approval()} onRespond={responder.onRespond} />
    )
    fireEvent.click(screen.getByRole("button", { name: "Allow once" }))
    await responder.reject(new Error("offline"))
    expect(screen.getByRole("alert")).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: "Allow once" })
    ).not.toBeDisabled()
    fireEvent.click(screen.getByRole("button", { name: "Reject" }))
    expect(responder.onRespond).toHaveBeenCalledTimes(2)
  })

  it("offers only a decline for a request it can't show", () => {
    const onRespond = vi.fn()
    const unknown: AgentRequest = {
      request_id: "req-x",
      response_route: "live",
      type: "unknown",
    }
    renderWithIntl(<PermissionDialog request={unknown} onRespond={onRespond} />)
    expect(
      screen.getByText("The agent is asking for something Codeg can't show")
    ).toBeInTheDocument()
    expect(screen.getAllByRole("button")).toHaveLength(1)
    fireEvent.click(screen.getByRole("button", { name: "Decline" }))
    expect(onRespond).toHaveBeenCalledWith({ type: "decline" })
  })
})
