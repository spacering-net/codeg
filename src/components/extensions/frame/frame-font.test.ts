import { renderHook, waitFor } from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"

import {
  clearFrameFonts,
  findFontFileUrl,
  firstFontFamily,
  loadFrameFont,
  MAX_FRAME_FONT_BYTES,
  useFrameFont,
} from "@/components/extensions/frame/frame-font"

/** A fake `@font-face` rule. */
function fontFace(props: Record<string, string>) {
  return {
    type: 5,
    style: { getPropertyValue: (name: string) => props[name] ?? "" },
  }
}

/** Fontsource's `@font-face` for one subset of a family. */
function subset(family: string, name: string, range: string) {
  return fontFace({
    "font-family": `"${family}"`,
    "font-style": "normal",
    "font-weight": "100 900",
    src: `url("../media/${name}.woff2") format("woff2-variations")`,
    "unicode-range": range,
  })
}

const LATIN = "U+0-FF, U+131, U+152-153, U+2BB-2BC, U+2C6"
const CYRILLIC = "U+301, U+400-45F, U+490-491"

/** Codeg's own origin (the test page's). */
const ORIGIN = location.origin
const MEDIA = `${ORIGIN}/_next/static/media`

function sheet(rules: unknown[], href = `${ORIGIN}/_next/static/css/a.css`) {
  return { href, cssRules: rules } as unknown as CSSStyleSheet
}

/** A stylesheet of another origin: its rules cannot be read. */
const foreign = {
  href: "https://cdn.test/a.css",
  get cssRules(): never {
    throw new DOMException("cross-origin", "SecurityError")
  },
} as unknown as CSSStyleSheet

const interSheet = sheet([
  subset("Inter Variable", "inter-cyrillic", CYRILLIC),
  { type: 4, cssRules: [subset("Inter Variable", "inter-latin", LATIN)] },
])

function useSheets(sheets: CSSStyleSheet[]) {
  Object.defineProperty(document, "styleSheets", {
    configurable: true,
    get: () => sheets,
  })
}

/** A `size`-byte WOFF2 file: the signature, then `A`s. */
function woff2(size: number) {
  const bytes = new Uint8Array(size).fill(65)
  bytes.set([0x77, 0x4f, 0x46, 0x32])
  return bytes
}

function mockFetch(bytes: number) {
  const fetchMock = vi.fn(
    async () => new Response(woff2(bytes), { status: 200 })
  )
  vi.stubGlobal("fetch", fetchMock)
  return fetchMock
}

afterEach(() => {
  clearFrameFonts()
  vi.unstubAllGlobals()
  Reflect.deleteProperty(document, "styleSheets")
})

describe("firstFontFamily", () => {
  it("takes the first family, unquoted", () => {
    expect(firstFontFamily('"Inter Variable", system-ui, sans-serif')).toBe(
      "Inter Variable"
    )
    expect(firstFontFamily("'Fira Code Variable', monospace")).toBe(
      "Fira Code Variable"
    )
    expect(firstFontFamily("system-ui")).toBe("system-ui")
    expect(firstFontFamily("")).toBeNull()
    expect(firstFontFamily(undefined)).toBeNull()
  })
})

describe("findFontFileUrl", () => {
  it("finds the family's Latin file, in nested rules, resolved against its stylesheet", () => {
    expect(findFontFileUrl("Inter Variable", [foreign, interSheet])).toBe(
      `${MEDIA}/inter-latin.woff2`
    )
  })

  it("reads ranges written in full or with wildcards, and a face without a range", () => {
    for (const range of ["U+0000-00FF, U+0131", "U+??,U+131"]) {
      const latin = sheet([subset("Geist Variable", "geist-latin", range)])
      expect(findFontFileUrl("Geist Variable", [latin])).toBe(
        `${MEDIA}/geist-latin.woff2`
      )
    }
    const all = sheet([
      fontFace({
        "font-family": "Geist Variable",
        src: "url(/_next/static/media/g.woff2)",
      }),
    ])
    expect(findFontFileUrl("Geist Variable", [all])).toBe(`${MEDIA}/g.woff2`)
  })

  it("skips other families, italic faces and non-Latin subsets", () => {
    const italic = fontFace({
      "font-family": '"Inter Variable"',
      "font-style": "italic",
      src: 'url("../media/inter-italic.woff2") format("woff2")',
    })
    const sheets = [
      sheet([italic, subset("Inter Variable", "inter-cyrillic", CYRILLIC)]),
    ]
    expect(findFontFileUrl("Inter Variable", sheets)).toBeNull()
    expect(findFontFileUrl("PingFang SC", [interSheet])).toBeNull()
  })

  it("passes over files that are not Codeg's own, and addresses that do not parse", () => {
    const face = (src: string) =>
      fontFace({ "font-family": "Inter Variable", src: `url(${src})` })
    const others = [
      face("http://[bad/x.woff2"),
      face("https://fonts.test/_next/static/media/x.woff2"),
      face("/fonts/custom.woff2"),
      face("data:font/woff2;base64,AAAA"),
    ]
    expect(findFontFileUrl("Inter Variable", [sheet(others)])).toBeNull()
    const latin = subset("Inter Variable", "inter-latin", LATIN)
    expect(findFontFileUrl("Inter Variable", [sheet([...others, latin])])).toBe(
      `${MEDIA}/inter-latin.woff2`
    )
  })
})

describe("loadFrameFont", () => {
  it("fetches a bundled family once and sends it as a data URL", async () => {
    useSheets([interSheet])
    const fetchMock = mockFetch(6)
    const first = await loadFrameFont("Inter Variable")
    expect(first).toEqual({
      family: "Inter Variable",
      data: "data:font/woff2;base64,d09GMkFB",
    })
    expect(await loadFrameFont("Inter Variable")).toBe(first)
    expect(fetchMock).toHaveBeenCalledTimes(1)
    expect(fetchMock).toHaveBeenCalledWith(`${MEDIA}/inter-latin.woff2`, {
      redirect: "error",
    })
  })

  it("has nothing for a system font, without fetching", async () => {
    useSheets([interSheet])
    const fetchMock = mockFetch(6)
    expect(await loadFrameFont("PingFang SC")).toBeNull()
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it("does not send a file over the size limit", async () => {
    useSheets([interSheet])
    mockFetch(MAX_FRAME_FONT_BYTES + 1)
    expect(await loadFrameFont("Inter Variable")).toBeNull()
  })

  it("stops reading once the file passes the size limit", async () => {
    useSheets([interSheet])
    const chunk = new Uint8Array(MAX_FRAME_FONT_BYTES / 2 + 1)
    let pulled = 0
    const cancel = vi.fn()
    const body = new ReadableStream<Uint8Array>({
      pull(controller) {
        pulled += 1
        controller.enqueue(chunk)
      },
      cancel,
    })
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response(body, { status: 200 }))
    )
    expect(await loadFrameFont("Inter Variable")).toBeNull()
    expect(cancel).toHaveBeenCalled()
    expect(pulled).toBeLessThanOrEqual(3)
  })

  it("does not read a file whose declared size is over the limit", async () => {
    useSheets([interSheet])
    const cancel = vi.fn()
    const body = new ReadableStream<Uint8Array>({ cancel })
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(body, {
            status: 200,
            headers: { "content-length": String(MAX_FRAME_FONT_BYTES + 1) },
          })
      )
    )
    expect(await loadFrameFont("Inter Variable")).toBeNull()
    expect(cancel).toHaveBeenCalled()
  })

  it("has nothing when the server answers with something else", async () => {
    useSheets([interSheet])
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response("<!DOCTYPE html><html></html>", { status: 200 })
      )
    )
    expect(await loadFrameFont("Inter Variable")).toBeNull()
  })

  it("has nothing when the file is redirected", async () => {
    useSheets([interSheet])
    vi.stubGlobal(
      "fetch",
      vi.fn(async (_url: string, init?: RequestInit) => {
        if (init?.redirect === "error") throw new TypeError("redirected")
        return new Response(woff2(6), { status: 200 })
      })
    )
    expect(await loadFrameFont("Inter Variable")).toBeNull()
  })

  it("has nothing when the file cannot be read", async () => {
    useSheets([interSheet])
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("", { status: 404 }))
    )
    expect(await loadFrameFont("Inter Variable")).toBeNull()
  })
})

describe("useFrameFont", () => {
  it("gives the bundled font's file once it is read", async () => {
    useSheets([interSheet])
    mockFetch(6)
    const { result } = renderHook(() =>
      useFrameFont('"Inter Variable", system-ui, sans-serif')
    )
    expect(result.current).toBeNull()
    await waitFor(() => expect(result.current?.family).toBe("Inter Variable"))
  })

  it("gives nothing for a system font", async () => {
    useSheets([interSheet])
    const fetchMock = mockFetch(6)
    const { result } = renderHook(() => useFrameFont("system-ui, sans-serif"))
    await Promise.resolve()
    expect(result.current).toBeNull()
    expect(fetchMock).not.toHaveBeenCalled()
  })
})
