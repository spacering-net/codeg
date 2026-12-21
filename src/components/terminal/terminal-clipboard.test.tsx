import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"
import { TerminalClipboard } from "./terminal-clipboard"

vi.mock("next-intl", () => ({
  useTranslations: () => (key: string) => key,
}))

function setClipboard(clipboard: Partial<Clipboard> | undefined) {
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: clipboard,
  })
}

function setSecureContext(secure: boolean) {
  Object.defineProperty(window, "isSecureContext", {
    configurable: true,
    value: secure,
  })
}

function renderClipboard(
  overrides: Partial<Parameters<typeof TerminalClipboard>[0]> = {}
) {
  const send = vi.fn<(text: string) => boolean>(() => true)
  const props = {
    getCopyText: () => "line one\nline two",
    preparePaste: () => send,
    focusTerminal: vi.fn(),
    ...overrides,
  }
  render(<TerminalClipboard {...props} />)
  return { send, ...props }
}

afterEach(() => {
  setClipboard(undefined)
  setSecureContext(false)
  Reflect.deleteProperty(document, "execCommand")
})

describe("TerminalClipboard", () => {
  it("writes the whole output to the clipboard in a secure context", async () => {
    setSecureContext(true)
    const writeText = vi.fn(async () => {})
    setClipboard({ writeText })
    renderClipboard()

    fireEvent.click(screen.getByRole("button", { name: "copy" }))
    const dialog = screen.getByRole("dialog", { name: "copyTitle" })
    expect(within(dialog).getByRole("textbox")).toHaveValue(
      "line one\nline two"
    )
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "copy" }))
    })

    expect(writeText).toHaveBeenCalledExactlyOnceWith("line one\nline two")
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("copies only the selected range through the field over HTTP", async () => {
    const execCommand = vi.fn(() => true)
    Object.defineProperty(document, "execCommand", {
      configurable: true,
      value: execCommand,
    })
    renderClipboard()

    fireEvent.click(screen.getByRole("button", { name: "copy" }))
    const dialog = screen.getByRole("dialog", { name: "copyTitle" })
    const field = within(dialog).getByRole("textbox") as HTMLTextAreaElement
    field.setSelectionRange(9, 17)
    let copiedSelection = ""
    execCommand.mockImplementation(() => {
      copiedSelection = field.value.slice(
        field.selectionStart,
        field.selectionEnd
      )
      return true
    })
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "copy" }))
    })

    expect(execCommand).toHaveBeenCalledWith("copy")
    expect(copiedSelection).toBe("line two")
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("keeps the copy dialog open when the browser refuses to copy", async () => {
    Object.defineProperty(document, "execCommand", {
      configurable: true,
      value: () => false,
    })
    renderClipboard()

    fireEvent.click(screen.getByRole("button", { name: "copy" }))
    const dialog = screen.getByRole("dialog", { name: "copyTitle" })
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "copy" }))
    })

    expect(screen.getByRole("dialog", { name: "copyTitle" })).toBeTruthy()
  })

  it("prefills the paste field from the clipboard without sending it", async () => {
    setClipboard({ readText: async () => "echo hi" })
    const { send } = renderClipboard()

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "paste" }))
    })
    const dialog = screen.getByRole("dialog", { name: "pasteTitle" })
    expect(within(dialog).getByRole("textbox")).toHaveValue("echo hi")
    expect(send).not.toHaveBeenCalled()
  })

  it("does not let a late clipboard read overwrite what the user typed", async () => {
    let resolveRead: (text: string) => void = () => {}
    setClipboard({
      readText: () =>
        new Promise<string>((resolve) => {
          resolveRead = resolve
        }),
    })
    renderClipboard()

    fireEvent.click(screen.getByRole("button", { name: "paste" }))
    const field = within(
      screen.getByRole("dialog", { name: "pasteTitle" })
    ).getByRole("textbox")
    fireEvent.change(field, { target: { value: "typed by hand" } })
    await act(async () => resolveRead("from the clipboard"))

    expect(field).toHaveValue("typed by hand")
  })

  it("opens nothing when the terminal cannot take input", () => {
    renderClipboard({ preparePaste: () => null })

    fireEvent.click(screen.getByRole("button", { name: "paste" }))

    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("returns focus to the terminal after a paste is sent", async () => {
    const { send, focusTerminal } = renderClipboard()

    fireEvent.click(screen.getByRole("button", { name: "paste" }))
    const dialog = screen.getByRole("dialog", { name: "pasteTitle" })
    fireEvent.change(within(dialog).getByRole("textbox"), {
      target: { value: "ls" },
    })
    await act(async () => {
      fireEvent.click(
        within(dialog).getByRole("button", { name: "pasteTitle" })
      )
    })

    expect(send).toHaveBeenCalledExactlyOnceWith("ls")
    expect(screen.queryByRole("dialog")).toBeNull()
    // Radix restores focus on a timer after the content unmounts.
    await waitFor(() => expect(focusTerminal).toHaveBeenCalledOnce())
  })

  it("returns focus to the Paste button when the paste is dropped", async () => {
    const { focusTerminal } = renderClipboard({
      preparePaste: () => () => false,
    })

    const trigger = screen.getByRole("button", { name: "paste" })
    fireEvent.click(trigger)
    const dialog = screen.getByRole("dialog", { name: "pasteTitle" })
    fireEvent.change(within(dialog).getByRole("textbox"), {
      target: { value: "ls" },
    })
    await act(async () => {
      fireEvent.click(
        within(dialog).getByRole("button", { name: "pasteTitle" })
      )
    })

    expect(screen.queryByRole("dialog")).toBeNull()
    await waitFor(() => expect(document.activeElement).toBe(trigger))
    expect(focusTerminal).not.toHaveBeenCalled()
  })
})
