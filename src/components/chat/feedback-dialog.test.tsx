import { cleanup, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import {
  DEFAULT_SHORTCUTS,
  writeShortcutSettings,
} from "@/lib/keyboard-shortcuts"
import { FeedbackDialog } from "./feedback-dialog"

beforeEach(() => window.localStorage.clear())
afterEach(cleanup)

it("follows the send and newline shortcuts from settings", async () => {
  writeShortcutSettings({
    ...DEFAULT_SHORTCUTS,
    send_message: "mod+enter",
    newline_in_message: "enter",
  })
  const onSubmit = vi.fn()
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <FeedbackDialog open onOpenChange={() => {}} onSubmit={onSubmit} />
    </NextIntlClientProvider>
  )
  const user = userEvent.setup()
  const note = screen.getByRole("textbox")
  await user.type(note, "first{Enter}second")
  expect(note).toHaveValue("first\nsecond")
  expect(onSubmit).not.toHaveBeenCalled()

  await user.keyboard("{Control>}{Enter}{/Control}")
  expect(onSubmit).toHaveBeenCalledWith("first\nsecond")
})
