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
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type { ConversationSearchStatus } from "@/lib/api/conversation-search"

const getStatus = vi.fn<() => Promise<ConversationSearchStatus>>()
const setEnabled =
  vi.fn<(enabled: boolean) => Promise<ConversationSearchStatus>>()
const toastError = vi.fn()
/** What the page gave `subscribe`: another window's change comes in here. */
let tell: ((status: ConversationSearchStatus) => void) | null = null
let reconnect: (() => void) | null = null

vi.mock("@/lib/api/conversation-search", () => ({
  CONVERSATION_SEARCH_STATUS_EVENT: "conversation-search://status",
  getConversationSearchStatus: () => getStatus(),
  setConversationSearchEnabled: (enabled: boolean) => setEnabled(enabled),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: async (event: string, handler: typeof tell) => {
    if (event === "conversation-search://status") tell = handler
    return () => {
      tell = null
    }
  },
  onTransportReconnect: (callback: () => void) => {
    reconnect = callback
    return () => {
      reconnect = null
    }
  },
}))
vi.mock("sonner", () => ({ toast: { error: (m: string) => toastError(m) } }))

import { ConversationSearchSetting } from "./conversation-search-setting"

const TEXT = enMessages.ConversationSearch.settings

function status(
  over: Partial<ConversationSearchStatus> = {}
): ConversationSearchStatus {
  return { enabled: true, building: false, done: 900, total: 900, ...over }
}

function mount(phone = false) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {phone ? (
        <MobileUiProvider>
          <ConversationSearchSetting />
        </MobileUiProvider>
      ) : (
        <ConversationSearchSetting />
      )}
    </NextIntlClientProvider>
  )
}

const findSwitch = () => screen.findByRole("switch", { name: TEXT.title })

/** Clicks the switch off and answers with the question that comes up. */
async function askToTurnOff() {
  fireEvent.click(await findSwitch())
  return within(await screen.findByRole("alertdialog"))
}

/** An answer that comes when the test says so. */
function held<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((done) => {
    resolve = done
  })
  return { promise, resolve }
}

beforeEach(() => {
  getStatus.mockReset()
  getStatus.mockResolvedValue(status())
  setEnabled.mockReset()
  setEnabled.mockImplementation(async (enabled) =>
    status({ enabled, building: enabled, done: 0 })
  )
  toastError.mockClear()
  tell = null
  reconnect = null
})
afterEach(() => cleanup())

describe.each([
  ["on the desktop", false],
  ["in the phone UI", true],
])("ConversationSearchSetting %s", (_where, phone) => {
  it("shows what the backend has, with no progress once it is read", async () => {
    mount(phone)

    const toggle = await findSwitch()
    expect(toggle).toHaveAttribute("data-state", "checked")
    expect(toggle).toBeEnabled()
    expect(screen.getByText(TEXT.description)).toBeInTheDocument()
    expect(screen.queryByText(/\d+ \/ \d+/)).toBeNull()
  })

  it("asks before it turns off", async () => {
    mount(phone)

    const question = await askToTurnOff()
    expect(question.getByText(TEXT.confirm.title)).toBeInTheDocument()
    expect(question.getByText(TEXT.confirm.description)).toBeInTheDocument()
    expect(setEnabled).not.toHaveBeenCalled()
  })
})

describe("ConversationSearchSetting", () => {
  it("shows how far it has read until it is done", async () => {
    getStatus.mockResolvedValue(status({ building: true, done: 320 }))
    mount()

    expect(await screen.findByText(/320 \/ 900/)).toBeInTheDocument()

    act(() => tell!(status({ building: true, done: 640 })))
    expect(screen.getByText(/640 \/ 900/)).toBeInTheDocument()

    act(() => tell!(status()))
    expect(screen.queryByText(/\/ 900/)).toBeNull()
  })

  it("stays on when the question is cancelled", async () => {
    mount()

    const question = await askToTurnOff()
    fireEvent.click(question.getByRole("button", { name: TEXT.confirm.cancel }))

    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
    expect(await findSwitch()).toHaveAttribute("data-state", "checked")
    expect(setEnabled).not.toHaveBeenCalled()
  })

  it("turns off once when the question is confirmed", async () => {
    mount()

    const question = await askToTurnOff()
    fireEvent.click(
      question.getByRole("button", { name: TEXT.confirm.turnOff })
    )

    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
    const toggle = await findSwitch()
    await waitFor(() => expect(toggle).toBeEnabled())
    expect(toggle).toHaveAttribute("data-state", "unchecked")
    expect(setEnabled.mock.calls).toEqual([[false]])
    expect(toastError).not.toHaveBeenCalled()
  })

  it("turns on without a question, and says how far it is", async () => {
    getStatus.mockResolvedValue(status({ enabled: false, done: 0, total: 0 }))
    mount()

    const toggle = await findSwitch()
    expect(toggle).toHaveAttribute("data-state", "unchecked")
    fireEvent.click(toggle)

    expect(await screen.findByText(/0 \/ 900/)).toBeInTheDocument()
    expect(screen.queryByRole("alertdialog")).toBeNull()
    expect(toggle).toHaveAttribute("data-state", "checked")
    expect(setEnabled.mock.calls).toEqual([[true]])
  })

  it("goes back on when it could not be turned off", async () => {
    setEnabled.mockRejectedValue(new Error("db locked"))
    mount()

    const question = await askToTurnOff()
    fireEvent.click(
      question.getByRole("button", { name: TEXT.confirm.turnOff })
    )

    await waitFor(() =>
      expect(toastError).toHaveBeenCalledWith(
        TEXT.saveFailed.replace("{message}", "db locked")
      )
    )
    const toggle = await findSwitch()
    await waitFor(() => expect(toggle).toBeEnabled())
    expect(toggle).toHaveAttribute("data-state", "checked")
  })

  it("keeps what was told while the save was answered", async () => {
    getStatus.mockResolvedValue(status({ enabled: false, done: 0 }))
    const answer = held<ConversationSearchStatus>()
    setEnabled.mockReturnValue(answer.promise)
    mount()

    const toggle = await findSwitch()
    fireEvent.click(toggle)
    // All read before the answer, which still says it reads, is here.
    act(() => tell!(status()))
    await act(async () => answer.resolve(status({ building: true, done: 0 })))

    expect(toggle).toHaveAttribute("data-state", "checked")
    expect(toggle).toBeEnabled()
    expect(screen.queryByText(/\/ 900/)).toBeNull()
  })

  it("follows a change made in another window", async () => {
    mount()

    const toggle = await findSwitch()
    act(() => tell!(status({ enabled: false, done: 0, total: 0 })))
    expect(toggle).toHaveAttribute("data-state", "unchecked")

    act(() => tell!(status()))
    expect(toggle).toHaveAttribute("data-state", "checked")
    expect(setEnabled).not.toHaveBeenCalled()
  })

  it("does not let a slow read undo a change told since", async () => {
    const answer = held<ConversationSearchStatus>()
    getStatus.mockReturnValue(answer.promise)
    mount()

    await waitFor(() => expect(getStatus).toHaveBeenCalled())
    act(() => tell!(status({ enabled: false })))
    await act(async () => answer.resolve(status()))

    expect(await findSwitch()).toHaveAttribute("data-state", "unchecked")
  })

  it("reads again after a reconnect", async () => {
    mount()
    const toggle = await findSwitch()

    getStatus.mockResolvedValue(status({ enabled: false }))
    act(() => reconnect!())

    await waitFor(() =>
      expect(toggle).toHaveAttribute("data-state", "unchecked")
    )
  })

  it.each([
    [
      "a browser",
      {
        code: "not_implemented",
        message:
          "API endpoint 'conversation_search_status' is not available in web mode",
      },
    ],
    [
      "a remote workspace window",
      {
        code: "network_error",
        message: "Remote returned HTTP 501 Not Implemented",
      },
    ],
  ])("is left out on an older server, from %s", async (_from, refusal) => {
    getStatus.mockRejectedValue(refusal)
    const { container } = mount()

    await waitFor(() => expect(getStatus).toHaveBeenCalled())
    await act(async () => {})
    expect(container).toBeEmptyDOMElement()
  })

  it("says so when it cannot be read, and cannot be switched", async () => {
    const logged = vi.spyOn(console, "error").mockImplementation(() => {})
    getStatus.mockRejectedValue(new Error("backend unreachable"))
    mount()

    expect(await screen.findByRole("alert")).toHaveTextContent(
      TEXT.loadFailed.replace("{message}", "backend unreachable")
    )
    const toggle = await findSwitch()
    expect(toggle).toBeDisabled()
    fireEvent.click(toggle)
    expect(screen.queryByRole("alertdialog")).toBeNull()

    // The next word from the backend puts it right.
    act(() => tell!(status()))
    expect(screen.queryByRole("alert")).toBeNull()
    expect(toggle).toBeEnabled()
    logged.mockRestore()
  })
})
