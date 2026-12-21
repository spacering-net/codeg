import { afterEach, describe, expect, it } from "vitest"

import {
  SRN_ACCOUNT_MOBILE_PATH,
  SRN_ACCOUNT_SETTINGS_PATH,
  SRN_SIGN_IN_FROM_KEY,
  forgetSignInOrigin,
  noteSignInOrigin,
  takeSignInReturnPath,
} from "./return-to"

afterEach(() => localStorage.clear())

describe("the sign-in's way back", () => {
  it("leads to Settings → System by default", () => {
    expect(takeSignInReturnPath()).toBe(SRN_ACCOUNT_SETTINGS_PATH)
    expect(SRN_ACCOUNT_SETTINGS_PATH).toBe("/settings/system")
  })

  it("leads back to the phone's settings tab, once", () => {
    expect(SRN_ACCOUNT_MOBILE_PATH).toBe("/mobile?tab=settings")
    for (const pathname of ["/mobile", "/mobile/", "/mobile.html"]) {
      noteSignInOrigin(pathname)
      expect(takeSignInReturnPath()).toBe(SRN_ACCOUNT_MOBILE_PATH)
      // Used up.
      expect(localStorage.getItem(SRN_SIGN_IN_FROM_KEY)).toBeNull()
      expect(takeSignInReturnPath()).toBe(SRN_ACCOUNT_SETTINGS_PATH)
    }
  })

  it("forgets the phone once a sign-in starts anywhere else", () => {
    noteSignInOrigin("/mobile")
    noteSignInOrigin("/settings/system")
    expect(takeSignInReturnPath()).toBe(SRN_ACCOUNT_SETTINGS_PATH)
  })

  it("forgets the phone when the sign-in never started", () => {
    noteSignInOrigin("/mobile")
    forgetSignInOrigin()
    expect(takeSignInReturnPath()).toBe(SRN_ACCOUNT_SETTINGS_PATH)
  })
})
