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
  it("is none for one the agent says nothing against", () => {
    expect(optionLock(MODEL)).toBeNull()
  })

  it.each<[DisabledReason, string]>([
    ["available_after_session_start", "session_start"],
    ["set_when_session_starts", "session_start"],
    ["models_loading", "models_loading"],
    ["sign_in_for_models", "sign_in"],
    ["other", "other"],
  ])("gives the agent's own reason %s", (reason, lock) => {
    expect(optionLock({ ...MODEL, disabled_reason: reason })).toBe(lock)
  })
})

describe("composerOptions", () => {
  it("is what the connection published while the session reports none", () => {
    expect(composerOptions([PUBLISHED], null, false)).toEqual([PUBLISHED])
  })

  it("has any pick wait for the turn until the session says which can't", () => {
    expect(composerOptions([PUBLISHED], null, true, { model: "opus" })).toEqual(
      [{ ...PUBLISHED, afterTurn: true, waiting: true }]
    )
  })

  it("adds the lock and the recommended value to a published option", () => {
    const loading = { ...MODEL, disabled_reason: "models_loading" as const }
    expect(composerOptions([PUBLISHED], [loading], true)).toEqual([
      { ...PUBLISHED, recommended_value: "sonnet", lock: "models_loading" },
    ])
  })

  it("has a pick of an idle-only option wait for the turn, and only of one", () => {
    const fast: SessionConfigOptionInfo = {
      id: "fast",
      name: "Fast",
      kind: { type: "boolean", current_value: true },
    }
    const during = (turnOpen: boolean, held: Record<string, string>) =>
      composerOptions([PUBLISHED, fast], [MODEL, FAST], turnOpen, held).map(
        ({ afterTurn, waiting }) => ({ afterTurn, waiting })
      )
    const picks = { model: "opus", fast: "true" }
    expect(during(false, picks)).toEqual([{}, {}])
    expect(during(true, {})).toEqual([{ afterTurn: true }, {}])
    expect(during(true, picks)).toEqual([
      { afterTurn: true, waiting: true },
      {},
    ])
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

  it("marks an idle-only option for the length of a turn", () => {
    report("conn-1", [MODEL])
    const { result, rerender } = renderHook(
      (props: typeof base) => useComposerOptions(props),
      { initialProps: base }
    )
    expect(result.current.configOptions[0]?.afterTurn).toBeUndefined()
    rerender({ ...base, turnOpen: true })
    expect(result.current.configOptions[0]?.afterTurn).toBe(true)
    expect(result.current.configOptions[0]?.lock).toBeUndefined()
    rerender(base)
    expect(result.current.configOptions[0]?.afterTurn).toBeUndefined()
  })

  it("ignores the state another connection left", () => {
    report("conn-0", [MODEL])
    const { result } = renderHook(() =>
      useComposerOptions({ ...base, turnOpen: true })
    )
    expect(result.current.configOptions).toEqual([
      { ...PUBLISHED, afterTurn: true },
    ])
  })

  it("says when the models wait for a sign-in", () => {
    report("conn-1", [{ ...MODEL, disabled_reason: "sign_in_for_models" }])
    const { result } = renderHook(() => useComposerOptions(base))
    expect(result.current.modelsNeedSignIn).toBe(true)
  })
})
