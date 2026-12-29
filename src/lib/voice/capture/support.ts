import { loadNativeShellInfo } from "@/lib/native-shell"
import { isNativeShell } from "@/lib/transport/detect"

import { voiceMicPermission } from "../api"
import type { MicProblem } from "../types"
import { MicError } from "./errors"

/** Whether the mobile app passes the microphone on; `null` until it said. */
let appHasMicrophone: boolean | null = null

async function askApp(): Promise<void> {
  const info = await loadNativeShellInfo()
  if (info) appHasMicrophone = info.features.includes("microphone")
}

/** What is known to be wrong before asking for the microphone; `null` when
 *  nothing is. Cheap, and never prompts. */
export function micProblemNow(): MicProblem | null {
  if (typeof window === "undefined") return null
  const inApp = isNativeShell()
  if (inApp) {
    // Known by the next time; `prepareMicrophone` waits for the answer.
    if (appHasMicrophone === null) void askApp()
    if (appHasMicrophone === false) return "mic_app_outdated"
  }
  if (
    typeof navigator.mediaDevices?.getUserMedia === "function" &&
    typeof window.AudioContext === "function" &&
    typeof window.AudioWorkletNode === "function"
  ) {
    return null
  }
  if (window.isSecureContext === false) return "mic_insecure"
  // iOS hides the whole interface from an app built without the microphone.
  return inApp && appHasMicrophone === null
    ? "mic_app_outdated"
    : "mic_unsupported"
}

/** Settles all that comes before `getUserMedia`; throws what forbids it. */
export async function prepareMicrophone(): Promise<void> {
  if (isNativeShell()) await askApp()
  const problem = micProblemNow()
  if (problem) throw new MicError(problem)
  // macOS may hand an app without permission a silent recording and no
  // error, so the system is asked first. If it cannot say, the webview has
  // the last word.
  const permission = await voiceMicPermission(true).catch(() => null)
  if (permission === "denied") throw new MicError("mic_denied")
}
