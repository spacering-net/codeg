import { useCallback, useState } from "react"

import type { ComposerVoice } from "@/lib/voice/use-composer-voice"

type InterceptSend = ComposerVoice["interceptSend"]

export interface DictationSend {
  /** Text is on its way into the box, so an empty one can be sent. */
  dictating: boolean
  /** For the composer's prop of that name. */
  onDictation: (interceptSend: InterceptSend | null) => void
  /** Runs `submit` now, or once the dictated text is in (see
   *  `ComposerVoice.interceptSend`). The send key needs none of this: the
   *  composer does the same for its `onSubmit`. */
  send: (submit: () => void) => void
}

/** For a host of `TaskMessageComposer` with send buttons outside of it. */
export function useDictationSend(): DictationSend {
  const [intercept, setIntercept] = useState<InterceptSend | null>(null)
  const onDictation = useCallback(
    (interceptSend: InterceptSend | null) => setIntercept(() => interceptSend),
    []
  )
  const send = useCallback(
    (submit: () => void) => {
      if (!intercept?.(submit)) submit()
    },
    [intercept]
  )
  return { dictating: intercept !== null, onDictation, send }
}
