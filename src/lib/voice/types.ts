// The voice feature's wire types: the mirror of
// `src-tauri/crates/codeg-core/src/voice/types.rs` (field by field), of
// `codeg-work/src/voice_polish/mod.rs`, and of `src/commands/voice_mic.rs`.

import type { AssistantAgentConfig } from "@/lib/types"

/** Samples per second of every sample in the voice feature. */
export const SAMPLE_RATE = 16_000
/** The most samples one `voice_append` may carry. */
export const MAX_CHUNK_SAMPLES = 5 * SAMPLE_RATE
/** The longest recording. */
export const MAX_RECORDING_SECONDS = 10 * 60

export const MAX_TERMS = 100
export const MAX_TERM_CHARS = 50
export const MAX_TERM_HEARD = 8

/** Payload: the {@link VoiceModel}. */
export const VOICE_MODEL_EVENT = "voice://model"
/** Payload: none; read the settings again. */
export const VOICE_SETTINGS_EVENT = "voice://settings"

export type VoiceEngineKind = "local" | "cloud"

export interface VoiceTerm {
  word: string
  /** How it has been misheard. */
  heard: string[]
}

export interface VoiceCloudSettings {
  providerId: number | null
  model: string
}

export interface VoicePolishSettings {
  enabled: boolean
  agent: AssistantAgentConfig | null
  /** The user's own additions to the rules. */
  instructions: string
  /** The agent the user agreed to send their words through, by account: the
   *  bare `agent_type` for its default one, else `agent_type@slug`. */
  consentedAgent: string | null
}

export interface VoiceSettings {
  /** Off: no microphone buttons at all. The rest is kept as it was. */
  enabled: boolean
  /** `null`: never chosen; the buttons show and the first press asks. */
  engine: VoiceEngineKind | null
  local: {
    modelId: string | null
    gpu: boolean
    /** 0 keeps the model loaded. */
    idleMinutes: number
  }
  cloud: VoiceCloudSettings
  /** Lowercase ISO 639-1, plus `yue`; `null`: automatic. */
  language: string | null
  removeFillers: boolean
  terms: VoiceTerm[]
  polish: VoicePolishSettings
}

export type VoiceModelState =
  | "absent"
  | "downloading"
  | "verifying"
  | "ready"
  | "failed"

export interface VoiceModel {
  id: string
  name: string
  /** Bytes to download in all. */
  size: number
  languages: string[]
  hotwords: boolean
  license: string
  sourceUrl: string
  state: VoiceModelState
  received: number
  error: VoiceErrorCode | null
}

export interface VoiceStatus {
  engine: VoiceEngineKind | null
  ready: boolean
  /** Why not, when `ready` is false. */
  problem: VoiceErrorCode | null
  engineInstalled: boolean
  gpuExpected: boolean
  loaded: {
    modelId: string
    backend: string
    version: string
    loadMs: number
  } | null
  models: VoiceModel[]
  cloud: { providerName: string; host: string; model: string } | null
}

export interface VoiceStartParams {
  /** Random, one per page: a new recording of the same page ends the one it
   *  left open; one being recognized goes on. */
  clientId: string
  language?: string | null
  /** More words to prefer, e.g. the project's name. Never rewritten to. */
  hints?: string[]
}

export interface VoiceStartResult {
  sessionId: string
  /** `append` will answer with what was heard so far. */
  live: boolean
}

export interface VoicePartial {
  /** Settled; only ever grows. */
  stable: string
  /** May still change. */
  tail: string
}

export interface VoiceAppendResult {
  /** The next sample wanted; less than what was sent: send from here. */
  expectedOffset: number
  partial: VoicePartial | null
}

export interface VoiceTranscript {
  text: string
  language: string | null
  /** The recognizer gave up on a part of it: words may be missing. */
  cutShort?: boolean
}

export interface VoicePolishRequest {
  polishId: string
  text: string
  /** Up to 500 characters each. */
  before: string
  after: string
}

export type MicPermission = "granted" | "denied" | "prompt" | "unsupported"

/** What the backend can say went wrong (`i18n_key` = `voice.<code>`). */
export const VOICE_ERROR_CODES = [
  "not_configured",
  "engine_missing",
  "model_missing",
  "model_in_use",
  "out_of_memory",
  "engine_failed",
  "timed_out",
  "session_gone",
  "audio_incomplete",
  "audio_too_long",
  "unauthorized",
  "forbidden",
  "cloud_not_found",
  "rate_limited",
  "audio_too_large",
  "cloud_rejected",
  "network",
  "disk_full",
  "checksum_mismatch",
  "cancelled",
  "polish_not_configured",
  "polish_failed",
  "internal",
] as const
export type VoiceErrorCode = (typeof VOICE_ERROR_CODES)[number]

/** What the page itself finds wrong with the microphone. */
export const MIC_PROBLEMS = [
  /** The page is on plain http; browsers give no microphone there. */
  "mic_insecure",
  /** The browser or webview has no recording. */
  "mic_unsupported",
  /** The Codeg mobile app is too old to pass the microphone on. */
  "mic_app_outdated",
  "mic_denied",
  "mic_missing",
  /** Another program holds it, or it did not start. */
  "mic_busy",
  /** The recording was silent. */
  "mic_silent",
] as const
export type MicProblem = (typeof MIC_PROBLEMS)[number]

/** Every reason voice input can give; its wording is `Voice.errors.<it>`. */
export type VoiceProblem =
  | VoiceErrorCode
  | MicProblem
  /** Begun with recognition on this machine, which is now set to the cloud. */
  | "now_cloud"
