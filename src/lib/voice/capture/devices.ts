// Finding the chosen microphone again, and opening it. `matchMicrophone`
// follows orca's `microphone-devices.ts` (MIT, Copyright (c) 2026 Lovecast
// Inc.).

import { readVoiceDevicePrefs } from "../device-prefs"
import { endedEarly, isMissingDevice, toMicError } from "./errors"
import type { Microphone } from "./index"
import { micProblemNow, prepareMicrophone } from "./support"

/** Chromium lists the system's default under these as well. */
const ALIASES = new Set(["default", "communications"])

export function stopStream(stream: MediaStream): void {
  for (const track of stream.getTracks()) track.stop()
}

/** Opens one microphone; `null`: the system's default. */
export function openStream(deviceId: string | null): Promise<MediaStream> {
  return navigator.mediaDevices.getUserMedia({
    audio: {
      channelCount: 1,
      echoCancellation: true,
      noiseSuppression: true,
      autoGainControl: true,
      ...(deviceId ? { deviceId: { exact: deviceId } } : {}),
    },
  })
}

async function namedMicrophones(): Promise<Microphone[]> {
  try {
    const devices = await navigator.mediaDevices.enumerateDevices()
    return devices
      .filter(
        (device) =>
          device.kind === "audioinput" &&
          device.deviceId !== "" &&
          device.label !== "" &&
          !ALIASES.has(device.deviceId)
      )
      .map(({ deviceId, label }) => ({ deviceId, label }))
  } catch {
    return []
  }
}

/** The id `chosen` goes by among `devices`; `null` when it is not there. */
export function matchMicrophone(
  devices: Microphone[],
  chosen: Microphone
): string | null {
  if (devices.some((device) => device.deviceId === chosen.deviceId)) {
    return chosen.deviceId
  }
  // Two of the same name give no way to tell which was meant.
  const named = devices.filter((device) => device.label === chosen.label)
  return named.length === 1 ? named[0].deviceId : null
}

export interface OpenedMicrophone {
  stream: MediaStream
  /** The chosen one's id now; `null` for the system's default. */
  deviceId: string | null
  label: string
  fellBack: boolean
}

/** Opens the microphone `device-prefs` names, or else the default. A stream
 *  that comes after `signal` is closed at once. */
export async function openChosenMicrophone(
  signal: AbortSignal
): Promise<OpenedMicrophone> {
  await prepareMicrophone()

  const open = async (deviceId: string | null) => {
    if (signal.aborted) throw endedEarly()
    const stream = await openStream(deviceId)
    if (signal.aborted) {
      stopStream(stream)
      throw endedEarly()
    }
    return stream
  }
  const opened = (
    stream: MediaStream,
    deviceId: string | null,
    fellBack = false
  ): OpenedMicrophone => ({
    stream,
    deviceId,
    label: labelOf(stream),
    fellBack,
  })

  const { mic: chosen } = readVoiceDevicePrefs()
  if (!chosen || ALIASES.has(chosen.deviceId)) {
    return opened(await open(null), null)
  }

  const before = await namedMicrophones()
  // Without names there is no permission yet, which says nothing about
  // whether it is there.
  const id =
    before.length === 0 ? chosen.deviceId : matchMicrophone(before, chosen)
  if (id) {
    try {
      return opened(await open(id), id)
    } catch (error) {
      if (!isMissingDevice(error)) throw error
    }
  }
  const fallback = await open(null)
  if (before.length > 0) return opened(fallback, null, true)

  // Now that there is permission the browser names them; the chosen one may
  // be there under a new id.
  const renamed = matchMicrophone(await namedMicrophones(), chosen)
  if (!renamed) return opened(fallback, null, true)
  if (labelOf(fallback) === chosen.label) return opened(fallback, renamed)
  try {
    const stream = await open(renamed)
    stopStream(fallback)
    return opened(stream, renamed)
  } catch (error) {
    if (signal.aborted) {
      stopStream(fallback)
      throw error
    }
    return opened(fallback, null, true)
  }
}

function labelOf(stream: MediaStream): string {
  return stream.getAudioTracks()[0]?.label ?? ""
}

/** The microphones to choose from. Without permission the browser names
 *  none; `request` asks for it first (rejects with a {@link MicError}). */
export async function listMicrophones(options?: {
  request?: boolean
}): Promise<Microphone[]> {
  if (!options?.request) {
    return micProblemNow() ? [] : namedMicrophones()
  }
  await prepareMicrophone()
  const known = await namedMicrophones()
  if (known.length > 0) return known
  let stream: MediaStream
  try {
    stream = await openStream(null)
  } catch (error) {
    throw toMicError(error)
  }
  // Safari and Firefox name them only while one is open.
  const microphones = await namedMicrophones()
  stopStream(stream)
  return microphones
}
