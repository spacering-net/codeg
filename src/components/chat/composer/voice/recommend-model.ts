import type { VoiceStatus } from "@/lib/voice/types"

const ALL_ROUND = "cohere-transcribe-2-nano-q8"
/** Better at Chinese with English words in it, but slow without a graphics
 *  card. */
const CHINESE = "qwen3-asr-0.6b-q8"

/**
 * The id of the model to offer first, for the language Codeg is shown in
 * (`zh-CN`, `en`, …). `null` only when there is none to choose from.
 */
export function recommendModel(
  status: Pick<VoiceStatus, "gpuExpected" | "models">,
  uiLocale: string
): string | null {
  const wanted =
    status.gpuExpected && /^zh/i.test(uiLocale) ? CHINESE : ALL_ROUND
  const model =
    status.models.find((candidate) => candidate.id === wanted) ??
    status.models[0]
  return model?.id ?? null
}
