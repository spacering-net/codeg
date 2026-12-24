import { openSettingsWindow } from "@/lib/api"
import type { VoiceProblem } from "@/lib/voice/types"

/** The key of a problem's wording, under `Voice.errors`. */
export function problemKey(
  problem: VoiceProblem
): VoiceProblem | "engine_missing_dev" {
  return problem === "engine_missing" && process.env.NODE_ENV === "development"
    ? "engine_missing_dev"
    : problem
}

const FIXED_IN_SETTINGS: ReadonlySet<VoiceProblem> = new Set<VoiceProblem>([
  "not_configured",
  "engine_missing",
  "model_missing",
  "out_of_memory",
  "engine_failed",
  "unauthorized",
  "forbidden",
  "cloud_not_found",
  "cloud_rejected",
  "mic_missing",
  "mic_silent",
])

/** Whether the voice settings are where to do something about it. */
export function isFixedInSettings(problem: VoiceProblem): boolean {
  return FIXED_IN_SETTINGS.has(problem)
}

export function openVoiceSettings(): void {
  openSettingsWindow("voice").catch((error: unknown) => {
    console.error("[voice] could not open the settings:", error)
  })
}
