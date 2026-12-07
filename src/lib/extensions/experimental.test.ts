import { act, renderHook, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

import {
  getExtensionsEnabled,
  isExtensionsSwitchKnown,
  primeExtensionsEnabled,
  resetExtensionsEnabled,
  saveExtensionsEnabled,
  useExtensionsEnabled,
  useExtensionsSwitch,
  watchExtensionsEnabled,
} from "./experimental"
import {
  createMockTransport,
  unsupportedCommandError,
  type MockTransport,
} from "./mock-transport"

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport({ mode: "web" })
  resetExtensionsEnabled()
})

afterEach(() => {
  resetExtensionsEnabled()
})

describe("the experimental extensions switch", () => {
  it("is off before the stored value is read", () => {
    backend.defer("get_experimental_settings")
    const { result } = renderHook(() => useExtensionsSwitch())
    expect(result.current).toEqual({ enabled: false, known: false })
    expect(getExtensionsEnabled()).toBe(false)
  })

  it("follows the stored value once read", async () => {
    backend.answer("get_experimental_settings", { extensions: true })
    const { result } = renderHook(() => useExtensionsSwitch())
    await waitFor(() => expect(result.current.known).toBe(true))
    expect(result.current.enabled).toBe(true)
  })

  it("reads once per window, however many hooks mount", async () => {
    backend.answer("get_experimental_settings", { extensions: false })
    renderHook(() => useExtensionsEnabled())
    renderHook(() => useExtensionsEnabled())
    await waitFor(() =>
      expect(backend.callsTo("get_experimental_settings")).toHaveLength(1)
    )
  })

  it("counts as off when the backend cannot answer (an older server)", async () => {
    const error = vi.spyOn(console, "error").mockImplementation(() => {})
    backend.fail(
      "get_experimental_settings",
      unsupportedCommandError("get_experimental_settings", "web")
    )
    const { result } = renderHook(() => useExtensionsSwitch())
    await waitFor(() => expect(result.current.known).toBe(true))
    expect(result.current.enabled).toBe(false)
    error.mockRestore()
  })

  it("follows the backend's broadcast", async () => {
    backend.answer("get_experimental_settings", { extensions: false })
    const { result } = renderHook(() => useExtensionsEnabled())
    await waitFor(() =>
      expect(backend.listenerCount("experimental-settings://changed")).toBe(1)
    )
    act(() => {
      backend.emit("experimental-settings://changed", { extensions: true })
    })
    expect(result.current).toBe(true)
  })

  it("lets a save win over a read still in flight", async () => {
    const read = backend.defer("get_experimental_settings")
    const { result } = renderHook(() => useExtensionsEnabled())
    act(() => primeExtensionsEnabled(true))
    expect(result.current).toBe(true)
    await act(async () => {
      read.resolve({ extensions: false })
      await Promise.resolve()
    })
    expect(result.current).toBe(true)
  })

  it("reads again on reconnect", async () => {
    backend.answer("get_experimental_settings", { extensions: false })
    const { result } = renderHook(() => useExtensionsEnabled())
    await waitFor(() =>
      expect(backend.callsTo("get_experimental_settings")).toHaveLength(1)
    )
    backend.answer("get_experimental_settings", { extensions: true })
    act(() => backend.reconnect())
    await waitFor(() => expect(result.current).toBe(true))
  })

  it("saves through set_experimental_feature and primes this window", async () => {
    backend.answer("set_experimental_feature", { extensions: true })
    await expect(saveExtensionsEnabled(true)).resolves.toBe(true)
    expect(backend.lastCall("set_experimental_feature")?.args).toEqual({
      feature: "extensions",
      enabled: true,
    })
    expect(getExtensionsEnabled()).toBe(true)
  })

  it("keeps the old value when the save fails", async () => {
    backend.fail("set_experimental_feature", {
      code: "database_error",
      message: "disk full",
    })
    await expect(saveExtensionsEnabled(true)).rejects.toMatchObject({
      code: "database_error",
    })
    expect(getExtensionsEnabled()).toBe(false)
  })

  it("lets code outside the gate hear the switch without reading it", async () => {
    backend.answer("get_experimental_settings", { extensions: false })
    const heard = vi.fn()
    const stop = watchExtensionsEnabled(heard)
    // Watching alone asks the backend nothing and follows no broadcast.
    expect(backend.callsTo("get_experimental_settings")).toHaveLength(0)
    expect(backend.listenerCount("experimental-settings://changed")).toBe(0)

    // A reader inside the gate reads it: the watcher hears "known, off".
    renderHook(() => useExtensionsEnabled())
    await waitFor(() => expect(heard).toHaveBeenCalled())
    expect(isExtensionsSwitchKnown()).toBe(true)
    expect(getExtensionsEnabled()).toBe(false)

    heard.mockClear()
    stop()
    act(() => primeExtensionsEnabled(true))
    expect(heard).not.toHaveBeenCalled()
  })
})
