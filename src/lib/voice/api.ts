// The voice commands (`src-tauri/src/commands/voice.rs`). They go to this
// window's own process or server, also when the window shows a remote
// workspace: that is where the person, the microphone and the engine are.

import { extractAppCommandError } from "@/lib/app-error"
import {
  getActiveRemoteConnectionId,
  getShellTransport,
  isDesktop,
  type UnsubscribeFn,
} from "@/lib/transport"

import {
  VOICE_ERROR_CODES,
  VOICE_MODEL_EVENT,
  VOICE_SETTINGS_EVENT,
  type MicPermission,
  type VoiceAppendResult,
  type VoiceCloudSettings,
  type VoiceErrorCode,
  type VoiceModel,
  type VoicePolishRequest,
  type VoiceSettings,
  type VoiceStartParams,
  type VoiceStartResult,
  type VoiceStatus,
  type VoiceTranscript,
} from "./types"

/** The engine's own watchdogs end a recognition long before this. */
const FINISH_TIMEOUT_MS = 10 * 60_000
/** The cloud's deadline (30 s and the upload) ends the test before this. */
const CLOUD_TEST_TIMEOUT_MS = 120_000

const call = <T>(
  command: string,
  args?: Record<string, unknown>,
  options?: { timeoutMs?: number; signal?: AbortSignal }
): Promise<T> => getShellTransport().call<T>(command, args, options)

export const voiceGetStatus = () => call<VoiceStatus>("voice_get_status")

export const voiceGetSettings = () => call<VoiceSettings>("voice_get_settings")

/** Answers with what was stored: trimmed, over-long parts cut. */
export const voiceSetSettings = (settings: VoiceSettings) =>
  call<VoiceSettings>("voice_set_settings", { settings })

/** Returns at once; the progress comes as {@link onVoiceModel}. */
export const voiceModelDownload = (modelId: string) =>
  call<VoiceModel>("voice_model_download", { modelId })

export const voiceModelCancel = (modelId: string) =>
  call<void>("voice_model_cancel", { modelId })

export const voiceModelDelete = (modelId: string) =>
  call<void>("voice_model_delete", { modelId })

/** Load the model ahead of a recording. */
export const voicePrepare = () => call<void>("voice_prepare")

/** Recognize a short built-in recording with cloud settings not yet saved. */
export const voiceCloudTest = (settings: VoiceCloudSettings) =>
  call<VoiceTranscript>(
    "voice_cloud_test",
    { settings },
    { timeoutMs: CLOUD_TEST_TIMEOUT_MS }
  )

export const voiceStart = (params: VoiceStartParams) =>
  call<VoiceStartResult>("voice_start", { params })

/** `offset`: the first sample's place in the recording. */
export function voiceAppend(
  params: { sessionId: string; offset: number },
  pcm: Int16Array,
  options?: { signal?: AbortSignal }
): Promise<VoiceAppendResult> {
  const transport = getShellTransport()
  if (!transport.callBinary) {
    return Promise.reject(new Error("This window cannot send audio"))
  }
  return transport.callBinary<VoiceAppendResult>(
    "voice_append",
    params,
    pcmBytes(pcm),
    options
  )
}

export const voiceFinish = (
  params: { sessionId: string; totalSamples: number },
  options?: { signal?: AbortSignal }
) =>
  call<VoiceTranscript>(
    "voice_finish",
    { params },
    { timeoutMs: FINISH_TIMEOUT_MS, signal: options?.signal }
  )

/** `folderPath`: the project the text is dictated in, whose limits count. The
 *  text is polished on this computer, which has no limits for a project of the
 *  computer a remote window shows. */
export const voicePolishPrepare = (folderPath: string | null) =>
  call<{ polishId: string }>("voice_polish_prepare", {
    folderPath: getActiveRemoteConnectionId() === null ? folderPath : null,
  })

export const voicePolish = (request: VoicePolishRequest) =>
  call<{ text: string }>("voice_polish", { request })

/** `id`: a recording's or a polish's. One already over is nothing to do. */
export const voiceCancel = (id: string) => call<void>("voice_cancel", { id })

/**
 * The system's microphone permission for this desktop app, after asking for
 * it when `request` and it was never asked. `unsupported` in a browser and
 * wherever the webview alone decides.
 */
export const voiceMicPermission = (request: boolean): Promise<MicPermission> =>
  isDesktop()
    ? call<MicPermission>("voice_mic_permission", { request })
    : Promise.resolve("unsupported")

/** Opens the system's microphone settings (desktop only). */
export const voiceOpenMicSettings = (): Promise<void> =>
  isDesktop() ? call<void>("voice_open_mic_settings") : Promise.resolve()

export const onVoiceModel = (
  handler: (model: VoiceModel) => void
): Promise<UnsubscribeFn> =>
  getShellTransport().subscribe<VoiceModel>(VOICE_MODEL_EVENT, handler)

export const onVoiceSettings = (handler: () => void): Promise<UnsubscribeFn> =>
  getShellTransport().subscribe<unknown>(VOICE_SETTINGS_EVENT, () => handler())

/** The samples as little-endian bytes. */
export function pcmBytes(pcm: Int16Array): Uint8Array {
  const bytes = new Uint8Array(pcm.length * 2)
  const view = new DataView(bytes.buffer)
  for (let i = 0; i < pcm.length; i++) view.setInt16(i * 2, pcm[i], true)
  return bytes
}

/**
 * What a failed voice call says went wrong. `null`: nothing of voice's own —
 * the call did not get there or back (offline, timed out), so trying again
 * may help.
 */
export function voiceErrorCode(error: unknown): VoiceErrorCode | null {
  const key = extractAppCommandError(error)?.i18n_key
  if (!key?.startsWith("voice.")) return null
  const code = key.slice("voice.".length)
  return VOICE_ERROR_CODES.find((known) => known === code) ?? "internal"
}
