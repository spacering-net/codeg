import { act, cleanup, render, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { toast } from "sonner"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  claude,
  source,
} from "@/components/settings/agents/sources/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import type { KindSources, SignInFlow } from "@/lib/agent-contract"
import { subscribeAgentSignIn } from "@/lib/api/agent-auth"
import { listSources, setSourcePolicy, updateSource } from "@/lib/api/sources"
import { resetSourcesForTest, useSourcesStore } from "@/stores/sources-store"

import { SignInNotices } from "./sign-in-notices"
import { watchSignIn } from "./sign-in-watch"

vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }))
vi.mock("@/lib/api/agent-auth", () => ({ subscribeAgentSignIn: vi.fn() }))
vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn(),
  setSourcePolicy: vi.fn(async () => {}),
  updateSource: vi.fn(),
}))

const WORK = source("claude_code@work", { name: "Work" })
const HOME = source("claude_code@home", { account: "me@home.example" })

let push: (flow: SignInFlow) => void = () => {}

/** The backend has `now`; this window has read `held`. */
function show(held: KindSources, now: KindSources) {
  vi.mocked(listSources).mockResolvedValue([now])
  useSourcesStore.setState({ kinds: [held] })
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SignInNotices />
    </NextIntlClientProvider>
  )
}

const say = (phase: SignInFlow["phase"], id = 7) =>
  act(async () => push({ instance: HOME.id, id, phase }))

beforeEach(() => {
  vi.clearAllMocks()
  localStorage.clear()
  resetSourcesForTest()
  vi.mocked(updateSource).mockResolvedValue(HOME)
  vi.mocked(subscribeAgentSignIn).mockImplementation((listener) => {
    push = listener
    return () => {}
  })
  vi.spyOn(document, "hasFocus").mockReturnValue(true)
})

afterEach(() => {
  cleanup()
  resetSourcesForTest()
  vi.restoreAllMocks()
})

describe("SignInNotices", () => {
  it("tells of a login that was added, with the one question about it", async () => {
    show(claude([WORK]), claude([WORK, HOME]))
    await say("waiting")
    expect(toast.success).not.toHaveBeenCalled()
    await say("succeeded")
    await waitFor(() => expect(toast.success).toHaveBeenCalledTimes(1))
    const [title, options] = vi.mocked(toast.success).mock.calls[0]
    expect(title).toBe("“me@home.example” is signed in")
    const action = options?.action as unknown as { onClick: () => void }
    await act(async () => action.onClick())
    expect(updateSource).toHaveBeenCalledWith(HOME.id, { autoUse: true })
    expect(setSourcePolicy).toHaveBeenCalledWith(
      "claude_code",
      expect.objectContaining({ when_out: "switch_in_order" })
    )
  })

  it("asks nothing about one that was in the list before", async () => {
    show(claude([WORK, HOME]), claude([WORK, HOME]))
    await say("waiting")
    await say("succeeded")
    await waitFor(() =>
      expect(toast.success).toHaveBeenCalledExactlyOnceWith(
        "“me@home.example” is signed in"
      )
    )
  })

  it("says nothing of one that is on screen, nor of one twice", async () => {
    const release = watchSignIn(HOME.id)
    show(claude([HOME]), claude([HOME]))
    await say("succeeded")
    // The lists are read all the same.
    expect(listSources).toHaveBeenCalledWith("claude_code")
    expect(toast.success).not.toHaveBeenCalled()
    release()
    await say("failed", 8)
    expect(toast.success).not.toHaveBeenCalled()
    await say("succeeded", 9)
    await waitFor(() => expect(toast.success).toHaveBeenCalledTimes(1))
    await say("succeeded", 9)
    expect(toast.success).toHaveBeenCalledTimes(1)
  })
})
