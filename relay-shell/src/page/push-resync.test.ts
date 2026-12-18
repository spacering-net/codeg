// @vitest-environment node

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { b64uDecode, b64uEncode, utf8Decode } from "../proto/bytes.ts"
import { createMemoryBackend, setKvBackend } from "../store/db.ts"
import {
  clearPushResync,
  markPushResync,
  pushResyncMark,
} from "../store/push-resync.ts"
import type { TunnelRequest } from "../tunnel/client.ts"
import {
  pushResyncDelay,
  resyncPush,
  tunnelCall,
  type HostAnswer,
  type PushManagerLike,
  type PushResyncDeps,
  type PushSubscriptionLike,
} from "./push-resync.ts"

const P256DH = new Uint8Array(65).fill(4)
const AUTH = new Uint8Array(16).fill(7)
const VAPID = b64uEncode(new Uint8Array(65).fill(9))

function subscription(endpoint: string): PushSubscriptionLike {
  return {
    endpoint,
    getKey: (name) => (name === "p256dh" ? P256DH : AUTH).slice().buffer,
  }
}

function manager(current: PushSubscriptionLike | null) {
  const subscribe = vi.fn<PushManagerLike["subscribe"]>(async () =>
    subscription("https://push.example/new")
  )
  const pm: PushManagerLike = {
    getSubscription: async () => current,
    subscribe,
  }
  return { pm, subscribe }
}

const SUBSCRIBED: HostAnswer = {
  status: 200,
  body: {
    subscribed: true,
    events: ["permission_request", "question_request"],
    hideContent: true,
    expired: false,
  },
}

function deps(opts: {
  answers: Record<string, HostAnswer | Error>
  pm?: PushManagerLike | null
}) {
  const calls: [string, Record<string, unknown>][] = []
  const d: PushResyncDeps = {
    mark: pushResyncMark,
    clear: clearPushResync,
    call: async (command, args) => {
      calls.push([command, args])
      const answer = opts.answers[command]
      if (answer === undefined) throw new Error(`unexpected ${command}`)
      if (answer instanceof Error) throw answer
      return answer
    },
    pushManager: async () => opts.pm ?? null,
  }
  return { d, calls }
}

beforeEach(() => {
  setKvBackend(createMemoryBackend())
})

afterEach(() => {
  setKvBackend(null)
})

describe("resyncPush", () => {
  it("does nothing without the worker's mark", async () => {
    const { d, calls } = deps({ answers: {} })
    expect(await resyncPush(d)).toBe("idle")
    expect(calls).toEqual([])
  })

  it("reports the current subscription with the computer's settings", async () => {
    await markPushResync()
    const { pm, subscribe } = manager(subscription("https://push.example/a"))
    const { d, calls } = deps({
      answers: {
        push_get_status: SUBSCRIBED,
        push_subscribe: SUBSCRIBED,
      },
      pm,
    })
    expect(await resyncPush(d)).toBe("done")
    expect(subscribe).not.toHaveBeenCalled()
    expect(calls.map(([c]) => c)).toEqual(["push_get_status", "push_subscribe"])
    expect(calls[1][1]).toEqual({
      endpoint: "https://push.example/a",
      p256dh: b64uEncode(P256DH),
      auth: b64uEncode(AUTH),
      events: ["permission_request", "question_request"],
      hideContent: true,
    })
    expect(await pushResyncMark()).toBeNull()
  })

  it("subscribes under the computer's key when the browser has none", async () => {
    await markPushResync()
    const { pm, subscribe } = manager(null)
    const { d, calls } = deps({
      answers: {
        push_get_status: SUBSCRIBED,
        push_vapid_key: { status: 200, body: { key: VAPID } },
        push_subscribe: SUBSCRIBED,
      },
      pm,
    })
    expect(await resyncPush(d)).toBe("done")
    expect(subscribe).toHaveBeenCalledWith({
      userVisibleOnly: true,
      applicationServerKey: b64uDecode(VAPID),
    })
    expect(calls.at(-1)?.[1]).toMatchObject({
      endpoint: "https://push.example/new",
    })
  })

  it("sends nothing when push is off for this device", async () => {
    await markPushResync()
    const { pm } = manager(subscription("https://push.example/a"))
    const { d, calls } = deps({
      answers: {
        push_get_status: { status: 200, body: { subscribed: false } },
      },
      pm,
    })
    expect(await resyncPush(d)).toBe("done")
    expect(calls.map(([c]) => c)).toEqual(["push_get_status"])
    expect(await pushResyncMark()).toBeNull()
  })

  it("gives up on a computer without push and on a browser that refuses", async () => {
    await markPushResync()
    const older = deps({
      answers: { push_get_status: { status: 404, body: null } },
    })
    expect(await resyncPush(older.d)).toBe("done")
    expect(await pushResyncMark()).toBeNull()

    await markPushResync()
    const { pm, subscribe } = manager(null)
    subscribe.mockRejectedValueOnce(new Error("NotAllowedError"))
    const refused = deps({
      answers: {
        push_get_status: SUBSCRIBED,
        push_vapid_key: { status: 200, body: { key: VAPID } },
      },
      pm,
    })
    expect(await resyncPush(refused.d)).toBe("done")
    expect(await pushResyncMark()).toBeNull()
  })

  it("keeps the mark when the computer could not be asked", async () => {
    const { pm } = manager(subscription("https://push.example/a"))
    for (const failure of [
      new Error("tunnel closed"),
      { status: 503, body: null },
    ]) {
      await markPushResync()
      const { d } = deps({
        answers: { push_get_status: SUBSCRIBED, push_subscribe: failure },
        pm,
      })
      expect(await resyncPush(d)).toBe("retry")
      expect(await pushResyncMark()).not.toBeNull()
    }
  })

  it("leaves a mark set again meanwhile for the next report", async () => {
    const kv = createMemoryBackend()
    setKvBackend(kv)
    await kv.put("meta", "pushResync", 1)
    const { pm } = manager(subscription("https://push.example/a"))
    const { d } = deps({
      answers: { push_get_status: SUBSCRIBED, push_subscribe: SUBSCRIBED },
      pm,
    })
    d.call = async (command) => {
      // The worker sees another change while the report is under way.
      if (command === "push_subscribe") await kv.put("meta", "pushResync", 2)
      return SUBSCRIBED
    }
    expect(await resyncPush(d)).toBe("done")
    expect(await pushResyncMark()).toBe(2)
  })
})

describe("pushResyncDelay", () => {
  it("waits 30 s doubling up to 10 min, with jitter", () => {
    const middle = () => 0.5
    const delays = [0, 1, 2, 3, 4, 5, 9].map((n) => pushResyncDelay(n, middle))
    const seconds = [30, 60, 120, 240, 480, 600, 600]
    expect(delays).toEqual(seconds.map((s) => s * 1_000))
    expect(pushResyncDelay(0, () => 0)).toBe(24_000)
    expect(pushResyncDelay(0, () => 1)).toBe(36_000)
  })
})

describe("tunnelCall", () => {
  it("posts JSON to the computer's API and reads the JSON answer", async () => {
    const seen: TunnelRequest[] = []
    let sent = ""
    const tunnel = {
      fetch: async (req: TunnelRequest) => {
        seen.push(req)
        sent = utf8Decode(
          new Uint8Array(await new Response(req.body).arrayBuffer())
        )
        return {
          status: 200,
          headers: [],
          body: new Response('{"subscribed":true}').body,
        }
      },
    }
    const answer = await tunnelCall(tunnel, "push_get_status", { a: 1 })
    expect(answer).toEqual({ status: 200, body: { subscribed: true } })
    expect(seen).toHaveLength(1)
    expect(seen[0]).toMatchObject({
      method: "POST",
      path: "/api/push_get_status",
      query: "",
    })
    expect(seen[0].headers).toContainEqual(["content-type", "application/json"])
    expect(sent).toBe('{"a":1}')
  })

  it("keeps the status of an answer that is not JSON", async () => {
    const tunnel = {
      fetch: async () => ({
        status: 502,
        headers: [] as [string, string][],
        body: new Response("bad gateway").body,
      }),
    }
    expect(await tunnelCall(tunnel, "push_get_status", {})).toEqual({
      status: 502,
      body: null,
    })
  })
})
