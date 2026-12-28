import { act, renderHook } from "@testing-library/react"
import { beforeEach, describe, expect, it } from "vitest"

import type { ConfigOption, DisabledReason } from "@/lib/agent-contract"
import type { SessionConfigOptionInfo } from "@/lib/types"
import {
  resetConversationRuntimeStore,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"

import {
  composerOptions,
  optionLock,
  useComposerOptions,
} from "./composer-options"

const MODEL: ConfigOption = {
  id: "model",
  name: "Model",
  category: "model",
  apply: "idle_only",
  value_source: "reported",
  recommended: "sonnet",
  type: "select",
  value: "opus",
  choices: [
    { value: "opus", name: "Opus" },
    { value: "sonnet", name: "Sonnet", description: "Balanced" },
  ],
}
const FAST: ConfigOption = {
  id: "fast",
  name: "Fast",
  category: "speed",
  apply: "live",
  value_source: "reported",
  type: "boolean",
  value: true,
}

const PUBLISHED: SessionConfigOptionInfo = {
  id: "model",
  name: "Model (ACP)",
  description: null,
  category: "model",
  kind: {
    type: "select",
    current_value: "opus",
    options: [{ value: "opus", name: "Opus", description: null }],
    groups: [],
  },
}

describe("optionLock", () => {
  it("holds an idle-only option for the length of a turn", () => {
    expect(optionLock(MODEL, true)).toBe("after_turn")
    expect(optionLock(MODEL, false)).toBeNull()
  })

  it("leaves a live option open during one", () => {
    expect(optionLock(FAST, true)).toBeNull()
  })

  it.each<[DisabledReason, string]>([
    ["available_after_session_start", "session_start"],
    ["set_when_session_starts", "session_start"],
    ["models_loading", "models_loading"],
    ["sign_in_for_models", "sign_in"],
    ["other", "other"],
  ])("gives the agent's own reason %s, turn or not", (reason, lock) => {
    const option = { ...MODEL, disabled_reason: reason }
    expect(optionLock(option, false)).toBe(lock)
    expect(optionLock(option, true)).toBe(lock)
  })
})

describe("composerOptions", () => {
  it("is what the connection published while the session reports none", () => {
    expect(composerOptions([PUBLISHED], null, true)).toEqual([PUBLISHED])
  })

  it("adds the lock and the recommended value to a published option", () => {
    const [option] = composerOptions([PUBLISHED], [MODEL], true) ?? []
    expect(option).toEqual({
      ...PUBLISHED,
      recommended_value: "sonnet",
      lock: "after_turn",
    })
  })

  it("keeps the recommended value the connection published", () => {
    const published = { ...PUBLISHED, recommended_value: "opus" }
    const [option] = composerOptions([published], [MODEL], false) ?? []
    expect(option).toBe(published)
  })

  it("leaves the agent's mode to the mode selector", () => {
    const mode = { ...MODEL, id: "mode", category: "mode" as const }
    expect(composerOptions([], [mode], false)).toEqual([])
    expect(composerOptions([PUBLISHED], [mode], false)).toEqual([PUBLISHED])
  })
})

describe("useComposerOptions", () => {
  beforeEach(() => resetConversationRuntimeStore())

  const report = (connectionId: string, options: ConfigOption[]) =>
    act(() => {
      useConversationRuntimeStore
        .getState()
        .actions.setTranscript(
          5,
          transcriptFromSnapshot({ seq: 1, session: { options } }, connectionId)
        )
    })

  const base = {
    runtimeConversationId: 5,
    connectionId: "conn-1" as string | null,
    published: [PUBLISHED] as SessionConfigOptionInfo[] | null,
    turnOpen: false,
  }

  it("locks an idle-only option when a turn opens and frees it at its end", () => {
    report("conn-1", [MODEL])
    const { result, rerender } = renderHook(
      (props: typeof base) => useComposerOptions(props),
      { initialProps: base }
    )
    expect(result.current.configOptions[0]?.lock).toBeUndefined()
    rerender({ ...base, turnOpen: true })
    expect(result.current.configOptions[0]?.lock).toBe("after_turn")
    rerender(base)
    expect(result.current.configOptions[0]?.lock).toBeUndefined()
  })

  it("ignores the state another connection left", () => {
    report("conn-0", [MODEL])
    const { result } = renderHook(() =>
      useComposerOptions({ ...base, turnOpen: true })
    )
    expect(result.current.configOptions).toEqual([PUBLISHED])
  })

  it("says when the models wait for a sign-in", () => {
    report("conn-1", [{ ...MODEL, disabled_reason: "sign_in_for_models" }])
    const { result } = renderHook(() => useComposerOptions(base))
    expect(result.current.modelsNeedSignIn).toBe(true)
  })
})
