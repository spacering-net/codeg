// A composer's dictation for tests of what is drawn from one.

import { vi } from "vitest"

import type { ComposerVoice } from "@/lib/voice/use-composer-voice"

export function fakeVoice(changes: Partial<ComposerVoice> = {}): ComposerVoice {
  return {
    visible: true,
    disabled: false,
    phase: "idle",
    sendPending: false,
    partial: null,
    problem: null,
    canRetry: false,
    startedAt: null,
    setupOpen: false,
    setSetupOpen: vi.fn(),
    prewarm: vi.fn(),
    start: vi.fn(),
    finish: vi.fn(),
    toggle: vi.fn(),
    discard: vi.fn(),
    skipPolish: vi.fn(),
    retry: vi.fn(),
    onLevel: vi.fn(() => () => {}),
    interceptSend: vi.fn(() => false),
    dropSend: vi.fn(),
    ...changes,
  }
}
