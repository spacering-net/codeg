import { describe, expect, it, vi } from "vitest"
import type { AttachHandlers } from "./types"
import { WebEventStream } from "./web-event-stream"

/** A stream over a socket that is open and keeps what it is sent. */
function attached(handlers: Partial<AttachHandlers>) {
  const sent: Array<Record<string, unknown>> = []
  const stream = new WebEventStream({
    isWsOpen: () => true,
    sendFrame: (frame) => {
      sent.push(frame as Record<string, unknown>)
      return true
    },
    onWsReady: () => () => {},
  })
  stream.attach(
    "conn-1",
    {},
    {
      onSnapshot: vi.fn(),
      onReplay: vi.fn(),
      onEvent: vi.fn(),
      onDetached: vi.fn(),
      ...handlers,
    }
  )
  return { stream, subscriptionId: sent[0].subscription_id }
}

describe("WebEventStream", () => {
  it("says where the transcript was before it hands over the answer", () => {
    const calls: string[] = []
    const { stream, subscriptionId } = attached({
      onTranscriptSeq: (seq) => calls.push(`transcript ${seq}`),
      onSnapshot: () => calls.push("snapshot"),
      onReplay: () => calls.push("replay"),
    })
    stream.handleServerFrame({
      type: "snapshot",
      subscription_id: subscriptionId,
      connection_id: "conn-1",
      snapshot: {},
      event_seq: 3,
      transcript_seq: 12,
    })
    stream.handleServerFrame({
      type: "replay",
      subscription_id: subscriptionId,
      connection_id: "conn-1",
      events: [],
      high_water_seq: 4,
      transcript_seq: 15,
    })
    expect(calls).toEqual([
      "transcript 12",
      "snapshot",
      "transcript 15",
      "replay",
    ])
  })

  it("says nothing of a connection without a transcript", () => {
    const onTranscriptSeq = vi.fn()
    const onSnapshot = vi.fn()
    const { stream, subscriptionId } = attached({ onTranscriptSeq, onSnapshot })
    stream.handleServerFrame({
      type: "snapshot",
      subscription_id: subscriptionId,
      connection_id: "conn-1",
      snapshot: {},
      event_seq: 0,
    })
    expect(onSnapshot).toHaveBeenCalledTimes(1)
    expect(onTranscriptSeq).not.toHaveBeenCalled()
  })
})
