import { describe, expect, it } from "vitest"

import {
  acpErrorNotifiesDesktop,
  connectErrorCode,
  cursorUntrustedFolder,
  declinedTrustFolder,
  isFailedTurnVerdict,
  isSessionLoadFailure,
  isTurnFailureCode,
  rejectedPromptText,
  routeAcpError,
} from "./acp-error-presentation"

describe("isSessionLoadFailure", () => {
  it("knows the reasons a saved session does not open", () => {
    expect(isSessionLoadFailure("session_other_folder")).toBe(true)
    expect(isSessionLoadFailure("session_busy")).toBe(true)
    expect(isSessionLoadFailure("process_exited")).toBe(false)
    expect(isSessionLoadFailure(null)).toBe(false)
  })
})

describe("routeAcpError", () => {
  it("keeps session-state failures as the session's own error", () => {
    for (const code of [
      "initialize_timeout",
      "process_exited",
      "turn_failed_refusal",
      "turn_failed_empty",
      "turn_failed_auth_required",
    ]) {
      expect(routeAcpError(code)).toMatchObject({
        kind: "session",
        level: "error",
      })
    }
  })

  it("defaults unknown and absent codes to the conservative session error", () => {
    const fallback = { kind: "session", level: "error", rawAsDetail: false }
    expect(routeAcpError("some_future_code")).toEqual(fallback)
    expect(routeAcpError(null)).toEqual(fallback)
    expect(routeAcpError(undefined)).toEqual(fallback)
    expect(routeAcpError("")).toEqual(fallback)
  })

  it("treats the answer to a click as that and nothing more", () => {
    expect(routeAcpError("set_mode_failed")).toMatchObject({
      kind: "action",
      level: "error",
    })
    expect(routeAcpError("set_config_option_failed")).toMatchObject({
      kind: "action",
      level: "error",
    })
    expect(routeAcpError("goal_control_failed")).toMatchObject({
      kind: "action",
      level: "error",
    })
    expect(routeAcpError("grok_model_switch_incompatible_agent")).toMatchObject(
      { kind: "action", level: "warning" }
    )
    expect(routeAcpError("image_dropped")).toMatchObject({
      kind: "action",
      level: "warning",
    })
  })

  it("leaves a failure the transcript's card shows to that card", () => {
    const route = routeAcpError("compaction_failed")
    expect(route.kind).toBe("transcript")
    expect(acpErrorNotifiesDesktop(route)).toBe(false)
  })

  it("sends an outdated agent runtime to its settings, with the instructions", () => {
    // The localized line says only that the runtime is too old; the backend's
    // message says which version is needed and how to install it.
    expect(routeAcpError("agent_runtime_outdated")).toEqual({
      kind: "session",
      level: "error",
      rawAsDetail: true,
      opensAgentSettings: true,
    })
    expect(routeAcpError("process_exited").opensAgentSettings).toBeFalsy()
  })

  it("says what keeps a session off the connection it was started for", () => {
    expect(routeAcpError("source_not_in_effect")).toEqual({
      kind: "session",
      level: "error",
      rawAsDetail: true,
      opensAgentSettings: true,
    })
  })

  it("reports a session without any model as its standing error", () => {
    expect(routeAcpError("no_model_listed")).toEqual({
      kind: "session",
      level: "error",
      rawAsDetail: false,
    })
  })

  it("keeps a session restored as new as an amber session state", () => {
    expect(routeAcpError("session_load_fallback")).toMatchObject({
      kind: "session",
      level: "warning",
      rawAsDetail: true,
    })
  })

  it("keeps the raw reason where the localized line drops it", () => {
    // The localized line for these names only the agent; the backend's own
    // reason must not be lost.
    for (const code of [
      "set_mode_failed",
      "set_config_option_failed",
      "goal_control_failed",
      "image_dropped",
      "session_load_fallback",
    ]) {
      expect(routeAcpError(code).rawAsDetail).toBe(true)
    }
    // …while this one's localized sentence is complete on its own.
    expect(
      routeAcpError("grok_model_switch_incompatible_agent").rawAsDetail
    ).toBe(false)
  })
})

describe("acpErrorNotifiesDesktop", () => {
  it("notifies only for a session that broke", () => {
    expect(acpErrorNotifiesDesktop(routeAcpError("process_exited"))).toBe(true)
    expect(acpErrorNotifiesDesktop(routeAcpError(null))).toBe(true)
    expect(
      acpErrorNotifiesDesktop(routeAcpError("session_load_fallback"))
    ).toBe(false)
    expect(acpErrorNotifiesDesktop(routeAcpError("set_mode_failed"))).toBe(
      false
    )
  })
})

describe("isTurnFailureCode", () => {
  it("recognizes codeg's verdicts on a failed turn", () => {
    for (const code of [
      "turn_failed_refusal",
      "turn_failed_empty",
      "turn_failed_empty_protocol",
      "turn_failed_auth_required",
    ]) {
      expect(isTurnFailureCode(code)).toBe(true)
    }
  })

  it("leaves every other failure alone", () => {
    for (const code of [
      "process_exited",
      "initialize_timeout",
      "session_load_fallback",
      "",
      null,
      undefined,
    ]) {
      expect(isTurnFailureCode(code)).toBe(false)
    }
  })
})

describe("isFailedTurnVerdict", () => {
  it("is the verdicts where nothing came back or the agent would not run", () => {
    for (const code of [
      "turn_failed_auth_required",
      "turn_failed_empty",
      "turn_failed_empty_protocol",
      "turn_failed_empty_metadata",
      "turn_failed_max_tokens",
      "turn_failed_context_full",
      "turn_failed_unknown",
    ]) {
      expect(isFailedTurnVerdict(code)).toBe(true)
    }
  })

  it("is not a turn that ended early with output, nor any other code", () => {
    for (const code of [
      "turn_failed_refusal",
      "turn_failed_max_turn_requests",
      "set_mode_failed",
      null,
      undefined,
    ]) {
      expect(isFailedTurnVerdict(code)).toBe(false)
    }
  })
})

describe("rejectedPromptText", () => {
  it("drops the prefix the backend's protocol error adds", () => {
    expect(rejectedPromptText("ACP protocol error: API key expired.")).toBe(
      "API key expired."
    )
  })

  it("leaves any other message as it is", () => {
    expect(rejectedPromptText("API key expired.")).toBe("API key expired.")
  })
})

describe("cursorUntrustedFolder", () => {
  it("reads the folder back verbatim after the backend's fixed prefix", () => {
    for (const path of [
      "/Users/me/my proj",
      "C:\\Users\\me\\a: b",
      "/tmp/Cursor workspace trust required: x",
    ]) {
      expect(
        cursorUntrustedFolder(`Cursor workspace trust required: ${path}`)
      ).toBe(path)
    }
  })

  it("is null for any other message", () => {
    expect(cursorUntrustedFolder("Cursor workspace trust required: ")).toBe(
      null
    )
    expect(
      cursorUntrustedFolder(
        "Invalid request: Workspace Trust Required: /p is not trusted."
      )
    ).toBe(null)
  })
})

describe("declinedTrustFolder", () => {
  it("reads the folder out of the backend's message", () => {
    for (const path of [
      "/repo",
      "C:\\Users\\me\\my repo",
      "/a is not trusted",
    ]) {
      expect(declinedTrustFolder(`the folder ${path} is not trusted`)).toBe(
        path
      )
    }
  })

  it("is null for any other message", () => {
    expect(declinedTrustFolder("the folder is not trusted")).toBeNull()
    expect(declinedTrustFolder("process exited")).toBeNull()
  })

  it("belongs to a session warning, which calls nobody back", () => {
    expect(routeAcpError("workspace_trust_declined")).toEqual({
      kind: "session",
      level: "warning",
      rawAsDetail: false,
    })
  })
})

describe("connectErrorCode", () => {
  const refused = { code: "task_execution_failed", message: "in use" }

  it("reads the code the server names the reason by", () => {
    expect(
      connectErrorCode({ ...refused, i18n_key: "acpConnect.session_busy" })
    ).toBe("session_busy")
  })

  it("is null for any other error", () => {
    expect(connectErrorCode(refused)).toBeNull()
    expect(
      connectErrorCode({ ...refused, i18n_key: "errors.upload.tooLarge" })
    ).toBeNull()
    expect(connectErrorCode("ACP protocol error: boom")).toBeNull()
    expect(connectErrorCode(new Error("Request timed out"))).toBeNull()
  })
})
