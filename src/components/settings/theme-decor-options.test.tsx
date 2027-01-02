import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"

const mocks = vi.hoisted(() => ({
  settings: {
    themeHasScene: true,
    themeSceneEnabled: true,
    setThemeSceneEnabled: vi.fn(),
    themeMotion: true,
    setThemeMotion: vi.fn(),
    sceneCovered: false,
  },
  reduced: false,
}))
vi.mock("@/hooks/use-appearance", () => ({
  useThemeDecorSettings: () => mocks.settings,
}))
vi.mock("@/hooks/use-chat-motion", () => ({
  useReducedMotion: () => mocks.reduced,
}))

import { ThemeDecorOptions } from "./theme-decor-options"

const text = enMessages.AppearanceSettings.themeDecor
function show(settings: Partial<typeof mocks.settings> = {}, reduced = false) {
  Object.assign(mocks.settings, settings)
  mocks.reduced = reduced
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ThemeDecorOptions />
    </NextIntlClientProvider>
  )
}
const scene = () => screen.getByRole("switch", { name: text.scene })
const motion = () => screen.getByRole("switch", { name: text.motion })

beforeEach(() => {
  Object.assign(mocks.settings, {
    themeHasScene: true,
    themeSceneEnabled: true,
    themeMotion: true,
    sceneCovered: false,
  })
})

it("is not there for a theme without a scene", () => {
  expect(show({ themeHasScene: false }).container.innerHTML).toBe("")
})

it("turns the scene and the motion off", () => {
  show()
  fireEvent.click(scene())
  expect(mocks.settings.setThemeSceneEnabled).toHaveBeenCalledWith(false)
  fireEvent.click(motion())
  expect(mocks.settings.setThemeMotion).toHaveBeenCalledWith(false)
})

it("has no motion to choose without a scene, and keeps what was chosen", () => {
  show({ themeSceneEnabled: false })
  expect(scene()).toBeEnabled()
  expect(motion()).toBeDisabled()
  expect(motion()).toBeChecked()
  expect(motion()).toHaveAccessibleDescription(text.motionWithoutScene)
})

it("says that the user's own background image is in the scene's place", () => {
  show({ sceneCovered: true })
  expect(scene()).toBeDisabled()
  expect(scene()).toHaveAccessibleDescription(text.sceneCovered)
  expect(motion()).toBeDisabled()
})

it("says that the system asks for less motion", () => {
  show({}, true)
  expect(scene()).toBeEnabled()
  expect(motion()).toBeDisabled()
  expect(motion()).toHaveAccessibleDescription(text.motionReduced)
})
