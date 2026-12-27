import { cleanup, render } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, expect, it, vi } from "vitest"

import {
  testKinds,
  testSource,
} from "@/components/agents/source-picker/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import type { ConversationStop } from "@/lib/agent-contract"
import { resetSourcesForTest, useSourcesStore } from "@/stores/sources-store"

import { StopNotices } from "./stop-notices"

const h = vi.hoisted(() => ({
  notify: vi.fn(),
  asks: null as ((stop: ConversationStop) => void) | null,
}))

vi.mock("@/lib/request-notify", () => ({ notifyStopAsks: h.notify }))
// Which stops are new is the store's to know (`conversation-stops-store`).
vi.mock("@/stores/conversation-stops-store", () => ({
  useNewlyAsking: (onAsk: (stop: ConversationStop) => void) => {
    h.asks = onAsk
  },
}))
vi.mock("@/lib/api/sources", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/sources")>()),
  listSources: () => new Promise(() => {}),
}))

const STOP: ConversationStop = {
  conversation_id: 5,
  attempt_id: "a1",
  instance: "codex@work",
  reason: "usage_limit",
  phase: "asking",
}

beforeEach(() => {
  h.notify.mockReset()
  useSourcesStore.setState({
    kinds: testKinds(
      testSource("codex@work", "Work"),
      testSource("codex@key", "Paid", { by_key: true })
    ),
  })
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <StopNotices />
    </NextIntlClientProvider>
  )
})
afterEach(() => {
  cleanup()
  resetSourcesForTest()
})

it("says what is out, and that something stopped where names are hidden", () => {
  h.asks?.({
    ...STOP,
    failure: {
      class: "usage_limit",
      message: "limit",
      limit: {
        kind: "window",
        scope: { type: "account" },
        window_id: "weekly",
        credential_binding: "b",
        provider: "openai",
      },
    },
  })
  expect(h.notify).toHaveBeenCalledExactlyOnceWith(5, {
    body: "Work reached its weekly limit. Choose how to go on",
    redactedBody: "A conversation stopped. Choose how to go on",
  })
})

it("says it for the other reasons too", () => {
  h.asks?.({ ...STOP, reason: "signed_out" })
  expect(h.notify.mock.calls[0]?.[1]).toMatchObject({
    body: "Work needs you to sign in again. Choose how to go on",
  })
  // One without an account to sign in to has a key.
  h.asks?.({ ...STOP, instance: "codex@key", reason: "signed_out" })
  expect(h.notify.mock.lastCall?.[1]).toMatchObject({
    body: "Paid doesn’t accept this key. Choose how to go on",
  })
})
