// @vitest-environment node

import { describe, expect, it } from "vitest"

import { b64uDecode, utf8Decode } from "../proto/bytes.ts"
import {
  codegAppLink,
  pageAcceptsHost,
  pageHostId,
  pastedPairingFragment,
} from "./pairing-link.ts"

const HOST_A = "fvyrmqvxe2yeialcpsu7xlbs6u"
const HOST_B = "bbbbbbbbbbbbbbbbbbbbbbbbba"

describe("pageHostId", () => {
  it("reads a host id from the first label", () => {
    expect(pageHostId(`${HOST_A}.cn.relay.codeg.app`)).toBe(HOST_A)
    expect(pageHostId(`${HOST_A.toUpperCase()}.cn.relay.example`)).toBe(HOST_A)
  })

  it("finds none in a self-hosted address", () => {
    expect(pageHostId("relay.example.com")).toBeNull()
    expect(pageHostId("localhost")).toBeNull()
    expect(pageHostId("127.0.0.1")).toBeNull()
    // 26 base32 characters, but not a valid host id (last character).
    expect(pageHostId(`${"b".repeat(25)}b.relay.example`)).toBeNull()
    // A host id further down is not the page's.
    expect(pageHostId(`www.${HOST_A}.relay.example`)).toBeNull()
  })
})

describe("pageAcceptsHost", () => {
  it("binds a per-computer page to its computer", () => {
    const page = `${HOST_A}.cn.relay.codeg.app`
    expect(pageAcceptsHost(page, HOST_A)).toBe(true)
    expect(pageAcceptsHost(page, HOST_B)).toBe(false)
  })

  it("leaves a self-hosted page unchanged", () => {
    expect(pageAcceptsHost("relay.example.com", HOST_A)).toBe(true)
    expect(pageAcceptsHost("relay.example.com", HOST_B)).toBe(true)
  })
})

describe("codegAppLink", () => {
  it("wraps the whole link in an address the app claims", () => {
    const link = "https://relay.example.com:8443/?hl=ja#pair=eyJ2IjoxfQ"
    const [page, data] = codegAppLink(link).split("#d=")
    expect(page).toBe("https://codeg.app/add")
    expect(JSON.parse(utf8Decode(b64uDecode(data)))).toEqual({ v: 2, link })
  })
})

describe("pastedPairingFragment", () => {
  const page = "https://relay.example.com"
  const fragment = "#pair=eyJ2IjoxfQ"

  it("takes a link of this page's origin", () => {
    for (const link of [
      `${page}/${fragment}`,
      `  ${page}/${fragment}\n`,
      `${page}${fragment}`,
      `HTTPS://Relay.Example.com:443/${fragment}`,
    ]) {
      expect(pastedPairingFragment(link, page)).toEqual({
        ok: true,
        fragment,
        locale: null,
      })
    }
  })

  it("takes the language a link names", () => {
    expect(pastedPairingFragment(`${page}/?hl=zh-cn${fragment}`, page)).toEqual(
      { ok: true, fragment, locale: "zh-CN" }
    )
    expect(pastedPairingFragment(`${page}/?hl=xx${fragment}`, page)).toEqual({
      ok: true,
      fragment,
      locale: null,
    })
    expect(
      pastedPairingFragment(`https://other.example.com/?hl=en${fragment}`, page)
    ).toEqual({ ok: false, reason: "origin" })
  })

  it("refuses another origin", () => {
    for (const link of [
      `https://other.example.com/${fragment}`,
      `https://relay.example.com.evil.example/${fragment}`,
      `http://relay.example.com/${fragment}`,
      `https://relay.example.com:8443/${fragment}`,
      `https://relay.example.com/x/${fragment}`,
      `https://user@relay.example.com/${fragment}`,
      fragment,
    ]) {
      expect(pastedPairingFragment(link, page)).toEqual({
        ok: false,
        reason: "origin",
      })
    }
  })

  it("refuses what is not a pairing link", () => {
    expect(pastedPairingFragment("", page)).toEqual({
      ok: false,
      reason: "bad_link",
    })
    expect(pastedPairingFragment(page, page)).toEqual({
      ok: false,
      reason: "bad_link",
    })
    expect(pastedPairingFragment(`${page}/#section`, page)).toEqual({
      ok: false,
      reason: "bad_link",
    })
  })
})
