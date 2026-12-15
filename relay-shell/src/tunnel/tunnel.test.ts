// @vitest-environment node

import { afterEach, describe, expect, it } from "vitest"

import {
  bytesEqual,
  concatBytes,
  utf8Decode,
  utf8Encode,
} from "../proto/bytes.ts"
import {
  creditFrame,
  ctrlFrame,
  dataFrame,
  decodeCredit,
  Flags,
  Op,
  parseHttpOpen,
  parseWsClose,
  parseWsOpen,
  pingFrame,
  rekeyFrame,
  resetFrame,
  respOpenFrame,
  wsAcceptFrame,
  wsCloseFrame,
  wsRejectFrame,
  type Frame,
} from "../proto/frame.ts"
import {
  SHELL_UPLOAD_MAX_FILE,
  SHELL_UPLOAD_SLICE,
  STREAM_WINDOW,
} from "../proto/wire.ts"
import { createMemoryBackend, setKvBackend } from "../store/db.ts"
import { loadHost, saveHost } from "../store/devices.ts"
import {
  deferred,
  openTestTunnel,
  patternBytes,
  sleep,
  TEST_HOST_ID,
  waitFor,
  type CloseState,
  type HostPeer,
} from "./test-support.ts"
import {
  TunnelError,
  UploadError,
  type Ctrl,
  type Tunnel,
  type TunnelSocket,
  type TunnelTimings,
} from "./tunnel.ts"

const opened: Tunnel[] = []

async function setup(timings: TunnelTimings = {}) {
  const t = await openTestTunnel(timings)
  opened.push(t.tunnel)
  return t
}

afterEach(() => {
  for (const t of opened.splice(0)) t.abort(1000, "")
  setKvBackend(null)
})

function header(headers: [string, string][], name: string): string {
  const hit = headers.find(([n]) => n.toLowerCase() === name)
  return hit ? hit[1] : ""
}

/** DATA frames of `stream` up to FIN, credited one by one like the Host. */
async function readBody(host: HostPeer, stream: number): Promise<Uint8Array> {
  const parts: Uint8Array[] = []
  for (;;) {
    const f = await host.nextStreamFrame()
    expect([f.op, f.stream]).toEqual([Op.DATA, stream])
    expect(f.payload.length).toBeLessThanOrEqual(SHELL_UPLOAD_SLICE)
    parts.push(f.payload)
    if (f.payload.length > 0) {
      await host.send(creditFrame(stream, f.payload.length))
    }
    if (f.flags & Flags.FIN) return concatBytes(...parts)
  }
}

function getRequest(path: string) {
  return { method: "GET", path, query: "", headers: [], body: null }
}

describe("fetch", () => {
  it("streams both bodies within the flow-control windows", async () => {
    const { tunnel, host } = await setup()
    const reqBytes = patternBytes(300_000)
    const body = new ReadableStream<Uint8Array>({
      start(c) {
        c.enqueue(reqBytes.slice(0, 100_000))
        c.enqueue(reqBytes.slice(100_000))
        c.close()
      },
    })
    const responseP = tunnel.fetch({
      method: "POST",
      path: "/api/save",
      query: "?a=1",
      headers: [["content-type", "application/octet-stream"]],
      body,
    })

    const open = await host.next()
    expect([open.op, open.stream, open.flags]).toEqual([Op.HTTP_OPEN, 1, 0])
    expect(parseHttpOpen(open.payload)).toEqual({
      method: "POST",
      path: "/api/save",
      query: "a=1",
      headers: [["content-type", "application/octet-stream"]],
    })

    // Without credit the Device stops within one stream window.
    const parts: Uint8Array[] = []
    let sent = 0
    for (;;) {
      const f = await host.tryNext(150)
      if (!f) break
      expect(f.op).toBe(Op.DATA)
      expect(f.payload.length).toBeLessThanOrEqual(SHELL_UPLOAD_SLICE)
      parts.push(f.payload)
      sent += f.payload.length
    }
    expect(sent).toBeGreaterThan(0)
    expect(sent).toBeLessThanOrEqual(STREAM_WINDOW)
    expect(sent).toBeLessThan(reqBytes.length)

    await host.send(creditFrame(1, sent))
    for (;;) {
      const f = await host.next()
      expect(f.op).toBe(Op.DATA)
      parts.push(f.payload)
      if (f.flags & Flags.FIN) break
    }
    expect(bytesEqual(concatBytes(...parts), reqBytes)).toBe(true)

    const chunks = [
      patternBytes(60_000, 2),
      patternBytes(60_000, 3),
      patternBytes(10_000, 4),
    ]
    await host.send(
      respOpenFrame(1, { status: 200, headers: [["x-codeg-a", "1"]] }, false)
    )
    const res = await responseP
    expect(res.status).toBe(200)
    expect(res.headers).toEqual([["x-codeg-a", "1"]])
    for (let i = 0; i < chunks.length; i++) {
      const fin = i === chunks.length - 1 ? Flags.FIN : 0
      await host.send(dataFrame(1, chunks[i], fin))
    }
    // Nothing is credited before the consumer pulls.
    expect(await host.tryNext(100)).toBeNull()

    const reader = (res.body as ReadableStream<Uint8Array>).getReader()
    const got: Uint8Array[] = []
    for (const chunk of chunks) {
      const { value } = await reader.read()
      got.push(value as Uint8Array)
      const credit = await host.next()
      expect(credit.op).toBe(Op.CREDIT)
      expect(decodeCredit(credit.payload)).toBe(chunk.length)
    }
    expect((await reader.read()).done).toBe(true)
    expect(bytesEqual(concatBytes(...got), concatBytes(...chunks))).toBe(true)
  })

  it("returns a null body for HEAD and 204", async () => {
    const { tunnel, host } = await setup()
    const headP = tunnel.fetch({ ...getRequest("/index.html"), method: "HEAD" })
    const open = await host.next()
    expect([open.op, open.flags]).toEqual([Op.HTTP_OPEN, Flags.FIN])
    await host.send(
      respOpenFrame(
        open.stream,
        { status: 200, headers: [["content-length", "42"]] },
        true
      )
    )
    expect(await headP).toEqual({
      status: 200,
      headers: [["content-length", "42"]],
      body: null,
    })

    const getP = tunnel.fetch(getRequest("/api/empty"))
    const open2 = await host.next()
    expect(open2.stream).toBe(3)
    await host.send(respOpenFrame(3, { status: 204, headers: [] }, true))
    expect((await getP).body).toBeNull()
  })

  it("gives up on a missing response head and resets the stream", async () => {
    const { tunnel, host } = await setup({ responseHeadTimeoutMs: 50 })
    const p = tunnel.fetch(getRequest("/api/slow"))
    expect((await host.next()).op).toBe(Op.HTTP_OPEN)
    await expect(p).rejects.toMatchObject({ code: "timeout" })
    const reset = await host.next()
    expect([reset.op, reset.stream]).toEqual([Op.RESET, 1])
    expect(tunnel.isClosed).toBe(false)
  })

  it("closes the tunnel when credit stalls", async () => {
    const { tunnel } = await setup({ creditStallTimeoutMs: 100 })
    const closed = deferred<CloseState>()
    tunnel.onclose = closed.resolve
    const body = new ReadableStream<Uint8Array>({
      start(c) {
        c.enqueue(patternBytes(400_000))
        c.close()
      },
    })
    const p = tunnel
      .fetch({ ...getRequest("/api/save"), method: "POST", body })
      .catch((e: unknown) => e)
    expect((await closed.promise).code).toBe(4408)
    expect(await p).toMatchObject({ code: "closed", closeCode: 4408 })
  })
})

describe("WebSocket", () => {
  it("accepts, carries messages both ways and closes cleanly", async () => {
    const { tunnel, host } = await setup()
    const events: unknown[] = []
    const sock = tunnel.openWebSocket("/ws/events", "?since=5", [
      "codeg-events",
    ])
    sock.onaccept = (p) => events.push(["accept", p])
    sock.onmessage = (d) =>
      events.push([
        "message",
        typeof d === "string" ? d : Array.from(new Uint8Array(d)),
      ])
    sock.onclose = (code, reason, clean) =>
      events.push(["close", code, reason, clean])

    const open = await host.next()
    expect(open.op).toBe(Op.WS_OPEN)
    expect(parseWsOpen(open.payload)).toEqual({
      path: "/ws/events",
      query: "since=5",
      protocols: ["codeg-events"],
    })
    await host.send(wsAcceptFrame(open.stream, { protocol: "codeg-events" }))
    await waitFor(() => events.length === 1)
    expect(events[0]).toEqual(["accept", "codeg-events"])
    expect(sock.protocol).toBe("codeg-events")

    sock.send("hello")
    let f = await host.next()
    expect([f.op, f.flags, utf8Decode(f.payload)]).toEqual([
      Op.DATA,
      Flags.FIN,
      "hello",
    ])
    const buf = new ArrayBuffer(3)
    new Uint8Array(buf).set([1, 2, 3])
    sock.send(buf)
    f = await host.next()
    expect([f.op, f.flags, Array.from(f.payload)]).toEqual([
      Op.DATA,
      Flags.FIN | Flags.BINARY,
      [1, 2, 3],
    ])

    // A text message in two frames, then a binary one; every frame is
    // credited when it arrives.
    await host.send(dataFrame(open.stream, utf8Encode("hel"), 0))
    await host.send(dataFrame(open.stream, utf8Encode("lo!"), Flags.FIN))
    await host.send(
      dataFrame(open.stream, new Uint8Array([9, 8]), Flags.FIN | Flags.BINARY)
    )
    const credits: number[] = []
    for (let i = 0; i < 3; i++) {
      const c = await host.next()
      expect(c.op).toBe(Op.CREDIT)
      credits.push(decodeCredit(c.payload))
    }
    expect(credits).toEqual([3, 3, 2])
    await waitFor(() => events.length === 3)
    expect(events.slice(1)).toEqual([
      ["message", "hello!"],
      ["message", [9, 8]],
    ])

    sock.close(1000, "done")
    f = await host.next()
    expect(f.op).toBe(Op.WS_CLOSE)
    expect(parseWsClose(f.payload)).toEqual({ code: 1000, reason: "done" })
    await host.send(wsCloseFrame(open.stream, { code: 1000, reason: "done" }))
    await waitFor(() => events.length === 4)
    expect(events[3]).toEqual(["close", 1000, "done", true])
  })

  it("ends sockets on RESET, reject, Host close and early close", async () => {
    const { tunnel, host } = await setup()
    const log: unknown[] = []
    const track = (name: string, s: TunnelSocket) => {
      s.onreject = (status) => log.push([name, "reject", status])
      s.onclose = (code, reason, clean) =>
        log.push([name, "close", code, reason, clean])
    }
    track("a", tunnel.openWebSocket("/ws/events", "", []))
    track("b", tunnel.openWebSocket("/ws/browser-tunnel", "", []))
    track("c", tunnel.openWebSocket("/ws/events", "", []))
    const opens: Frame[] = []
    for (let i = 0; i < 3; i++) opens.push(await host.next())
    expect(opens.map((f) => [f.op, f.stream])).toEqual([
      [Op.WS_OPEN, 1],
      [Op.WS_OPEN, 3],
      [Op.WS_OPEN, 5],
    ])

    await host.send(wsAcceptFrame(1, { protocol: null }))
    await host.send(resetFrame(1))
    await host.send(wsRejectFrame(3, { status: 403 }))
    await host.send(wsAcceptFrame(5, { protocol: null }))
    await host.send(wsCloseFrame(5, { code: 4001, reason: "server_shutdown" }))
    await waitFor(() => log.length === 3)
    expect(log).toEqual([
      ["a", "close", 1006, "", false],
      ["b", "reject", 403],
      ["c", "close", 4001, "server_shutdown", true],
    ])
    // The Device answers the Host's close with the same code.
    const echo = await host.nextStreamFrame()
    expect([echo.op, echo.stream]).toEqual([Op.WS_CLOSE, 5])
    expect(parseWsClose(echo.payload)).toEqual({
      code: 4001,
      reason: "server_shutdown",
    })

    // Closed before the accept: the stream is abandoned with RESET.
    const d = tunnel.openWebSocket("/ws/events", "", [])
    track("d", d)
    expect((await host.next()).stream).toBe(7)
    d.close(1000, "")
    const reset = await host.nextStreamFrame()
    expect([reset.op, reset.stream]).toEqual([Op.RESET, 7])
    await waitFor(() => log.length === 4)
    expect(log[3]).toEqual(["d", "close", 1006, "", false])
    // An accept racing that reset is dropped, not a protocol error.
    await host.send(wsAcceptFrame(7, { protocol: null }))

    // Paths the Host does not bridge are refused locally.
    track("e", tunnel.openWebSocket("/api/anything", "", []))
    await waitFor(() => log.length === 5)
    expect(log[4]).toEqual(["e", "reject", 404])
    await sleep(30)
    expect(tunnel.isClosed).toBe(false)
  })
})

describe("upload", () => {
  it("sends multipart/form-data with an exact content-length", async () => {
    const { tunnel, host } = await setup()
    const small = new File([utf8Encode("alpha")], 'a"b.txt', {
      type: "text/plain",
    })
    const bigBytes = patternBytes(150_000, 9)
    const big = new File([bigBytes], "b.bin")
    const progress: [number, number][] = []
    const done = tunnel.upload({
      path: "/api/upload_attachment?folderId=3",
      fields: [["kind", "image"]],
      files: [
        { field: "files", file: small },
        { field: "files", file: big },
      ],
      onProgress: (s, t) => progress.push([s, t]),
      signal: new AbortController().signal,
    })

    const open = await host.next()
    const head = parseHttpOpen(open.payload)
    expect([head.method, head.path, head.query]).toEqual([
      "POST",
      "/api/upload_attachment",
      "folderId=3",
    ])
    const contentType = header(head.headers, "content-type")
    const boundary = contentType.split("boundary=")[1]
    expect(contentType).toBe(`multipart/form-data; boundary=${boundary}`)
    const length = Number(header(head.headers, "content-length"))

    const body = await readBody(host, open.stream)
    expect(body.length).toBe(length)
    const sep = `--${boundary}\r\n`
    const cd = "Content-Disposition: form-data; "
    const expected = concatBytes(
      utf8Encode(sep + cd + 'name="kind"\r\n\r\nimage\r\n'),
      utf8Encode(sep + cd + 'name="files"; filename="a%22b.txt"\r\n'),
      utf8Encode("Content-Type: text/plain\r\n\r\nalpha\r\n"),
      utf8Encode(sep + cd + 'name="files"; filename="b.bin"\r\n'),
      utf8Encode("Content-Type: application/octet-stream\r\n\r\n"),
      bigBytes,
      utf8Encode(`\r\n--${boundary}--\r\n`)
    )
    expect(bytesEqual(body, expected)).toBe(true)

    await host.send(
      respOpenFrame(
        open.stream,
        { status: 200, headers: [["content-type", "application/json"]] },
        false
      )
    )
    await host.send(
      dataFrame(open.stream, utf8Encode('{"ok":true}'), Flags.FIN)
    )
    expect(await done).toEqual({
      status: 200,
      headers: [["content-type", "application/json"]],
      body: '{"ok":true}',
    })
    expect(progress.at(-1)).toEqual([length, length])
    for (let i = 1; i < progress.length; i++) {
      expect(progress[i][0]).toBeGreaterThan(progress[i - 1][0])
    }
  })

  it("refuses files over the limit before sending anything", async () => {
    const { tunnel, host } = await setup()
    const huge = {
      name: "huge.bin",
      size: SHELL_UPLOAD_MAX_FILE + 1,
      type: "",
    } as unknown as File
    const err = await tunnel
      .upload({
        path: "/api/upload_attachment",
        fields: [],
        files: [{ field: "files", file: huge }],
        onProgress: () => undefined,
        signal: new AbortController().signal,
      })
      .catch((e: unknown) => e)
    expect(err).toBeInstanceOf(UploadError)
    expect(err).toMatchObject({ code: "too_large" })
    expect(await host.tryNext(50)).toBeNull()
  })

  it("aborts with RESET", async () => {
    const { tunnel, host } = await setup()
    const controller = new AbortController()
    const p = tunnel
      .upload({
        path: "/api/upload_attachment",
        fields: [],
        files: [
          { field: "files", file: new File([patternBytes(400_000)], "x") },
        ],
        onProgress: () => undefined,
        signal: controller.signal,
      })
      .catch((e: unknown) => e)
    const open = await host.next()
    // Take what fits the window without crediting, then cancel.
    let frames = 0
    while (await host.tryNext(150)) frames++
    expect(frames).toBeGreaterThan(0)
    controller.abort()
    expect(await p).toMatchObject({ code: "aborted" })
    const reset = await host.next()
    expect([reset.op, reset.stream]).toEqual([Op.RESET, open.stream])
  })
})

describe("transport", () => {
  it("rekeys each direction and keeps working", async () => {
    const { tunnel, host } = await setup({ rekeyAfterBytes: 2048 })
    const body = new ReadableStream<Uint8Array>({
      start(c) {
        c.enqueue(patternBytes(10_000))
        c.close()
      },
    })
    const p = tunnel.fetch({ ...getRequest("/api/x"), method: "POST", body })
    const seen: number[] = []
    for (;;) {
      // HostPeer rekeys its receiving side when it reads a REKEY, so every
      // frame after it decrypting proves the Device switched keys too.
      const f = await host.next()
      seen.push(f.op)
      if (f.op === Op.DATA && f.flags & Flags.FIN) break
    }
    expect(seen).toContain(Op.REKEY)

    // Host → Device: REKEY under the old key, the response under the new.
    await host.send(rekeyFrame())
    await host.send(respOpenFrame(1, { status: 204, headers: [] }, true))
    expect((await p).status).toBe(204)

    const p2 = tunnel.fetch(getRequest("/api/y"))
    const open2 = await host.nextStreamFrame()
    expect(open2.op).toBe(Op.HTTP_OPEN)
    await host.send(rekeyFrame())
    await host.send(
      respOpenFrame(open2.stream, { status: 200, headers: [] }, true)
    )
    expect((await p2).status).toBe(200)
  })

  it("answers PING and closes after the idle timeout", async () => {
    const { tunnel, host } = await setup({
      pingIntervalMs: 30,
      idleTimeoutMs: 250,
    })
    await host.send(pingFrame(new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8])))
    let pong: Frame | null = null
    let pings = 0
    while (!pong) {
      const f = await host.next()
      if (f.op === Op.PONG) pong = f
      else if (f.op === Op.PING) pings++
    }
    expect(Array.from(pong.payload)).toEqual([1, 2, 3, 4, 5, 6, 7, 8])

    const closed = deferred<CloseState>()
    tunnel.onclose = closed.resolve
    const sockClosed = deferred<number>()
    const sock = tunnel.openWebSocket("/ws/events", "", [])
    sock.onclose = (code) => sockClosed.resolve(code)
    const pending = tunnel
      .fetch(getRequest("/api/slow"))
      .catch((e: unknown) => e)

    // The Host stays silent from here on.
    expect((await closed.promise).code).toBe(4408)
    expect(await sockClosed.promise).toBe(1006)
    const err = await pending
    expect(err).toBeInstanceOf(TunnelError)
    expect(err).toMatchObject({ code: "closed", closeCode: 4408 })
    expect((await host.waitClosed()).code).toBe(4408)
    for (;;) {
      const f = await host.tryNext(10)
      if (!f) break
      if (f.op === Op.PING) pings++
    }
    expect(pings).toBeGreaterThan(0)
  })

  it("fails sockets, fetches and bodies when the tunnel drops", async () => {
    const { tunnel, host } = await setup()
    const closed = deferred<CloseState>()
    tunnel.onclose = closed.resolve
    const sockClosed = deferred<[number, boolean]>()
    const sock = tunnel.openWebSocket("/ws/events", "", [])
    sock.onclose = (code, _reason, clean) => sockClosed.resolve([code, clean])
    const wsOpen = await host.next()
    await host.send(wsAcceptFrame(wsOpen.stream, { protocol: null }))

    const waiting = tunnel.fetch(getRequest("/api/a")).catch((e: unknown) => e)
    const streaming = tunnel.fetch(getRequest("/api/b"))
    expect((await host.next()).stream).toBe(3)
    expect((await host.next()).stream).toBe(5)
    await host.send(respOpenFrame(5, { status: 200, headers: [] }, false))
    await host.send(dataFrame(5, utf8Encode("partial"), 0))
    const res = await streaming
    const reader = (res.body as ReadableStream<Uint8Array>).getReader()
    const first = await reader.read()
    expect(utf8Decode(first.value as Uint8Array)).toBe("partial")

    host.close(1001, "going away")
    expect(await closed.promise).toEqual({ code: 1001, reason: "going away" })
    expect(await sockClosed.promise).toEqual([1006, false])
    expect(await waiting).toMatchObject({ code: "closed", closeCode: 1001 })
    await expect(reader.read()).rejects.toBeInstanceOf(TunnelError)
    await expect(tunnel.fetch(getRequest("/api/c"))).rejects.toMatchObject({
      code: "closed",
    })
  })

  it("closes with 4400 on a frame for an unknown stream", async () => {
    const { tunnel, host } = await setup()
    const closed = deferred<CloseState>()
    tunnel.onclose = closed.resolve
    await host.send(dataFrame(9, utf8Encode("x"), 0))
    expect((await closed.promise).code).toBe(4400)
  })

  it("stores relays.update and hands it to oncontrol", async () => {
    setKvBackend(createMemoryBackend())
    await saveHost({
      hostId: TEST_HOST_ID,
      hostNoisePk: "pk",
      hostName: "Studio",
      tag: "tag-1",
      token: "token",
      relays: [{ id: "srn", url: "https://relay-a.example" }],
      pairedAt: 1,
    })
    const { tunnel, host } = await setup()
    const got = deferred<Ctrl>()
    tunnel.oncontrol = got.resolve
    const relays = [{ id: "own-1", url: "https://relay-b.example" }]
    await host.send(ctrlFrame({ t: "relays.update", relays }))
    expect(await got.promise).toEqual({ t: "relays.update", relays })
    // The store write runs in the background.
    await sleep(20)
    expect((await loadHost())?.relays).toEqual(relays)
  })
})
