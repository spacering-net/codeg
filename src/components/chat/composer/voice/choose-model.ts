import { voiceModelDownload } from "@/lib/voice/api"
import {
  refreshVoice,
  saveVoiceSettings,
  useVoiceStore,
} from "@/lib/voice/store"

/** Makes this machine recognize, with this model. */
export async function chooseModel(modelId: string): Promise<void> {
  const { settings } = useVoiceStore.getState()
  if (!settings) return
  await saveVoiceSettings({
    ...settings,
    engine: "local",
    local: { ...settings.local, modelId },
  })
}

let stopWaiting: (() => void) | null = null

/**
 * Downloads a model and chooses it once it is there — also when the panel
 * was closed meanwhile, so the next press records. Resolves when the
 * download has started.
 */
export async function downloadAndChoose(modelId: string): Promise<void> {
  stopWaiting?.()
  const engineBefore = useVoiceStore.getState().settings?.engine ?? null
  let underWay = false
  const unsubscribe = useVoiceStore.subscribe(({ settings, status }) => {
    const state = status?.models.find((model) => model.id === modelId)?.state
    if (state === "downloading" || state === "verifying") {
      underWay = true
    } else if (state === "ready") {
      stop()
      // Not over a choice made in the settings since.
      if ((settings?.engine ?? null) !== engineBefore) return
      chooseModel(modelId).catch((error: unknown) => {
        // The panel offers the model to use, then.
        console.warn("[voice] could not choose the model:", error)
      })
    } else if (underWay) {
      // Cancelled or failed.
      stop()
    }
  })
  const stop = () => {
    unsubscribe()
    if (stopWaiting === stop) stopWaiting = null
  }
  stopWaiting = stop
  try {
    const model = await voiceModelDownload(modelId)
    // It was there already: no event will say so.
    if (model.state === "ready") await refreshVoice()
  } catch (error) {
    stop()
    throw error
  }
}
