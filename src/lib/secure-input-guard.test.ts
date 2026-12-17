import { describe, expect, it } from "vitest"
import {
  blurActivePasswordInput,
  blurPasswordInputIfFocused,
  installSecureInputGuard,
  isPasswordInput,
} from "./secure-input-guard"

function mountInput(type: string): HTMLInputElement {
  const input = document.createElement("input")
  input.type = type
  document.body.appendChild(input)
  return input
}

describe("secure-input-guard", () => {
  it("identifies password inputs only", () => {
    const password = mountInput("password")
    const text = mountInput("text")
    try {
      expect(isPasswordInput(password)).toBe(true)
      expect(isPasswordInput(text)).toBe(false)
      expect(isPasswordInput(null)).toBe(false)
    } finally {
      password.remove()
      text.remove()
    }
  })

  it("blurs only a focused password input", () => {
    const password = mountInput("password")
    const text = mountInput("text")
    try {
      text.focus()
      expect(document.activeElement).toBe(text)
      expect(blurActivePasswordInput()).toBe(false)
      expect(document.activeElement).toBe(text)

      password.focus()
      expect(document.activeElement).toBe(password)
      expect(blurActivePasswordInput()).toBe(true)
      expect(document.activeElement).not.toBe(password)

      expect(blurPasswordInputIfFocused(password)).toBe(false)
    } finally {
      password.remove()
      text.remove()
    }
  })

  it("blurs active password input on pagehide and form submit only", () => {
    const uninstall = installSecureInputGuard()
    const form = document.createElement("form")
    const password = document.createElement("input")
    password.type = "password"
    const text = document.createElement("input")
    text.type = "text"
    form.appendChild(password)
    form.appendChild(text)
    document.body.appendChild(form)

    try {
      // Window blur and occlusion keep focus, so returning from another app
      // (e.g. after copying a key) can paste straight into the field. WebKit
      // drops secure input on its own when the window resigns key.
      password.focus()
      window.dispatchEvent(new Event("blur"))
      expect(document.activeElement).toBe(password)
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        value: "hidden",
      })
      document.dispatchEvent(new Event("visibilitychange"))
      expect(document.activeElement).toBe(password)

      // pagehide
      window.dispatchEvent(new Event("pagehide"))
      expect(document.activeElement).not.toBe(password)

      // form submit (capture phase before bubbling handlers run)
      password.focus()
      let activeDuringSubmitBubble: Element | null = password
      form.addEventListener("submit", (event) => {
        event.preventDefault()
        activeDuringSubmitBubble = document.activeElement
      })
      form.dispatchEvent(
        new Event("submit", { bubbles: true, cancelable: true })
      )
      expect(activeDuringSubmitBubble).not.toBe(password)

      // non-password input stays focused on pagehide
      text.focus()
      window.dispatchEvent(new Event("pagehide"))
      expect(document.activeElement).toBe(text)

      // cleanup stops listening
      uninstall()
      password.focus()
      window.dispatchEvent(new Event("pagehide"))
      expect(document.activeElement).toBe(password)
    } finally {
      uninstall()
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        value: "visible",
      })
      form.remove()
    }
  })
})
