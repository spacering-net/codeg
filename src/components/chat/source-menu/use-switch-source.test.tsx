import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { useEffect } from "react"
import { afterEach, beforeEach, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"

import { useSwitchSource, type SwitchSource } from "./use-switch-source"

const h = vi.hoisted(() => ({
  switchTo: vi.fn(),
  toast: { error: vi.fn() },
}))

vi.mock("sonner", () => ({ toast: h.toast }))
vi.mock("@/stores/conversation-source-store", () => ({
  switchConversationSource: h.switchTo,
}))
vi.mock("./source-model-dialog", () => ({
  SourceModelDialog: ({
    onPicked,
    onClose,
  }: {
    onPicked: (model: string) => void
    onClose: () => void
  }) => (
    <>
      <button type="button" onClick={() => onPicked("glm-5.2")}>
        this model
      </button>
      <button type="button" onClick={onClose}>
        none
      </button>
    </>
  ),
}))

let switcher: SwitchSource
function Surface() {
  const answer = useSwitchSource(5)
  useEffect(() => {
    switcher = answer
  })
  return answer.dialogs
}

const HOME = { instance: "codex@home", same_model: true }
const BUSY = {
  code: "source_busy",
  message: "busy",
  params: { tasks: ["pnpm dev"] },
}

const told = vi.fn<(went: boolean) => void>()
const pick = (option: Parameters<SwitchSource["pick"]>[0]) =>
  act(async () => void switcher.pick(option).then(told))
const press = (name: string) =>
  act(async () => {
    fireEvent.click(screen.getByRole("button", { name }))
  })

beforeEach(() => {
  told.mockReset()
  h.toast.error.mockReset()
  h.switchTo.mockReset().mockResolvedValue({ instance: HOME.instance })
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <Surface />
    </NextIntlClientProvider>
  )
})
afterEach(() => cleanup())

it("answers whether it went", async () => {
  await pick(HOME)
  expect(told).toHaveBeenCalledExactlyOnceWith(true)

  h.switchTo.mockRejectedValue(new Error("offline"))
  await pick(HOME)
  expect(told).toHaveBeenLastCalledWith(false)
  expect(h.toast.error).toHaveBeenCalledTimes(1)
})

it("answers once the model was picked, or wasn't", async () => {
  await pick({ instance: HOME.instance })
  expect(told).not.toHaveBeenCalled()
  await press("none")
  expect(told).toHaveBeenCalledExactlyOnceWith(false)
  expect(h.switchTo).not.toHaveBeenCalled()

  await pick({ instance: HOME.instance })
  await press("this model")
  expect(told).toHaveBeenLastCalledWith(true)
  expect(h.switchTo).toHaveBeenCalledTimes(1)
})

it("answers once the work in the background was stopped, or wasn't", async () => {
  h.switchTo.mockRejectedValueOnce(BUSY)
  await pick(HOME)
  expect(told).not.toHaveBeenCalled()
  await press("Cancel")
  expect(told).toHaveBeenCalledExactlyOnceWith(false)

  h.switchTo.mockRejectedValueOnce(BUSY)
  await pick(HOME)
  await press("Stop and switch")
  expect(told).toHaveBeenCalledTimes(2)
  expect(told).toHaveBeenLastCalledWith(true)
  expect(h.toast.error).not.toHaveBeenCalled()
})

it("answers the one before that it was given up for another", async () => {
  await pick({ instance: HOME.instance })
  await pick(HOME)
  expect(told.mock.calls).toEqual([[false], [true]])
})
