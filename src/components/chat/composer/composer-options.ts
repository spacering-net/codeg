import { useMemo } from "react"

import type { ConfigOption, DisabledReason } from "@/lib/agent-contract"
import type { ComposerConfigOption, OptionLock } from "@/lib/session-settings"
import type { SessionConfigOptionInfo } from "@/lib/types"
import {
  selectSessionView,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"

// What the session's own state (`SessionView.options`) adds to the options the
// connection published, which are the list shown: when a change takes effect,
// what the agent recommends, and why one can't be changed now.

const LOCK_OF_REASON: Record<DisabledReason, OptionLock> = {
  available_after_session_start: "session_start",
  set_when_session_starts: "session_start",
  models_loading: "models_loading",
  sign_in_for_models: "sign_in",
  other: "other",
}

/** Why `option` can't be changed now, or `null` when it can. */
export function optionLock(
  option: ConfigOption,
  turnOpen: boolean
): OptionLock | null {
  if (option.disabled_reason) return LOCK_OF_REASON[option.disabled_reason]
  // The agent takes it between turns only; asked for during one, the
  // backend answers that nothing was done.
  if (option.apply === "idle_only" && turnOpen) return "after_turn"
  return null
}

/** `published`, what the connection published, with what the session state
 *  adds to each. */
export function composerOptions(
  published: readonly SessionConfigOptionInfo[],
  reported: readonly ConfigOption[] | null,
  turnOpen: boolean
): ComposerConfigOption[] {
  if (reported === null) return [...published]
  const byId = new Map(reported.map((option) => [option.id, option]))
  return published.map((info) => {
    const option = byId.get(info.id)
    if (!option) return info
    const lock = optionLock(option, turnOpen)
    const recommended = info.recommended_value ?? option.recommended ?? null
    if (lock === null && recommended === (info.recommended_value ?? null)) {
      return info
    }
    return {
      ...info,
      recommended_value: recommended,
      ...(lock === null ? {} : { lock }),
    }
  })
}

export interface ComposerOptions {
  configOptions: ComposerConfigOption[]
  /** The models can't be listed until the agent is signed in. */
  modelsNeedSignIn: boolean
}

export function useComposerOptions({
  runtimeConversationId,
  connectionId,
  published,
  turnOpen,
}: {
  /** The runtime session shown. */
  runtimeConversationId: number
  /** Its live connection; `null` while there is none for this composer. */
  connectionId: string | null
  published: SessionConfigOptionInfo[] | null
  turnOpen: boolean
}): ComposerOptions {
  // Only while it is this connection's state: a past one's says nothing of
  // what can be changed now.
  const reported = useConversationRuntimeStore((s) =>
    connectionId !== null &&
    s.byConversationId.get(runtimeConversationId)?.transcript?.connectionId ===
      connectionId
      ? (selectSessionView(s, runtimeConversationId)?.options ?? null)
      : null
  )
  return useMemo(() => {
    const configOptions = composerOptions(published ?? [], reported, turnOpen)
    return {
      configOptions,
      modelsNeedSignIn: configOptions.some((o) => o.lock === "sign_in"),
    }
  }, [published, reported, turnOpen])
}
