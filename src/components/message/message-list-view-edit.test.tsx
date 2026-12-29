/**
 * Editing a message already sent and sending it again: held back while the
 * link to the server is down, and following the send / newline shortcuts, like
 * the composer.
 *
 * Renders the real `MessageListView` against the runtime store, with the
 * virtual list replaced by a plain one.
 */
import { cleanup, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import {
  DEFAULT_SHORTCUTS,
  writeShortcutSettings,
} from "@/lib/keyboard-shortcuts"
import { resetConversationRuntimeStore } from "@/stores/conversation-runtime-store"
import {
  fixtureTranscript,
  replyItem,
  runtimeSession,
  seedRuntimeSessions,
  userItem,
} from "./__fixtures__/runtime-session"
import type { ThreadRenderItem } from "./message-list-view"

const link = vi.hoisted(() => ({ down: false }))

vi.mock("@/hooks/use-web-link", () => ({ useWebLinkDown: () => link.down }))
// No assistants' roster read here: whether a reply can be checked (10.3)
// is not what this file is about.
vi.mock("@/stores/personal-agent-roster-store", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/stores/personal-agent-roster-store")
  >()),
  useRoster: () => null,
}))
vi.mock("@/lib/api", () => ({
  getFolderConversation: vi.fn(() => new Promise(() => {})),
  readFileBase64: vi.fn(),
  readWorkspaceFileBase64: vi.fn(),
}))
vi.mock("@/components/message/virtualized-message-thread", () => ({
  VirtualizedMessageThread: ({
    items,
    renderItem,
  }: {
    items: ThreadRenderItem[]
    renderItem: (item: ThreadRenderItem, index: number) => ReactNode
  }) => (
    <>
      {items.map((item, index) => (
        <div key={index}>{renderItem(item, index)}</div>
      ))}
    </>
  ),
}))
vi.mock("@/components/ai-elements/message-thread", () => ({
  MessageThread: ({ children }: { children: ReactNode }) => (
    <div>{children}</div>
  ),
  MessageThreadScrollButton: () => null,
}))
vi.mock("use-stick-to-bottom", () => ({
  useStickToBottomContext: () => ({ scrollToBottom: () => {} }),
}))
vi.mock("@/components/chat/agent-plan-overlay", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/components/chat/agent-plan-overlay")
  >()),
  AgentPlanOverlay: () => null,
}))
vi.mock("@/components/chat/sub-agent-overlay", () => ({
  SubAgentOverlay: () => null,
}))
vi.mock("@/components/message/session-viewer-host", () => ({
  SessionViewerHost: ({ children }: { children: ReactNode }) => <>{children}</>,
}))
vi.mock("@/components/message/selection-action-bubble", () => ({
  SelectionActionBubble: () => null,
}))
vi.mock("@/components/message/use-transcript-known-invocations", () => ({
  useTranscriptKnownInvocations: () => null,
}))
vi.mock("@/hooks/use-model-labels", () => ({
  useModelLabels: () => (id: string | null | undefined) => id ?? null,
}))
vi.mock("@/hooks/use-appearance", () => ({
  useChatAnimationsEnabled: () => false,
}))
vi.mock("@/contexts/workspace-context", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/contexts/workspace-context")>()),
  useWorkspaceActions: () => ({ openFilePreview: vi.fn() }),
}))
vi.mock("@/lib/browser/use-page-handoff-name", () => ({
  usePageHandoffName: () => "page",
}))

import { MessageListView } from "./message-list-view"

const CID = 43

function seed(): void {
  seedRuntimeSessions(
    runtimeSession(CID, {
      externalId: "ext-43",
      transcript: fixtureTranscript(
        [
          { turn_id: "t1", attempt: 1, stop_reason: "end_turn" },
          { turn_id: "t2", attempt: 1, stop_reason: "end_turn" },
        ],
        [
          userItem("u1", "t1", "Hello"),
          replyItem("a1", "t1", "Hi.", "completed"),
          userItem("u2", "t2", "Run the tests"),
        ]
      ),
    })
  )
}

beforeEach(() => {
  link.down = false
  resetConversationRuntimeStore()
  seed()
})
afterEach(cleanup)

describe("MessageListView: editing a sent message", () => {
  const labels = enMessages.Folder.chat.messageList
  const onEdit = vi.fn<
    (turnId: string, text: string, restoreFiles: boolean) => Promise<boolean>
  >(async () => true)

  async function openEditor(restoresFiles = false) {
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageListView
          conversationId={CID}
          imageRoot={null}
          agentType="claude_code"
          availableCommands={[]}
          connStatus="connected"
          onEditUserTurn={onEdit}
          editRestoresFiles={restoresFiles}
        />
      </NextIntlClientProvider>
    )
    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: labels.editMessage }))
    const editor = screen.getByRole("textbox", { name: labels.editMessage })
    await user.type(editor, " again")
    return { user, editor }
  }

  async function startEditing() {
    const { user, editor } = await openEditor()
    await user.keyboard("{Enter}")
    return editor
  }

  beforeEach(() => {
    onEdit.mockClear()
    window.localStorage.clear()
  })

  it("sends the edited text", async () => {
    await startEditing()
    expect(onEdit).toHaveBeenCalledWith("u2", "Run the tests again", false)
    expect(screen.queryByRole("checkbox")).not.toBeInTheDocument()
  })

  it("restores the files, too, only when asked to", async () => {
    const { user } = await openEditor(true)
    const files = screen.getByRole("checkbox", {
      name: labels.editMessageRestoreFiles,
    })
    expect(files).not.toBeChecked()
    await user.click(files)
    await user.click(
      screen.getByRole("button", { name: labels.editMessageSend })
    )
    expect(onEdit).toHaveBeenCalledWith("u2", "Run the tests again", true)
  })

  it("can be written but not sent while the link is down", async () => {
    link.down = true
    const editor = await startEditing()
    expect(editor).toHaveValue("Run the tests again")
    expect(
      screen.getByRole("button", { name: labels.editMessageSend })
    ).toBeDisabled()
    expect(onEdit).not.toHaveBeenCalled()
  })

  it("follows the send and newline shortcuts from settings", async () => {
    writeShortcutSettings({
      ...DEFAULT_SHORTCUTS,
      send_message: "mod+enter",
      newline_in_message: "enter",
    })
    const { user, editor } = await openEditor()
    await user.keyboard("{Enter}please")
    expect(editor).toHaveValue("Run the tests again\nplease")
    await user.keyboard("{Alt>}{Enter}{/Alt}")
    expect(onEdit).not.toHaveBeenCalled()

    await user.keyboard("{Control>}{Enter}{/Control}")
    expect(onEdit).toHaveBeenCalledTimes(1)
    expect(onEdit).toHaveBeenCalledWith(
      "u2",
      "Run the tests again\nplease",
      false
    )
  })
})
