import { describe, expect, it } from "vitest"

import {
  EXT_ERROR_CODES,
  ExtensionCallError,
  extErrorOf,
  extErrorReason,
  isExtError,
  isExtensionsDisabledError,
  isExtensionsUnsupportedError,
  unwrapCallOutcome,
} from "./errors"
import {
  appCommandError,
  extensionsDisabledError,
  unsupportedCommandError,
} from "./mock-transport"

describe("extension errors", () => {
  it("reads the extension error out of an AppCommandError's detail", () => {
    const error = appCommandError("already_exists", "conflict", {
      code: EXT_ERROR_CODES.conflict,
      message: "settings changed",
    })
    expect(extErrorOf(error)).toEqual({
      code: -32003,
      message: "settings changed",
    })
    expect(isExtError(error, "conflict")).toBe(true)
    expect(isExtError(error, "notFound")).toBe(false)
  })

  it("answers null when there is no extension error", () => {
    expect(extErrorOf("Command x not found")).toBeNull()
    expect(
      extErrorOf({ code: "network_error", message: "HTTP 500" })
    ).toBeNull()
    expect(extErrorOf(appCommandError("invalid_input", "bad"))).toBeNull()
    expect(
      extErrorOf({ code: "invalid_input", message: "bad", detail: "not json" })
    ).toBeNull()
  })

  it("recognizes the switch-off rejection", () => {
    expect(isExtensionsDisabledError(extensionsDisabledError())).toBe(true)
    expect(
      isExtensionsDisabledError(
        appCommandError("task_execution_failed", "down", {
          code: EXT_ERROR_CODES.unavailable,
          message: "down",
        })
      )
    ).toBe(false)
  })

  it("recognizes a backend without extension commands in every transport", () => {
    for (const mode of ["tauri", "web", "remote"] as const) {
      expect(
        isExtensionsUnsupportedError(
          unsupportedCommandError("extensions_list", mode)
        )
      ).toBe(true)
    }
    expect(isExtensionsUnsupportedError(extensionsDisabledError())).toBe(false)
  })

  it("reads why an install confirmation was refused", () => {
    const error = appCommandError("configuration_invalid", "expired", {
      code: EXT_ERROR_CODES.invalidState,
      message: "expired",
      data: { reason: "previewExpired" },
    })
    expect(extErrorReason(error)).toBe("previewExpired")
    expect(extErrorReason(extensionsDisabledError())).toBeNull()
  })

  it("unwraps a call outcome", () => {
    expect(unwrapCallOutcome({ kind: "ok", value: { rows: 3 } })).toEqual({
      rows: 3,
    })
    const failure = { code: -32005, message: "timed out" }
    expect(() => unwrapCallOutcome({ kind: "error", error: failure })).toThrow(
      ExtensionCallError
    )
  })
})
